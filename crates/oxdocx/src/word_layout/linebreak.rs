//! Native greedy Microsoft Word line-breaking engine (`Word Line Services` model):
//! - Exact Word `OS/2` (`winAscent`/`winDescent`/`sTypo*`) single-line height and baseline offset
//! - Greedy first-fit word wrapping with trailing-whitespace hang
//! - Word 2013+ space-compression heuristic (`SHRINK_K = 2.0`) under `w:jc="both"`
//! - Dictionary hyphenation (`hypher`) gated by `w:autoHyphenation`, `w:suppressAutoHyphens`, and `w:hyphenationZone`
//! - Emergency character wrap for oversized unbroken tokens (`w:wordWrap`)
//! - Tab stops (`left`, `center`, `right`, `decimal`) and `<w:ptab>` positional tabs with leaders
//! - BiDi visual run ordering (`unicode-bidi`)

use unicode_bidi::BidiInfo;

use super::font_pool::FontPool;
use super::ir::*;
use super::shaper::{PositionedGlyph, ShapedSegment, shape_text_run};

/// Pre-measured OMML formula box produced by the transitional math fallback.
#[derive(Debug, Clone)]
pub struct MeasuredMathBox {
    pub math_id: usize,
    pub width_pt: f64,
    pub height_pt: f64,
    pub baseline_pt: f64,
    pub display: bool,
    pub has_revision: bool,
}

/// Page number display format from `<w:pgNumType w:fmt="..."/>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PageNumFormat {
    #[default]
    Decimal,
    LowerRoman,
    UpperRoman,
    LowerLetter,
    UpperLetter,
}

impl PageNumFormat {
    pub fn from_ooxml(raw: &str) -> Self {
        match raw.trim() {
            "lowerRoman" => Self::LowerRoman,
            "upperRoman" => Self::UpperRoman,
            "lowerLetter" => Self::LowerLetter,
            "upperLetter" => Self::UpperLetter,
            _ => Self::Decimal,
        }
    }

    pub fn format_number(self, n: usize) -> String {
        let fmt = match self {
            Self::Decimal => "decimal",
            Self::LowerRoman => "lowerRoman",
            Self::UpperRoman => "upperRoman",
            Self::LowerLetter => "lowerLetter",
            Self::UpperLetter => "upperLetter",
        };
        if n == 0 {
            return "0".to_string();
        }
        crate::numbering::format_counter(n as i64, fmt)
    }
}

/// Dynamic page number context for resolving `PAGE`, `NUMPAGES`, and `SECTIONPAGES` fields during layout.
#[derive(Debug, Clone, Copy)]
pub struct FieldEvalContext {
    pub page_number: usize,
    pub total_pages: usize,
    pub section_pages: usize,
    pub page_num_format: PageNumFormat,
}

impl FieldEvalContext {
    pub fn format_field(self, kind: DynamicFieldKind) -> String {
        match kind {
            DynamicFieldKind::PageNumber => self.page_num_format.format_number(self.page_number),
            DynamicFieldKind::NumPages => self.total_pages.to_string(),
            DynamicFieldKind::SectionPages => self.section_pages.to_string(),
        }
    }
}

/// Shaped `<w:ruby>` phonetic guide placed inline on a paragraph baseline.
#[derive(Debug, Clone)]
pub struct PlacedRuby {
    pub width_pt: f64,
    pub base_segments: Vec<ShapedSegment>,
    pub guide_segments: Vec<ShapedSegment>,
    pub base_x_offset_pt: f64,
    pub guide_x_offset_pt: f64,
    pub raise_pt: f64,
    pub ascent_pt: f64,
    pub descent_pt: f64,
    pub single_pt: f64,
    pub base_single_pt: f64,
    pub base_size_pt: f64,
}

/// Stretched vector Arabic tatweel bar inserted inside a justified RTL word.
#[derive(Debug, Clone)]
pub struct PlacedKashidaBar {
    pub font_id: super::font_pool::FontId,
    pub glyph_id: u16,
    pub width_pt: f64,
    pub render_size_pt: f64,
    pub baseline_shift_pt: f64,
    pub scale_x_per_unit: f64,
    pub x_shift_pt: f64,
    pub color: RgbColor,
}

/// Shaped East Asian two-lines-in-one (`<w:eastAsianLayout w:combine="1"/>`) block.
#[derive(Debug, Clone)]
pub struct PlacedCombinedText {
    pub width_pt: f64,
    pub open_bracket: Option<ShapedSegment>,
    pub close_bracket: Option<ShapedSegment>,
    pub top_segments: Vec<ShapedSegment>,
    pub bottom_segments: Vec<ShapedSegment>,
    pub inner_x_offset_pt: f64,
    pub top_x_offset_pt: f64,
    pub bottom_x_offset_pt: f64,
    pub top_raise_pt: f64,
    pub bottom_drop_pt: f64,
    pub ascent_pt: f64,
    pub descent_pt: f64,
    pub single_pt: f64,
    pub base_size_pt: f64,
}

/// Visual item placed at an exact horizontal offset `x_pt` relative to the paragraph's content origin.
#[derive(Debug, Clone)]
pub enum PlacedInline {
    Text(ShapedSegment),
    KashidaBar(PlacedKashidaBar),
    Image(InlineImageIR),
    Composite(InlineCompositeIR),
    Ruby(PlacedRuby),
    CombinedText(PlacedCombinedText),
    Math(MeasuredMathBox),
    /// Zero-width review/comment anchor placed at `(x, baseline_y)`.
    ReviewAnchor(usize),
}

/// A floating obstacle region in page coordinates that repels surrounding paragraph lines.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloatExclusion {
    /// Left horizontal exclusion edge in page coordinates (includes `distL`).
    pub x_left_pt: f64,
    /// Right horizontal exclusion edge in page coordinates (includes `distR`).
    pub x_right_pt: f64,
    /// Top vertical exclusion edge in page coordinates (includes `distT`).
    pub y_top_pt: f64,
    /// Bottom vertical exclusion edge in page coordinates (includes `distB`).
    pub y_bottom_pt: f64,
    pub wrap_mode: WrapMode,
}

/// Available horizontal intervals for a single text line at a given vertical band.
#[derive(Debug, Clone, PartialEq)]
pub enum LineSlotResult {
    /// Usable horizontal slots `(rel_left_pt, rel_right_pt)` relative to `col_x`.
    Slots(Vec<(f64, f64)>),
    /// Entire vertical band is blocked; advance `y` to at least `clear_y_pt` (page coordinate).
    PushDown(f64),
}

/// A laid-out horizontal line of a paragraph with exact Word vertical metrics.
#[derive(Debug, Clone)]
pub struct LaidOutLine {
    pub items: Vec<(f64, PlacedInline)>,
    /// Extra vertical jump applied before placing this line (e.g. clearing a `wrapTopAndBottom` float).
    pub y_skip_before_pt: f64,
    /// True when `y_skip_before_pt` came from an explicit `<w:br w:type="textWrapping" w:clear="..."/>`.
    pub y_skip_from_clear_break: bool,
    /// Total vertical advance of this line slot in points.
    pub height_pt: f64,
    /// Visual ink box height (excluding trailing `Auto(mult > 1.0)` extra leading below the last line on a page).
    pub visual_height_pt: f64,
    /// Distance from top of this line slot to the text baseline in points.
    pub baseline_offset_pt: f64,
    /// Maximum visual ink descent below baseline (for borders/clipping).
    pub max_descent_pt: f64,
    /// Extra top line-spacing padding above the natural glyph ascent (suppressed by `<w:suppressTopSpacing/>`).
    pub top_extra_lead_pt: f64,
    /// Extra bottom line-spacing padding below the natural glyph descent (suppressed by `<w:suppressBottomSpacing/>`).
    pub bot_extra_lead_pt: f64,
    /// True if an explicit `<w:br w:type="page"/>` terminated this line.
    pub ends_with_page_break: bool,
    /// True if an explicit `<w:br w:type="column"/>` terminated this line.
    pub ends_with_column_break: bool,
    /// Index of the next unconsumed atomic token after this line (for mid-paragraph reflow on column width change).
    pub token_end: usize,
    /// Footnote IDs referenced by `<w:footnoteReference>` markers placed on this line.
    pub referenced_footnotes: Vec<i64>,
    /// True when any placed inline item on this line carries a tracked-changes revision.
    pub has_revision: bool,
}

fn placed_items_have_revision(items: &[(f64, PlacedInline)]) -> bool {
    items.iter().any(|(_, it)| match it {
        PlacedInline::Text(s) => s.style.has_revision,
        PlacedInline::Math(m) => m.has_revision,
        PlacedInline::Ruby(r) => {
            r.base_segments.iter().any(|s| s.style.has_revision)
                || r.guide_segments.iter().any(|s| s.style.has_revision)
        }
        _ => false,
    })
}

/// Trait allowing the line breaker to measure `<m:oMath>` / `<m:oMathPara>` snippets natively
/// via OpenType `MATH` tables (or via opt-in transitional fallback when present).
pub trait MathMeasurer {
    fn measure_native_math(
        &mut self,
        math: &super::math_layout::MathIR,
        pool: &mut FontPool,
    ) -> Option<MeasuredMathBox>;
    fn measure_math(&mut self, math: &MathFallbackIR) -> Option<MeasuredMathBox>;
}

#[derive(Clone)]
enum AtomicToken {
    Word {
        raw_text: String,
        style: ResolvedRunStyle,
        rtl: bool,
        bidi_level: u8,
        segments: Vec<ShapedSegment>,
        width_pt: f64,
        footnote_id: Option<i64>,
    },
    Spaces {
        rtl: bool,
        bidi_level: u8,
        segments: Vec<ShapedSegment>,
        width_pt: f64,
        space_count: usize,
        shrinkable_count: usize,
        shrinkable_w_pt: f64,
        is_ideographic: bool,
    },
    Tab {
        style: ResolvedRunStyle,
        is_list_tab: bool,
    },
    PositionalTab {
        align: TabAlignKind,
        leader: TabLeaderKind,
        relative_to_margin: bool,
        style: ResolvedRunStyle,
    },
    Image(InlineImageIR),
    Composite(InlineCompositeIR),
    Ruby(PlacedRuby),
    CombinedText(PlacedCombinedText),
    Math(MeasuredMathBox),
    ForcedLineBreak,
    ForcedStyledLineBreak(Box<ResolvedRunStyle>),
    ForcedClearBreak(LineBreakClear),
    ForcedColumnBreak,
    ForcedPageBreak,
    ReviewAnchor(usize),
}

impl AtomicToken {
    fn is_trailing_space(&self) -> bool {
        matches!(self, Self::Spaces { .. })
    }

    fn is_non_visual(&self) -> bool {
        matches!(self, Self::Spaces { .. } | Self::ReviewAnchor(_))
    }

    fn bidi_level(&self, base_level: u8) -> u8 {
        match self {
            Self::Word { bidi_level, .. } | Self::Spaces { bidi_level, .. } => *bidi_level,
            _ => base_level,
        }
    }

    fn natural_width(&self) -> f64 {
        match self {
            Self::Word { width_pt, .. } | Self::Spaces { width_pt, .. } => *width_pt,
            Self::Image(img) => img.width_pt,
            Self::Composite(comp) => comp.width_pt,
            Self::Ruby(rb) => rb.width_pt,
            Self::CombinedText(cb) => cb.width_pt,
            Self::Math(m) => m.width_pt,
            Self::Tab { .. }
            | Self::PositionalTab { .. }
            | Self::ForcedLineBreak
            | Self::ForcedStyledLineBreak(_)
            | Self::ForcedClearBreak(_)
            | Self::ForcedColumnBreak
            | Self::ForcedPageBreak
            | Self::ReviewAnchor(_) => 0.0,
        }
    }
}

#[derive(Clone)]
struct MarkerPlacement {
    segments: Vec<ShapedSegment>,
    width_pt: f64,
    align: MarkerAlignKind,
}

/// Breaks a [`ParagraphIR`] into [`LaidOutLine`]s within `avail_width_pt`.
pub fn layout_paragraph_lines(
    para: &ParagraphIR,
    avail_width_pt: f64,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> Vec<LaidOutLine> {
    layout_paragraph_lines_from_token(para, avail_width_pt, 0, settings, pool, math_measurer, field_ctx)
}

/// Breaks a [`ParagraphIR`] starting from atomic token index `start_token` within `avail_width_pt`.
pub fn layout_paragraph_lines_from_token(
    para: &ParagraphIR,
    avail_width_pt: f64,
    start_token: usize,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> Vec<LaidOutLine> {
    if let Some((half_slot_pt, _)) = para.endnote_separator {
        if start_token > 0 {
            return Vec::new();
        }
        let h = (2.0 * half_slot_pt).max(1.0);
        return vec![LaidOutLine {
            items: Vec::new(),
            y_skip_before_pt: 0.0,
            y_skip_from_clear_break: false,
            height_pt: h,
            visual_height_pt: h,
            baseline_offset_pt: half_slot_pt,
            max_descent_pt: half_slot_pt,
            top_extra_lead_pt: 0.0,
            bot_extra_lead_pt: 0.0,
            ends_with_page_break: false,
            ends_with_column_break: false,
            token_end: 0,
            referenced_footnotes: Vec::new(),
            has_revision: false,
        }];
    }

    let compress_cjk = settings.compress_cjk_punctuation
        && !para.bidi
        && matches!(para.align, ParaAlign::Justify | ParaAlign::Distribute);
    let legacy_ja_grid_wrap = compress_cjk
        && settings.theme_east_asia_is_ja
        && settings.use_fe_layout
        && settings.compatibility_mode <= 14
        && para.snap_to_grid
        && para.doc_grid_line_pitch_pt.is_some()
        && para.doc_grid_char_delta_pt.abs() < 1e-4
        && !matches!(para.line_spacing, LineSpacingRule::Exact(_));
    let mut tokens = tokenize_paragraph(para, avail_width_pt, settings, pool, math_measurer, field_ctx);
    let kern_punct_pairs = !compress_cjk
        && settings.use_fe_layout
        && !settings.no_punctuation_kerning
        && !para.bidi
        && para.doc_grid_char_delta_pt.abs() < 1e-4;
    if compress_cjk || kern_punct_pairs {
        apply_cjk_punct_pair_compression(
            &mut tokens,
            settings.theme_east_asia_is_ja,
            !compress_cjk,
        );
    }

    let marker_placement = if start_token == 0 {
        para.list_marker.as_ref().and_then(|lm| {
            if lm.text.is_empty() {
                return None;
            }
            let segs = shape_text_run(pool, &lm.text, &lm.style, para.bidi || lm.style.rtl);
            let w: f64 = segs.iter().map(|s| s.width_pt).sum();
            Some(MarkerPlacement {
                segments: segs,
                width_pt: w,
                align: lm.align,
            })
        })
    } else {
        None
    };

    if start_token >= tokens.len() && marker_placement.is_none() {
        if start_token > 0 {
            return Vec::new();
        }
        let (h, vis_h, base, desc, top_lead, bot_lead) =
            compute_word_line_vertical(&[], 0, para, settings, None);
        return vec![LaidOutLine {
            items: Vec::new(),
            y_skip_before_pt: 0.0,
            y_skip_from_clear_break: false,
            height_pt: h,
            visual_height_pt: vis_h,
            baseline_offset_pt: base,
            max_descent_pt: desc,
            top_extra_lead_pt: top_lead,
            bot_extra_lead_pt: bot_lead,
            ends_with_page_break: false,
            ends_with_column_break: false,
            token_end: 0,
            referenced_footnotes: Vec::new(),
            has_revision: false,
        }];
    }

    let eff_ind_right = effective_right_indent_pt(para, avail_width_pt);
    let mut lines: Vec<LaidOutLine> = Vec::new();
    let mut cursor = start_token;
    let mut marker_pending = marker_placement.is_some();
    let mut trailing_blank_after_br = false;
    let mut trailing_blank_after_col_br = false;
    let hyph_enabled = settings.auto_hyphenation && !para.suppress_hyphens;
    let hyph_zone_pt = settings.hyphenation_zone_pt.max(0.0);
    let shrink_k = 2.0f64;

    while cursor < tokens.len()
        || trailing_blank_after_br
        || trailing_blank_after_col_br
        || (lines.is_empty() && marker_pending)
    {
        if cursor >= tokens.len() && trailing_blank_after_br {
            trailing_blank_after_br = false;
        }
        if cursor >= tokens.len() && trailing_blank_after_col_br {
            trailing_blank_after_col_br = false;
        }
        let leading_break_before_content = marker_pending
            && matches!(
                tokens.get(cursor),
                Some(AtomicToken::ForcedPageBreak | AtomicToken::ForcedColumnBreak)
            )
            && cursor + 1 < tokens.len();
        let is_first_line = (start_token == 0 && lines.is_empty()) || (marker_pending && !leading_break_before_content);
        // Negative indents are valid in Word (e.g. outdented running headers or margin labels).
        // Under `<w:bidi/>`, OOXML `w:left`/`w:start` and `firstLine`/`hanging` measure from the
        // right edge while `w:right`/`w:end` measures from the left edge.
        let eff_first_line = if is_first_line {
            effective_first_line_indent_pt(para, &tokens, avail_width_pt, eff_ind_right)
        } else {
            0.0
        };
        let (line_left_pt, mut line_max_x, mut raw_line_max_x) = if para.bidi {
            let right_ind = para.ind_left_pt + eff_first_line;
            let left_pt = para.ind_right_pt;
            let raw_r = avail_width_pt - right_ind;
            let right_pt = raw_r.max(left_pt + 12.0);
            (left_pt, right_pt, raw_r)
        } else {
            let left_pt = para.ind_left_pt + eff_first_line;
            let raw_r = avail_width_pt - eff_ind_right;
            let right_pt = raw_r.max(left_pt + 12.0);
            (left_pt, right_pt, raw_r)
        };

        let mut cur_x = line_left_pt;
        let mut line_tokens: Vec<AtomicToken> = Vec::new();
        let mut marker_on_this_line: Option<(f64, Vec<ShapedSegment>)> = None;

        if marker_pending && !leading_break_before_content {
            marker_pending = false;
            if let Some(ref mp) = marker_placement {
                let suffix = para
                    .list_marker
                    .as_ref()
                    .map_or(MarkerSuffixKind::Tab, |m| m.suffix);
                let skip_list_hang =
                    settings.skip_hanging_numbering_tab || para.hanging_tab_cleared;
                if para.bidi {
                    let anchor_r = avail_width_pt - (para.ind_left_pt + eff_first_line);
                    let marker_x = match mp.align {
                        MarkerAlignKind::Start => anchor_r - mp.width_pt,
                        MarkerAlignKind::Center => anchor_r - mp.width_pt * 0.5,
                        MarkerAlignKind::End => anchor_r,
                    };
                    marker_on_this_line = Some((marker_x, mp.segments.clone()));
                    let after_marker_from_right = (avail_width_pt - marker_x).max(0.0);
                    let text_from_right = match suffix {
                        MarkerSuffixKind::Tab => resolve_list_tab_x(
                            after_marker_from_right,
                            para.ind_left_pt,
                            eff_first_line,
                            skip_list_hang,
                            &para.tabs,
                            settings.default_tab_stop_pt,
                        ),
                        MarkerSuffixKind::Space => {
                            after_marker_from_right + para.p_mark_style.size_pt * 0.25
                        }
                        MarkerSuffixKind::Nothing => after_marker_from_right,
                    };
                    raw_line_max_x = avail_width_pt - text_from_right;
                    line_max_x = raw_line_max_x.max(line_left_pt + 8.0);
                } else {
                    let marker_x = match mp.align {
                        MarkerAlignKind::Start => line_left_pt,
                        MarkerAlignKind::Center => line_left_pt - mp.width_pt * 0.5,
                        MarkerAlignKind::End => line_left_pt - mp.width_pt,
                    };
                    marker_on_this_line = Some((marker_x, mp.segments.clone()));
                    let after_marker_x = marker_x + mp.width_pt;
                    match suffix {
                        MarkerSuffixKind::Tab => {
                            let tab_x = resolve_list_tab_x(
                                after_marker_x,
                                para.ind_left_pt,
                                eff_first_line,
                                skip_list_hang,
                                &para.tabs,
                                settings.default_tab_stop_pt,
                            );
                            if matches!(para.align, ParaAlign::Center | ParaAlign::Right)
                                && tab_x > line_max_x - 1.0
                                && after_marker_x + para.p_mark_style.size_pt * 0.25 < line_max_x
                            {
                                cur_x = after_marker_x + para.p_mark_style.size_pt * 0.25;
                            } else {
                                cur_x = tab_x;
                            }
                        }
                        MarkerSuffixKind::Space => {
                            cur_x = after_marker_x + para.p_mark_style.size_pt * 0.25;
                        }
                        MarkerSuffixKind::Nothing => {
                            cur_x = after_marker_x;
                        }
                    }
                }
            }
        }

        let text_start_x = cur_x;
        let raw_line_avail_w = raw_line_max_x - text_start_x;
        let line_avail_w = if raw_line_avail_w <= 0.0 {
            0.0
        } else {
            (line_max_x - text_start_x).max(0.0)
        };
        let mut acc_w = 0.0f64;
        let mut trailing_sp_w = 0.0f64;
        let mut space_count = 0usize;
        let mut space_total_w = 0.0f64;
        let mut punct_shrink_total_pt = 0.0f64;
        let mut cjk_overflow_hang_pt = 0.0f64;
        let mut ended_mandatory = false;
        let mut ended_page_break = false;
        let mut ended_column_break = false;
        let mut line_br_style: Option<ResolvedRunStyle> = None;
        let mut active_non_left_tab: Option<(TabAlignKind, f64, f64)> = None;

        while cursor < tokens.len() {
            let mut tok = tokens[cursor].clone();
            if ((compress_cjk
                && !(settings.theme_east_asia_is_ja
                    && settings.compatibility_mode >= 15
                    && is_first_line))
                || para.top_line_punct)
                && line_tokens.is_empty()
                && acc_w == 0.0
            {
                compress_line_start_opening_cjk(&mut tok, settings.theme_east_asia_is_ja);
            }
            match tok {
                AtomicToken::ForcedLineBreak | AtomicToken::ForcedClearBreak(_) => {
                    cursor += 1;
                    ended_mandatory = true;
                    if cursor >= tokens.len() {
                        trailing_blank_after_br = true;
                    }
                    break;
                }
                AtomicToken::ForcedStyledLineBreak(st) => {
                    line_br_style = Some(*st);
                    cursor += 1;
                    ended_mandatory = true;
                    if cursor >= tokens.len() {
                        trailing_blank_after_br = true;
                    }
                    break;
                }
                AtomicToken::ForcedColumnBreak => {
                    cursor += 1;
                    ended_mandatory = true;
                    ended_column_break = true;
                    if cursor >= tokens.len() {
                        trailing_blank_after_col_br = true;
                    }
                    break;
                }
                AtomicToken::ForcedPageBreak => {
                    cursor += 1;
                    if para.in_table {
                        continue;
                    }
                    ended_mandatory = true;
                    ended_page_break = true;
                    break;
                }
                AtomicToken::Spaces {
                    width_pt,
                    shrinkable_count,
                    shrinkable_w_pt,
                    ..
                } => {
                    acc_w += width_pt;
                    trailing_sp_w += width_pt;
                    space_count += shrinkable_count;
                    space_total_w += shrinkable_w_pt;
                    line_tokens.push(tok);
                    cursor += 1;
                }
                AtomicToken::Tab { is_list_tab, .. } => {
                    let logical_origin_x = if para.bidi {
                        (avail_width_pt - line_max_x).max(0.0)
                    } else {
                        text_start_x
                    };
                    let logical_max_x = logical_origin_x + line_avail_w;
                    // Close any preceding non-left tab segment before resolving the next tab stop.
                    let closed_non_left_tab_after_text = active_non_left_tab
                        .as_ref()
                        .is_some_and(|&(_, _, prev_acc)| {
                            prev_acc > 1.0 && acc_w > prev_acc + 1.0 && para.list_marker.is_none()
                        });
                    if let Some((prev_align, prev_stop_x, prev_acc)) = active_non_left_tab.take() {
                        match prev_align {
                            TabAlignKind::Right | TabAlignKind::Decimal => {
                                acc_w = (prev_stop_x - logical_origin_x).max(acc_w);
                            }
                            TabAlignKind::Center => {
                                let seg_w = (acc_w - prev_acc).max(0.0);
                                acc_w = (prev_stop_x + seg_w * 0.5 - logical_origin_x).max(acc_w);
                            }
                            _ => {}
                        }
                    }
                    let abs_x = logical_origin_x + (acc_w - trailing_sp_w);
                    let mut stop = if is_list_tab {
                        TabStopIR {
                            pos_pt: resolve_list_tab_x(
                                abs_x,
                                para.ind_left_pt,
                                para.ind_first_line_pt,
                                settings.skip_hanging_numbering_tab || para.hanging_tab_cleared,
                                &para.tabs,
                                settings.default_tab_stop_pt,
                            ),
                            align: TabAlignKind::Left,
                            leader: TabLeaderKind::None,
                            is_num_tab: true,
                        }
                    } else {
                        resolve_tab_stop(
                            abs_x,
                            para.ind_left_pt,
                            para.ind_first_line_pt,
                            settings.no_tab_hang_ind || para.hanging_tab_cleared,
                            &para.tabs,
                            settings.default_tab_stop_pt,
                        )
                    };
                    let is_explicit_tab = !is_list_tab
                        && para.tabs.iter().any(|t| {
                            t.align != TabAlignKind::Clear && (t.pos_pt - stop.pos_pt).abs() < 0.1
                        });
                    // ECMA-376 §17.3.1.38: explicit custom tab stops placed past `right_indent`
                    // (commonly used in TOC styles so body lines wrap before the page-number column)
                    // may extend up to the column right margin (`avail_width_pt`).
                    let tab_clamp_x = tab_right_limit(para, is_explicit_tab, avail_width_pt, logical_max_x);
                    if matches!(stop.align, TabAlignKind::Right | TabAlignKind::Decimal) {
                        stop.pos_pt = stop.pos_pt.min(tab_clamp_x);
                    }

                    // Only a LEFT tab whose target start exceeds the effective tab clamp wraps to the next line.
                    // Right/Center/Decimal tabs align leftward/centered around `stop.pos_pt` (e.g. TOC page numbers
                    // and right-aligned header fields placed right on `line_max_x` or past `right_indent`).
                    if matches!(stop.align, TabAlignKind::Left)
                        && stop.pos_pt > tab_clamp_x + 1.0
                        && !line_tokens.is_empty()
                    {
                        // When a tab follows a right/center/decimal leader tab at the right margin
                        // (e.g. duplicated TOC PAGEREF fields), keep the tab for the continuation
                        // line so MS Word renders the wrapped leader line rather than dropping it.
                        let has_leader_tab = para
                            .tabs
                            .iter()
                            .any(|t| t.leader != TabLeaderKind::None && t.align != TabAlignKind::Clear);
                        if !(closed_non_left_tab_after_text && has_leader_tab) {
                            cursor += 1;
                        }
                        break;
                    }

                    trailing_sp_w = 0.0;
                    if matches!(stop.align, TabAlignKind::Left) {
                        acc_w = (stop.pos_pt - logical_origin_x).max(acc_w);
                        active_non_left_tab = None;
                    } else {
                        active_non_left_tab = Some((stop.align, stop.pos_pt, acc_w));
                    }
                    line_tokens.push(tok);
                    cursor += 1;
                }
                AtomicToken::PositionalTab {
                    align,
                    relative_to_margin,
                    ..
                } => {
                    if let Some((prev_align, prev_stop_x, prev_acc)) = active_non_left_tab.take() {
                        match prev_align {
                            TabAlignKind::Right | TabAlignKind::Decimal => {
                                acc_w = (prev_stop_x - text_start_x).max(acc_w);
                            }
                            TabAlignKind::Center => {
                                let seg_w = (acc_w - prev_acc).max(0.0);
                                acc_w = (prev_stop_x + seg_w * 0.5 - text_start_x).max(acc_w);
                            }
                            _ => {}
                        }
                    }
                    let target_x = resolve_ptab_pos(
                        align,
                        relative_to_margin,
                        avail_width_pt,
                        para.ind_left_pt,
                        para.ind_right_pt,
                    );
                    if matches!(align, TabAlignKind::Left | TabAlignKind::Center)
                        && text_start_x + acc_w > target_x + 1.0
                        && !line_tokens.is_empty()
                    {
                        break;
                    }
                    trailing_sp_w = 0.0;
                    if matches!(align, TabAlignKind::Left) {
                        acc_w = (target_x - text_start_x).max(acc_w);
                        active_non_left_tab = None;
                    } else {
                        active_non_left_tab = Some((align, target_x, acc_w));
                    }
                    line_tokens.push(tok);
                    cursor += 1;
                }
                AtomicToken::Word {
                    ref raw_text,
                    ref style,
                    rtl,
                    width_pt,
                    ..
                } => {
                    let prev_visible_w = acc_w - trailing_sp_w;
                    let prev_spaces = space_count;
                    let cand_visible_w = acc_w + width_pt;

                    // When THIS line currently has an active Right/Center/Decimal tab stop,
                    // check whether the trailing tab-aligned segment fits within the stop's bounds.
                    let fits_active_non_left_tab = match active_non_left_tab {
                        Some((TabAlignKind::Right | TabAlignKind::Decimal, stop_x, acc_at_tab)) => {
                            let seg_w = (acc_w - acc_at_tab) + width_pt;
                            if !para.bidi {
                                let eff_stop_x = stop_x.min(avail_width_pt.max(line_max_x));
                                let avail_to_stop =
                                    (eff_stop_x - (text_start_x + acc_at_tab)).max(0.0);
                                seg_w <= avail_to_stop + 1e-3
                                    || (acc_at_tab <= 1e-3
                                        && acc_w - acc_at_tab <= 1e-3
                                        && width_pt <= line_avail_w)
                            } else {
                                let avail_to_stop =
                                    (stop_x - (text_start_x + acc_at_tab)).max(0.0);
                                seg_w <= avail_to_stop + 1.0
                                    || (acc_w - acc_at_tab <= 1e-3 && width_pt <= line_avail_w)
                            }
                        }
                        Some((TabAlignKind::Center, stop_x, acc_at_tab)) => {
                            let seg_w = (acc_w - acc_at_tab) + width_pt;
                            let center_edge = if stop_x > line_max_x + 0.5 {
                                avail_width_pt.max(line_max_x)
                            } else {
                                line_max_x
                            };
                            stop_x + seg_w * 0.5 <= center_edge + 1.0
                        }
                        _ => false,
                    };

                    let kashida_reserve = if settings.compatibility_mode >= 15
                        && para.align == ParaAlign::Justify
                        && para.bidi
                        && para.kashida_level >= 2
                        && active_non_left_tab.is_none()
                        && (cursor + 1 < tokens.len() || !lines.is_empty())
                    {
                        arabic_kashida_line_reserve(&line_tokens, &tok, para.kashida_level)
                    } else {
                        0.0
                    };

                    if cand_visible_w + kashida_reserve <= line_avail_w + 1e-3
                        || fits_active_non_left_tab
                    {
                        if compress_cjk {
                            punct_shrink_total_pt +=
                                available_cjk_punct_shrink_pt(&tok, settings.theme_east_asia_is_ja);
                        }
                        acc_w = cand_visible_w;
                        trailing_sp_w = 0.0;
                        line_tokens.push(tok);
                        cursor += 1;
                        continue;
                    }

                    if compress_cjk
                        && active_non_left_tab.is_none()
                        && prev_visible_w <= line_avail_w + punct_shrink_total_pt + 1e-3
                    {
                        let cand_punct_shrink =
                            available_cjk_punct_shrink_pt(&tok, settings.theme_east_asia_is_ja);
                        let raw_punct_shrink = punct_shrink_total_pt + cand_punct_shrink;
                        let total_punct_shrink = if legacy_ja_grid_wrap {
                            raw_punct_shrink.min(para.p_mark_style.size_pt * 0.5)
                        } else {
                            raw_punct_shrink
                        };
                        let overflow = cand_visible_w - line_avail_w;
                        if total_punct_shrink > 0.0 && overflow <= total_punct_shrink + 1e-3 {
                            punct_shrink_total_pt = raw_punct_shrink;
                            acc_w = cand_visible_w;
                            trailing_sp_w = 0.0;
                            line_tokens.push(tok);
                            cursor += 1;
                            continue;
                        }
                    }

                    // ECMA-376 §17.3.1.21 (`<w:overflowPunct>`): outside table cells, allow a
                    // trailing CJK punctuation mark (or a compressed adjacent closing pair such as
                    // `）】` under JIS X 4051) to hang past the right margin instead of pulling the
                    // preceding character onto the next line via kinsoku.
                    if para.overflow_punct
                        && !para.in_table
                        && !para.bidi
                        && active_non_left_tab.is_none()
                        && !line_tokens.is_empty()
                    {
                        if let Some(punct_w) = cjk_overflow_punct_tail_width(&tok)
                            && !tokens
                                .get(cursor + 1)
                                .is_some_and(starts_with_cjk_no_start_punct_token)
                        {
                            let is_para_end = cursor + 1 == tokens.len();
                            let max_hang = if is_para_end { punct_w } else { punct_w * 0.55 };
                            let eff_avail_w = line_avail_w
                                + if compress_cjk {
                                    punct_shrink_total_pt
                                } else {
                                    0.0
                                };
                            if (cand_visible_w - eff_avail_w) <= max_hang + 0.1
                                && (acc_w + (width_pt - punct_w).max(0.0)) <= eff_avail_w + 0.25
                            {
                                cjk_overflow_hang_pt = punct_w;
                                line_tokens.push(tok);
                                cursor += 1;
                                break;
                            } else if let Some(shrunk_tok) =
                                try_cjk_intra_token_closing_pair_overflow(
                                    &tok,
                                    acc_w,
                                    line_avail_w,
                                    is_para_end,
                                )
                            {
                                line_tokens.push(shrunk_tok);
                                cursor += 1;
                                break;
                            }
                        } else if let Some(next_tok) = tokens.get(cursor + 1)
                            && !tokens
                                .get(cursor + 2)
                                .is_some_and(starts_with_cjk_no_start_punct_token)
                            && let Some((shrunk_first, second_tok)) = try_cjk_closing_pair_overflow(
                                &tok,
                                next_tok,
                                acc_w,
                                line_avail_w,
                                cursor + 2 == tokens.len(),
                            )
                        {
                            line_tokens.push(shrunk_first);
                            line_tokens.push(second_tok);
                            cursor += 2;
                            break;
                        }
                    }

                    // Legacy Word 2007/2010 (`compatibilityMode <= 12` with `useFELayout`, or
                    // `compatibilityMode <= 14` with CJK punctuation compression): allow trailing
                    // ASCII `.` or `,` on a justified line to hang past the right margin by its
                    // advance width.
                    if allows_legacy_ascii_overhang(para, settings)
                        && active_non_left_tab.is_none()
                        && (!line_tokens.is_empty() || raw_text.chars().count() > 1)
                        && tokens
                            .get(cursor + 1)
                            .is_none_or(|next| can_break_between(&tok, next))
                    {
                        if let Some(punct_w) = ascii_overflow_punct_tail_width(&tok)
                            && (cand_visible_w - punct_w) <= line_avail_w + 1e-3
                        {
                            line_tokens.push(tok);
                            cursor += 1;
                            break;
                        }
                    }

                    if para.align == ParaAlign::Justify
                        && para.kashida_level == 0
                        && active_non_left_tab.is_none()
                        && settings.compatibility_mode >= 15
                        && space_count > 0
                    {
                        let (rb_w, rb_sp) =
                            non_breaking_rollback_extent(&line_tokens, &tok);
                        let eff_prev_w = (prev_visible_w - rb_w).max(0.0);
                        let eff_prev_spaces = prev_spaces.saturating_sub(rb_sp);
                        let max_shrink = space_total_w * 0.25;
                        let overflow = cand_visible_w - line_avail_w;
                        if eff_prev_w <= line_avail_w && overflow <= max_shrink {
                            let stretch_prev = (line_avail_w - eff_prev_w).max(0.0)
                                / (eff_prev_spaces.max(1) as f64);
                            let shrink_cand = overflow / (space_count.max(1) as f64);
                            if stretch_prev > shrink_k * shrink_cand {
                                acc_w = cand_visible_w;
                                trailing_sp_w = 0.0;
                                line_tokens.push(tok);
                                cursor += 1;
                                continue;
                            }
                        }
                    }

                    let rem_before_word = line_avail_w - prev_visible_w;
                    let eff_hyph_zone = if para.align == ParaAlign::Justify {
                        0.0
                    } else {
                        hyph_zone_pt
                    };
                    let allow_hyph = hyph_enabled
                        && (line_tokens.is_empty() || rem_before_word > eff_hyph_zone);
                    let budget_for_prefix = line_avail_w - acc_w;
                    if allow_hyph && budget_for_prefix > style.size_pt * 1.2 {
                        if let Some((pref_tok, rem_tok)) =
                            try_hyphenate_word(raw_text, style, rtl, budget_for_prefix, pool)
                        {
                            line_tokens.push(pref_tok);
                            tokens[cursor] = rem_tok;
                            break;
                        }
                    }

                    let has_visible_content = line_tokens.iter().any(|t| !t.is_non_visual());
                    let has_leading_spaces_only = !has_visible_content
                        && lines.is_empty()
                        && marker_on_this_line.is_none()
                        && acc_w > 1e-3
                        && width_pt <= line_avail_w + 1e-3
                        && line_tokens
                            .iter()
                            .any(|t| matches!(t, AtomicToken::Spaces { .. }));
                    if !has_visible_content
                        && !line_tokens.is_empty()
                        && (acc_w > line_avail_w + 1e-3 || has_leading_spaces_only)
                    {
                        break;
                    }
                    let is_stuck_oversized_cluster = has_visible_content
                        && acc_w + width_pt > line_avail_w + 1e-3
                        && ((is_entire_line_non_breaking_with(&line_tokens, &tok)
                            && (line_avail_w - acc_w) >= style.size_pt * 1.5)
                            || (!lines.is_empty()
                                && active_non_left_tab.is_none()
                                && line_tokens.len() == 1
                                && matches!(
                                    line_tokens[0],
                                    AtomicToken::Tab {
                                        is_list_tab: false,
                                        ..
                                    }
                                )
                                && (line_avail_w - acc_w) >= style.size_pt * 1.5));
                    let allow_char_wrap_here = !para.word_wrap
                        && has_visible_content
                        && (line_avail_w - acc_w) > 1e-3;
                    let keep_short_narrow_cell_label = para.in_table
                        && is_first_line
                        && eff_first_line == 0.0
                        && para.ind_first_line_pt > 0.0
                        && tokens.len() == 1
                        && raw_text.chars().count() <= 2;
                    if (!has_visible_content || is_stuck_oversized_cluster || allow_char_wrap_here)
                        && raw_text.chars().count() > 1
                        && !keep_short_narrow_cell_label
                    {
                        let lvl = tok.bidi_level(u8::from(para.bidi));
                        let split_budget = if !has_visible_content {
                            if raw_line_avail_w <= 0.0 {
                                0.0
                            } else {
                                line_avail_w
                            }
                        } else {
                            (line_avail_w - acc_w).max(0.0)
                        };
                        if let Some((pref_tok, rem_tok)) = emergency_split_word(
                            raw_text,
                            style,
                            rtl,
                            lvl,
                            split_budget,
                            allow_char_wrap_here && has_visible_content && !is_stuck_oversized_cluster,
                            pool,
                        ) {
                            line_tokens.push(pref_tok);
                            tokens[cursor] = rem_tok;
                            break;
                        }
                    }

                    let is_unbreakable_closing_punct = has_visible_content
                        && is_entire_line_non_breaking_with(&line_tokens, &tok)
                        && (matches!(
                            raw_text.as_str(),
                            ")" | "]" | "}" | "," | "." | ";" | ":" | "!" | "?"
                        ) || (para.in_table
                            && is_first_line
                            && eff_first_line == 0.0
                            && para.ind_first_line_pt > 0.0
                            && tokens.len() == 2
                            && cursor == 1
                            && raw_text.chars().count() == 1));
                    if !has_visible_content || is_unbreakable_closing_punct {
                        acc_w += width_pt;
                        trailing_sp_w = 0.0;
                        line_tokens.push(tok);
                        cursor += 1;
                        let next_is_attached_punct = matches!(
                            tokens.get(cursor),
                            Some(next_tok @ AtomicToken::Word { raw_text: nt, .. })
                                if (matches!(
                                    nt.as_str(),
                                    ")" | "]" | "}" | "," | "." | ";" | ":" | "!" | "?"
                                ) || (para.in_table
                                    && is_first_line
                                    && eff_first_line == 0.0
                                    && para.ind_first_line_pt > 0.0
                                    && tokens.len() == 2
                                    && cursor == 1
                                    && nt.chars().count() == 1))
                                    && line_tokens
                                        .last()
                                        .is_some_and(|prev| !can_break_between(prev, next_tok))
                        );
                        if next_is_attached_punct {
                            continue;
                        }
                    } else if active_non_left_tab.is_none()
                        && line_tokens.len() >= 2
                        && line_tokens.iter().all(|t| {
                            matches!(
                                t,
                                AtomicToken::Tab {
                                    is_list_tab: false,
                                    ..
                                }
                            )
                        })
                    {
                        // MS Word keeps the final leading left tab attached to an overflowing word
                        // when multiple leading tabs precede it, moving that tab to the next line.
                        line_tokens.pop();
                        cursor = cursor.saturating_sub(1);
                    } else if para.bidi
                        || !rollback_trailing_non_left_tab(
                            &mut line_tokens,
                            active_non_left_tab,
                            acc_w,
                            &mut cursor,
                        )
                    {
                        rollback_non_breaking_suffix(&mut line_tokens, &tok, &mut cursor);
                    }
                    break;
                }
                AtomicToken::ReviewAnchor(_) => {
                    line_tokens.push(tok);
                    cursor += 1;
                }
                AtomicToken::Image(_)
                | AtomicToken::Composite(_)
                | AtomicToken::Ruby(_)
                | AtomicToken::CombinedText(_)
                | AtomicToken::Math(_) => {
                    let w = tok.natural_width();
                    let cand_w = acc_w + w;
                    let fits_active_non_left_tab = match active_non_left_tab {
                        Some((TabAlignKind::Right | TabAlignKind::Decimal, stop_x, acc_at_tab)) => {
                            let seg_w = (acc_w - acc_at_tab) + w;
                            if !para.bidi {
                                let eff_stop_x = stop_x.min(avail_width_pt.max(line_max_x));
                                let avail_to_stop =
                                    (eff_stop_x - (text_start_x + acc_at_tab)).max(0.0);
                                seg_w <= avail_to_stop + 1e-3
                                    || (acc_at_tab <= 1e-3
                                        && acc_w - acc_at_tab <= 1e-3
                                        && w <= line_avail_w)
                            } else {
                                let avail_to_stop =
                                    (stop_x - (text_start_x + acc_at_tab)).max(0.0);
                                seg_w <= avail_to_stop + 1.0
                                    || (acc_w - acc_at_tab <= 1e-3 && w <= line_avail_w)
                            }
                        }
                        Some((TabAlignKind::Center, stop_x, acc_at_tab)) => {
                            let seg_w = (acc_w - acc_at_tab) + w;
                            let center_edge = if stop_x > line_max_x + 0.5 {
                                avail_width_pt.max(line_max_x)
                            } else {
                                line_max_x
                            };
                            stop_x + seg_w * 0.5 <= center_edge + 1.0
                        }
                        _ => false,
                    };
                    let has_visible_content = line_tokens.iter().any(|t| !t.is_non_visual());
                    let is_disp = matches!(&tok, AtomicToken::Math(m) if m.display);
                    let mut fits_by_justify_shrink = false;
                    if cand_w > line_avail_w + 1e-3
                        && !fits_active_non_left_tab
                        && has_visible_content
                        && !is_disp
                        && matches!(&tok, AtomicToken::Math(_))
                        && para.align == ParaAlign::Justify
                        && para.kashida_level == 0
                        && active_non_left_tab.is_none()
                        && settings.compatibility_mode >= 15
                    {
                        let mut prev_spaces = 0usize;
                        let mut prev_space_w = 0.0f64;
                        let mut trail_sp = 0usize;
                        let mut trail_sp_w = 0.0f64;
                        for lt in &line_tokens {
                            if let AtomicToken::Spaces {
                                space_count: sc,
                                width_pt: sw,
                                ..
                            } = lt
                            {
                                prev_spaces += *sc;
                                prev_space_w += *sw;
                                trail_sp += *sc;
                                trail_sp_w += *sw;
                            } else if !lt.is_non_visual() {
                                trail_sp = 0;
                                trail_sp_w = 0.0;
                            }
                        }
                        let total_sp = prev_spaces;
                        if total_sp > 0 {
                            let prev_vis_w = (acc_w - trail_sp_w).max(0.0);
                            let prev_vis_sp = prev_spaces.saturating_sub(trail_sp);
                            let (rb_w, rb_sp) =
                                non_breaking_rollback_extent(&line_tokens, &tok);
                            let eff_prev_w = (prev_vis_w - rb_w).max(0.0);
                            let eff_prev_spaces = prev_vis_sp.saturating_sub(rb_sp);
                            let max_shrink = prev_space_w * 0.25;
                            let overflow = cand_w - line_avail_w;
                            if eff_prev_w <= line_avail_w && overflow <= max_shrink {
                                let stretch_prev = (line_avail_w - eff_prev_w).max(0.0)
                                    / (eff_prev_spaces.max(1) as f64);
                                let shrink_cand = overflow / (total_sp.max(1) as f64);
                                if stretch_prev > shrink_k * shrink_cand {
                                    fits_by_justify_shrink = true;
                                }
                            }
                        }
                    }
                    if cand_w <= line_avail_w + 1e-3
                        || fits_active_non_left_tab
                        || fits_by_justify_shrink
                        || (!has_visible_content && acc_w <= 1e-3)
                    {
                        acc_w = cand_w;
                        trailing_sp_w = 0.0;
                        line_tokens.push(tok);
                        cursor += 1;
                        let followed_by_tab_or_br = matches!(
                            tokens.get(cursor),
                            Some(
                                AtomicToken::PositionalTab { .. }
                                    | AtomicToken::Tab { .. }
                                    | AtomicToken::ForcedLineBreak
                                    | AtomicToken::ForcedStyledLineBreak(_)
                                    | AtomicToken::ForcedClearBreak(_)
                            )
                        );
                        if is_disp && !followed_by_tab_or_br {
                            ended_mandatory = true;
                            break;
                        }
                    } else {
                        if has_visible_content
                            && (para.bidi
                                || !rollback_trailing_non_left_tab(
                                    &mut line_tokens,
                                    active_non_left_tab,
                                    acc_w,
                                    &mut cursor,
                                ))
                        {
                            rollback_non_breaking_suffix(&mut line_tokens, &tok, &mut cursor);
                        }
                        break;
                    }
                }
            }
        }

        let is_last_line =
            (cursor >= tokens.len() && !trailing_blank_after_br && !trailing_blank_after_col_br)
                || ended_mandatory;
        let mut trimmed_spaces: Vec<AtomicToken> = Vec::new();
        trim_trailing_line_spaces(
            &mut line_tokens,
            line_avail_w,
            acc_w,
            para.align,
            is_last_line,
            Some(&mut trimmed_spaces),
        );
        let metric_only_spaces: &[AtomicToken] = if line_tokens.is_empty() && !is_last_line {
            &trimmed_spaces
        } else {
            &[]
        };

        if compress_cjk && !line_tokens.is_empty() {
            let has_tabs = line_tokens
                .iter()
                .any(|t| matches!(t, AtomicToken::Tab { .. } | AtomicToken::PositionalTab { .. }));
            if !has_tabs {
                let raw_w: f64 = line_tokens.iter().map(AtomicToken::natural_width).sum();
                if cjk_overflow_hang_pt > 0.0 && line_tokens.len() > 1 {
                    let body_over = (raw_w - cjk_overflow_hang_pt) - line_avail_w;
                    if body_over > 1e-3 {
                        let last_idx = line_tokens.len() - 1;
                        compress_cjk_punct_on_line(
                            &mut line_tokens[..last_idx],
                            body_over,
                            settings.theme_east_asia_is_ja,
                            settings.compress_cjk_kana,
                        );
                    }
                } else if raw_w > line_avail_w + 1e-3 {
                    compress_cjk_punct_on_line(
                        &mut line_tokens,
                        raw_w - line_avail_w,
                        settings.theme_east_asia_is_ja,
                        settings.compress_cjk_kana,
                    );
                }
            }
        }

        let justify_this_line = (para.align == ParaAlign::Justify && !is_last_line)
            || (para.align == ParaAlign::Distribute && (!para.thai_distribute || !is_last_line));

        let mut laid_out = position_line_items(
            para,
            avail_width_pt,
            settings,
            pool,
            marker_on_this_line,
            text_start_x,
            line_max_x,
            &line_tokens,
            metric_only_spaces,
            justify_this_line,
            ended_page_break,
            ended_column_break,
            line_br_style.as_ref(),
        );
        laid_out.token_end = cursor;
        lines.push(laid_out);

        if cursor >= tokens.len() && !trailing_blank_after_br && !trailing_blank_after_col_br {
            break;
        }
    }

    lines
}

fn resolve_ptab_pos(
    align: TabAlignKind,
    relative_to_margin: bool,
    avail_width_pt: f64,
    ind_left_pt: f64,
    ind_right_pt: f64,
) -> f64 {
    let (left, right) = if relative_to_margin {
        (0.0, avail_width_pt)
    } else {
        (ind_left_pt, (avail_width_pt - ind_right_pt).max(ind_left_pt))
    };
    match align {
        TabAlignKind::Center => (left + right) * 0.5,
        TabAlignKind::Right | TabAlignKind::Decimal => right,
        _ => left,
    }
}

/// Align the decimal separator by its shaped cluster position, including
/// all preceding segments when the run uses fallback fonts.
fn decimal_prefix(tokens: &[AtomicToken]) -> Option<f64> {
    let mut width = 0.0;
    for token in tokens {
        let AtomicToken::Word { segments, .. } = token else {
            width += token.natural_width();
            continue;
        };
        for seg in segments {
            if let Some(pos) = seg.text.find(['.', ',', '\u{066b}']) {
                for glyph in &seg.glyphs {
                    if glyph.text_range.contains(&pos) {
                        return Some(width);
                    }
                    width += glyph.x_advance_em * seg.render_size_pt;
                }
                return None;
            }
            width += seg.width_pt;
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn emit_tab_fill(
    leader: TabLeaderKind,
    style: &ResolvedRunStyle,
    is_list: bool,
    from_right: bool,
    left: f64,
    right: f64,
    pool: &mut FontPool,
    items: &mut Vec<(f64, PlacedInline)>,
    metric_probe_items: &mut Vec<PlacedInline>,
) {
    if leader != TabLeaderKind::None && right > left + 4.0 {
        let leader_ch = match leader {
            TabLeaderKind::Dot => '.',
            TabLeaderKind::Hyphen => '-',
            TabLeaderKind::Underscore => '_',
            TabLeaderKind::None => ' ',
        };
        let one = leader_ch.to_string();
        let unit_segs = shape_text_run(pool, &one, style, false);
        let unit_w: f64 = unit_segs.iter().map(|s| s.width_pt).sum();
        if unit_w > 0.5 {
            let span = right - left;
            if from_right && let Some(mut unit) = unit_segs.into_iter().next() {
                // A leader decorates the gap without adding a Latin run to
                // the complex-script line height. Defer its grid to the page.
                unit.leader_pitch_pt = Some(unit_w);
                unit.width_pt = span;
                items.push((left, PlacedInline::Text(unit)));
                return;
            }
            let (eff_span, dot_end_x) =
                if leader == TabLeaderKind::Dot && span > unit_w * 3.0 {
                    (span - 2.0 * unit_w, right - unit_w)
                } else {
                    (span, right)
                };
            let count = ((eff_span / unit_w).floor() as usize).min(256);
            if count > 0 {
                let leader_str = one.repeat(count);
                let l_segs = shape_text_run(pool, &leader_str, style, false);
                let mut lx = dot_end_x - (count as f64 * unit_w);
                for s in l_segs {
                    let sw = s.width_pt;
                    metric_probe_items.push(PlacedInline::Text(s.clone()));
                    items.push((lx, PlacedInline::Text(s)));
                    lx += sw;
                }
            }
        }
    } else if !is_list
        && right > left + 0.5
        && (style.underline
            || style.double_underline
            || style.strike
            || style.double_strike
            || style.highlight.is_some()
            || style.bg_color.is_some())
    {
        let tab_span = right - left;
        if let Some(mut deco_seg) = shape_text_run(pool, " ", style, false).into_iter().next() {
            deco_seg.text.clear();
            deco_seg.glyphs.clear();
            deco_seg.width_pt = tab_span;
            items.push((left, PlacedInline::Text(deco_seg)));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn position_line_items(
    para: &ParagraphIR,
    avail_width_pt: f64,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    marker: Option<(f64, Vec<ShapedSegment>)>,
    text_start_x: f64,
    line_max_x: f64,
    line_tokens: &[AtomicToken],
    metric_only_spaces: &[AtomicToken],
    justify: bool,
    ends_with_page_break: bool,
    ends_with_column_break: bool,
    br_run_style: Option<&ResolvedRunStyle>,
) -> LaidOutLine {
    let mut items: Vec<(f64, PlacedInline)> = Vec::new();
    let mut metric_probe_items: Vec<PlacedInline> = Vec::new();
    let mut referenced_footnotes: Vec<i64> = Vec::new();

    for tok in line_tokens {
        if let AtomicToken::Word {
            footnote_id: Some(fid),
            ..
        } = tok
        {
            referenced_footnotes.push(*fid);
        }
    }

    let mut marker_item_count = 0usize;
    if let Some((mut mx, segs)) = marker {
        for seg in segs {
            let w = seg.width_pt;
            metric_probe_items.push(PlacedInline::Text(seg.clone()));
            marker_item_count += 1;
            items.push((mx, PlacedInline::Text(seg)));
            mx += w;
        }
    }

    let is_any_tab = |t: &AtomicToken| {
        matches!(
            t,
            AtomicToken::Tab { .. } | AtomicToken::PositionalTab { .. }
        )
    };
    let has_tabs = line_tokens.iter().any(is_any_tab);

    if has_tabs && para.bidi {
        // Right-to-left tabbed layout: tab stops measure inward from the right paragraph edge,
        // and each inter-tab chunk is visually reordered via UAX #9 L2.
        let mut cur_from_right = (avail_width_pt - line_max_x).max(0.0);
        let mut idx = 0usize;
        while idx < line_tokens.len() {
            let tab_spec: Option<(TabStopIR, &ResolvedRunStyle)> = match &line_tokens[idx] {
                AtomicToken::Tab { style, is_list_tab } => {
                    let stop = if *is_list_tab {
                        TabStopIR {
                            pos_pt: resolve_list_tab_x(
                                cur_from_right,
                                para.ind_left_pt,
                                para.ind_first_line_pt,
                                settings.skip_hanging_numbering_tab || para.hanging_tab_cleared,
                                &para.tabs,
                                settings.default_tab_stop_pt,
                            ),
                            align: TabAlignKind::Left,
                            leader: TabLeaderKind::None,
                            is_num_tab: true,
                        }
                    } else {
                        resolve_tab_stop(
                            cur_from_right,
                            para.ind_left_pt,
                            para.ind_first_line_pt,
                            settings.no_tab_hang_ind || para.hanging_tab_cleared,
                            &para.tabs,
                            settings.default_tab_stop_pt,
                        )
                    };
                    Some((stop, style))
                }
                AtomicToken::PositionalTab {
                    align,
                    leader,
                    relative_to_margin,
                    style,
                } => {
                    let (start_r, end_r) = if *relative_to_margin {
                        (0.0, avail_width_pt)
                    } else {
                        (para.ind_left_pt, (avail_width_pt - para.ind_right_pt).max(para.ind_left_pt))
                    };
                    let pos_pt = match align {
                        TabAlignKind::Center => (start_r + end_r) * 0.5,
                        TabAlignKind::Right | TabAlignKind::Decimal => end_r,
                        _ => start_r,
                    };
                    Some((
                        TabStopIR {
                            pos_pt,
                            align: *align,
                            leader: *leader,
                            is_num_tab: false,
                        },
                        style,
                    ))
                }
                _ => None,
            };

            if let Some((stop, style)) = tab_spec {
                let chunk_start = idx + 1;
                let mut chunk_end = chunk_start;
                let mut chunk_w = 0.0f64;
                while chunk_end < line_tokens.len() && !is_any_tab(&line_tokens[chunk_end]) {
                    chunk_w += line_tokens[chunk_end].natural_width();
                    chunk_end += 1;
                }
                let rtl_max_from_right = (avail_width_pt - text_start_x).max(cur_from_right);
                let eff_stop_pos = if matches!(stop.align, TabAlignKind::Right | TabAlignKind::Decimal) {
                    stop.pos_pt.min(rtl_max_from_right)
                } else {
                    stop.pos_pt
                };
                let chunk_slice = &line_tokens[chunk_start..chunk_end];
                let ordered = visual_reorder_tokens(chunk_slice, true);
                let target_from_right = match stop.align {
                    TabAlignKind::Left | TabAlignKind::Clear => eff_stop_pos.max(cur_from_right),
                    TabAlignKind::Center => (eff_stop_pos - chunk_w * 0.5).max(cur_from_right),
                    TabAlignKind::Right => (eff_stop_pos - chunk_w).max(cur_from_right),
                    TabAlignKind::Decimal => {
                        // Stops are measured from the right edge, while the
                        // glyph advances below follow visual drawing order.
                        let prefix = decimal_prefix(&ordered).unwrap_or(0.0);
                        (eff_stop_pos - (chunk_w - prefix)).max(cur_from_right)
                    }
                };
                let is_trailing_justifiable = justify
                    && chunk_end == line_tokens.len()
                    && matches!(stop.align, TabAlignKind::Left | TabAlignKind::Clear);
                let mut chunk_spaces = 0usize;
                if is_trailing_justifiable {
                    for tok in chunk_slice {
                        if let AtomicToken::Spaces { space_count, .. } = tok {
                            chunk_spaces += *space_count;
                        }
                    }
                }
                let right_edge_x = (avail_width_pt - target_from_right).max(text_start_x);
                let is_list = matches!(line_tokens[idx], AtomicToken::Tab { is_list_tab: true, .. });
                if stop.leader != TabLeaderKind::None
                    || style.strike
                    || style.double_strike
                    || style.has_revision
                {
                    emit_tab_fill(
                        stop.leader, style, is_list, true, right_edge_x, avail_width_pt - cur_from_right,
                        pool, &mut items, &mut metric_probe_items,
                    );
                }
                let avail_chunk_w = (right_edge_x - text_start_x).max(0.0);
                let (mut x_draw, delta_sp) = if is_trailing_justifiable
                    && chunk_spaces > 0
                    && (avail_chunk_w - chunk_w).abs() > 0.05
                {
                    (text_start_x, (avail_chunk_w - chunk_w) / (chunk_spaces as f64))
                } else {
                    ((avail_width_pt - target_from_right - chunk_w).max(0.0), 0.0)
                };
                if para.kashida_level >= 1 && is_trailing_justifiable && chunk_spaces > 0 && delta_sp > 0.0 {
                    emit_rtl_kashida_tokens(
                        &ordered,
                        &mut x_draw,
                        delta_sp,
                        chunk_spaces,
                        para.kashida_level,
                        settings.compatibility_mode,
                        pool,
                        &mut items,
                        &mut metric_probe_items,
                    );
                } else {
                    for tok in &ordered {
                        emit_token_items(tok, &mut x_draw, delta_sp, &mut items, &mut metric_probe_items);
                    }
                }
                cur_from_right = target_from_right + chunk_w;
                idx = chunk_end;
            } else {
                let chunk_start = idx;
                let mut chunk_end = idx;
                let mut chunk_w = 0.0f64;
                while chunk_end < line_tokens.len() && !is_any_tab(&line_tokens[chunk_end]) {
                    chunk_w += line_tokens[chunk_end].natural_width();
                    chunk_end += 1;
                }
                let mut x_draw = (avail_width_pt - cur_from_right - chunk_w).max(0.0);
                let ordered = visual_reorder_tokens(&line_tokens[chunk_start..chunk_end], true);
                for tok in &ordered {
                    emit_token_items(tok, &mut x_draw, 0.0, &mut items, &mut metric_probe_items);
                }
                cur_from_right += chunk_w;
                idx = chunk_end;
            }
        }
    } else if has_tabs {
        let mut cur_x = text_start_x;
        let mut idx = 0usize;
        let mut used_non_left_or_leader_tab = false;
        while idx < line_tokens.len() {
            let tab_spec: Option<(TabStopIR, &ResolvedRunStyle)> = match &line_tokens[idx] {
                AtomicToken::Tab { style, is_list_tab } => {
                    let stop = if *is_list_tab {
                        TabStopIR {
                            pos_pt: resolve_list_tab_x(
                                cur_x,
                                para.ind_left_pt,
                                para.ind_first_line_pt,
                                settings.skip_hanging_numbering_tab || para.hanging_tab_cleared,
                                &para.tabs,
                                settings.default_tab_stop_pt,
                            ),
                            align: TabAlignKind::Left,
                            leader: TabLeaderKind::None,
                            is_num_tab: true,
                        }
                    } else {
                        resolve_tab_stop(
                            cur_x,
                            para.ind_left_pt,
                            para.ind_first_line_pt,
                            settings.no_tab_hang_ind || para.hanging_tab_cleared,
                            &para.tabs,
                            settings.default_tab_stop_pt,
                        )
                    };
                    Some((stop, style))
                }
                AtomicToken::PositionalTab {
                    align,
                    leader,
                    relative_to_margin,
                    style,
                } => {
                    let pos_pt = resolve_ptab_pos(
                        *align,
                        *relative_to_margin,
                        avail_width_pt,
                        para.ind_left_pt,
                        para.ind_right_pt,
                    );
                    Some((
                        TabStopIR {
                            pos_pt,
                            align: *align,
                            leader: *leader,
                            is_num_tab: false,
                        },
                        style,
                    ))
                }
                _ => None,
            };

            if let Some((stop, style)) = tab_spec {
                let is_ptab_here = matches!(line_tokens[idx], AtomicToken::PositionalTab { .. });
                let is_list_tab_token = matches!(
                    line_tokens[idx],
                    AtomicToken::Tab {
                        is_list_tab: true,
                        ..
                    }
                );
                if is_ptab_here
                    || is_list_tab_token
                    || stop.align != TabAlignKind::Left
                    || stop.leader != TabLeaderKind::None
                {
                    used_non_left_or_leader_tab = true;
                }
                let chunk_start = idx + 1;
                let mut chunk_end = chunk_start;
                let mut chunk_w = 0.0f64;
                while chunk_end < line_tokens.len() && !is_any_tab(&line_tokens[chunk_end]) {
                    chunk_w += line_tokens[chunk_end].natural_width();
                    chunk_end += 1;
                }

                let is_explicit_tab = matches!(
                    line_tokens[idx],
                    AtomicToken::Tab {
                        is_list_tab: false,
                        ..
                    }
                ) && para.tabs.iter().any(|t| {
                    t.align != TabAlignKind::Clear && (t.pos_pt - stop.pos_pt).abs() < 0.1
                });
                let eff_stop_pos = if matches!(stop.align, TabAlignKind::Right | TabAlignKind::Decimal) {
                    // A tab may pass a paragraph indent but never a wrapping
                    // obstacle. Use the same right limit as the fitting pass.
                    let clamp_x = tab_right_limit(para, is_explicit_tab, avail_width_pt, line_max_x);
                    stop.pos_pt.min(clamp_x)
                } else {
                    stop.pos_pt
                };
                let target_start_x = match stop.align {
                    TabAlignKind::Left | TabAlignKind::Clear => eff_stop_pos.max(cur_x),
                    TabAlignKind::Center => (eff_stop_pos - chunk_w * 0.5).max(cur_x),
                    TabAlignKind::Right => (eff_stop_pos - chunk_w).max(cur_x),
                    TabAlignKind::Decimal => {
                        let dp = decimal_prefix(&line_tokens[chunk_start..chunk_end]).unwrap_or(chunk_w);
                        (eff_stop_pos - dp).max(cur_x)
                    }
                };

                emit_tab_fill(
                    stop.leader, style, is_list_tab_token, false, cur_x, target_start_x,
                    pool, &mut items, &mut metric_probe_items,
                );

                cur_x = target_start_x;
                let chunk_slice = &line_tokens[chunk_start..chunk_end];
                let is_trailing_justifiable = justify
                    && chunk_end == line_tokens.len()
                    && matches!(stop.align, TabAlignKind::Left | TabAlignKind::Clear);
                let mut chunk_spaces = 0usize;
                if is_trailing_justifiable {
                    for tok in chunk_slice {
                        if let AtomicToken::Spaces { space_count, .. } = tok {
                            chunk_spaces += *space_count;
                        }
                    }
                }
                let avail_chunk_w = (line_max_x - cur_x).max(0.0);
                let chunk_hang_w = if is_trailing_justifiable
                    && chunk_w > avail_chunk_w
                    && allows_legacy_ascii_overhang(para, settings)
                {
                    chunk_slice
                        .last()
                        .and_then(ascii_overflow_punct_tail_width)
                        .unwrap_or(0.0)
                } else {
                    0.0
                };
                let eff_avail_chunk_w = avail_chunk_w + chunk_hang_w;
                let delta_sp = if is_trailing_justifiable
                    && chunk_spaces > 0
                    && (eff_avail_chunk_w - chunk_w).abs() > 0.05
                {
                    (eff_avail_chunk_w - chunk_w) / (chunk_spaces as f64)
                } else {
                    0.0
                };
                let chunk_has_rtl = chunk_slice.iter().any(|t| match t {
                    AtomicToken::Word { rtl, .. } | AtomicToken::Spaces { rtl, .. } => *rtl,
                    _ => false,
                });
                if chunk_has_rtl && chunk_slice.len() > 1 {
                    let ordered = visual_reorder_tokens(chunk_slice, para.bidi);
                    for tok in &ordered {
                        emit_token_items(tok, &mut cur_x, delta_sp, &mut items, &mut metric_probe_items);
                    }
                } else {
                    for tok in chunk_slice {
                        emit_token_items(tok, &mut cur_x, delta_sp, &mut items, &mut metric_probe_items);
                    }
                }
                idx = chunk_end;
            } else {
                let chunk_start = idx;
                let mut chunk_end = idx;
                while chunk_end < line_tokens.len() && !is_any_tab(&line_tokens[chunk_end]) {
                    chunk_end += 1;
                }
                let chunk_slice = &line_tokens[chunk_start..chunk_end];
                let chunk_has_rtl = chunk_slice.iter().any(|t| match t {
                    AtomicToken::Word { rtl, .. } | AtomicToken::Spaces { rtl, .. } => *rtl,
                    _ => false,
                });
                if chunk_has_rtl && chunk_slice.len() > 1 {
                    let ordered = visual_reorder_tokens(chunk_slice, para.bidi);
                    for tok in &ordered {
                        emit_token_items(tok, &mut cur_x, 0.0, &mut items, &mut metric_probe_items);
                    }
                } else {
                    for tok in chunk_slice {
                        emit_token_items(tok, &mut cur_x, 0.0, &mut items, &mut metric_probe_items);
                    }
                }
                idx = chunk_end;
            }
        }
        // ECMA-376 §17.3.1.13: centered or right-aligned lines containing only
        // leaderless left `<w:tab/>` stops (default or explicit `val="left"`)
        // align the full tabbed line extent within the column.
        if matches!(para.align, ParaAlign::Center | ParaAlign::Right)
            && !para.bidi
            && !used_non_left_or_leader_tab
        {
            let shift = match para.align {
                ParaAlign::Center => ((line_max_x - cur_x) * 0.5).max(0.0),
                ParaAlign::Right => (line_max_x - cur_x).max(0.0),
                _ => 0.0,
            };
            if shift > 0.05 {
                for (ix, _) in &mut items {
                    *ix += shift;
                }
            }
        }
    } else {
        let natural_w: f64 = line_tokens.iter().map(AtomicToken::natural_width).sum();
        let avail_w = (line_max_x - text_start_x).max(0.0);
        let mut total_spaces = 0usize;
        let mut only_auto_spaces = true;
        for tok in line_tokens {
            if let AtomicToken::Spaces {
                space_count,
                segments,
                ..
            } = tok
            {
                total_spaces += *space_count;
                if !segments.is_empty() {
                    only_auto_spaces = false;
                }
            }
        }

        let (effective_tokens, effective_natural_w) = (line_tokens, natural_w);
        let distribute_intra_clusters = para.align == ParaAlign::Distribute
            && avail_w > effective_natural_w + 0.5
            && ((para.thai_distribute && justify)
                || (!para.thai_distribute && total_spaces == 0 && effective_tokens.len() == 1));

        let cjk_justify_gaps: Vec<bool> = if para.align == ParaAlign::Justify
            && justify
            && !para.bidi
            && avail_w > effective_natural_w + 0.5
            && effective_tokens.len() > 1
        {
            let flags: Vec<bool> = (0..effective_tokens.len() - 1)
                .map(|ti| is_cjk_justify_boundary(&effective_tokens[ti], &effective_tokens[ti + 1]))
                .collect();
            let cjk_cnt = flags.iter().filter(|&&b| b).count();
            if cjk_cnt >= 3 { flags } else { Vec::new() }
        } else {
            Vec::new()
        };
        let cjk_gap_count = cjk_justify_gaps.iter().filter(|&&b| b).count();

        let (mut cur_x, delta_per_space, inter_token_gap, cjk_gap_pt) = if distribute_intra_clusters {
            (text_start_x, 0.0, 0.0, 0.0)
        } else if justify && cjk_gap_count > 0 {
            let diff = avail_w - effective_natural_w;
            if diff < 0.0 && total_spaces > 0 {
                (text_start_x, diff / (total_spaces as f64), 0.0, 0.0)
            } else {
                let total_slots = (total_spaces + cjk_gap_count) as f64;
                let per_slot = (diff / total_slots).max(0.0);
                (text_start_x, per_slot, 0.0, per_slot)
            }
        } else if justify && total_spaces > 0 {
            let hang_w = if effective_natural_w > avail_w
                && allows_legacy_ascii_overhang(para, settings)
            {
                effective_tokens
                    .last()
                    .and_then(ascii_overflow_punct_tail_width)
                    .unwrap_or(0.0)
            } else {
                0.0
            };
            let diff = (avail_w + hang_w) - effective_natural_w;
            let raw_delta = diff / (total_spaces as f64);
            let clamped = if only_auto_spaces && raw_delta > 6.0 {
                0.0
            } else {
                raw_delta
            };
            (text_start_x, clamped, 0.0, 0.0)
        } else if para.align == ParaAlign::Distribute
            && (!para.thai_distribute || justify)
            && effective_tokens.len() > 1
            && avail_w > effective_natural_w + 0.5
        {
            // CJK / East Asian `w:jc="distribute"` spreads characters evenly across the line width
            // even when there are zero ASCII spaces between ideographs.
            let diff = avail_w - effective_natural_w;
            (text_start_x, 0.0, diff / ((effective_tokens.len() - 1) as f64), 0.0)
        } else {
            let shift = match para.align {
                ParaAlign::Center => ((avail_w - effective_natural_w) * 0.5).max(0.0),
                ParaAlign::Right => (avail_w - effective_natural_w).max(0.0),
                ParaAlign::Left => 0.0,
                ParaAlign::Justify | ParaAlign::Distribute => {
                    if para.bidi {
                        (avail_w - effective_natural_w).max(0.0)
                    } else {
                        0.0
                    }
                }
            };
            // MS Word aligns the list marker together with the first line's text under
            // centered or opposite-edge justification so marker + suffix + heading form
            // one unified aligned line.
            if marker_item_count > 0 {
                let marker_shift = if para.bidi {
                    match para.align {
                        ParaAlign::Center => -((avail_w - effective_natural_w) * 0.5).max(0.0),
                        ParaAlign::Left => -(avail_w - effective_natural_w).max(0.0),
                        _ => 0.0,
                    }
                } else {
                    match para.align {
                        ParaAlign::Center | ParaAlign::Right if !effective_tokens.is_empty() => shift,
                        ParaAlign::Center | ParaAlign::Right => {
                            let marker_end_x = items[..marker_item_count]
                                .iter()
                                .map(|(ix, it)| {
                                    let w = match it {
                                        PlacedInline::Text(seg) => seg.width_pt,
                                        _ => 0.0,
                                    };
                                    *ix + w
                                })
                                .fold(f64::NEG_INFINITY, f64::max);
                            if marker_end_x.is_finite() {
                                match para.align {
                                    ParaAlign::Center => ((line_max_x - marker_end_x) * 0.5).max(0.0),
                                    ParaAlign::Right => (line_max_x - marker_end_x).max(0.0),
                                    _ => 0.0,
                                }
                            } else {
                                0.0
                            }
                        }
                        _ => 0.0,
                    }
                };
                if marker_shift.abs() > 1e-4 {
                    for (ix, _) in &mut items[..marker_item_count] {
                        *ix += marker_shift;
                    }
                }
            }
            (text_start_x + shift, 0.0, 0.0, 0.0)
        };

        let has_rtl = para.bidi
            || effective_tokens.iter().any(|t| match t {
                AtomicToken::Word { rtl, .. } | AtomicToken::Spaces { rtl, .. } => *rtl,
                _ => false,
            });

        if has_rtl && effective_tokens.len() > 1 {
            let ordered = visual_reorder_tokens(effective_tokens, para.bidi);
            if para.bidi
                && para.kashida_level >= 1
                && justify
                && total_spaces > 0
                && delta_per_space > 0.0
                && inter_token_gap == 0.0
            {
                emit_rtl_kashida_tokens(
                    &ordered,
                    &mut cur_x,
                    delta_per_space,
                    total_spaces,
                    para.kashida_level,
                    settings.compatibility_mode,
                    pool,
                    &mut items,
                    &mut metric_probe_items,
                );
            } else {
                for (ti, tok) in ordered.iter().enumerate() {
                    emit_token_items(
                        tok,
                        &mut cur_x,
                        delta_per_space,
                        &mut items,
                        &mut metric_probe_items,
                    );
                    if ti + 1 < ordered.len() && inter_token_gap > 0.0 {
                        cur_x += inter_token_gap;
                    }
                }
            }
        } else {
            for (ti, tok) in effective_tokens.iter().enumerate() {
                emit_token_items(
                    tok,
                    &mut cur_x,
                    delta_per_space,
                    &mut items,
                    &mut metric_probe_items,
                );
                if ti + 1 < effective_tokens.len() {
                    if inter_token_gap > 0.0 {
                        cur_x += inter_token_gap;
                    } else if cjk_gap_pt > 0.0 && cjk_justify_gaps.get(ti).copied().unwrap_or(false) {
                        cur_x += cjk_gap_pt;
                    }
                }
            }
        }
        if distribute_intra_clusters {
            distribute_line_clusters(&mut items, text_start_x, avail_w);
        }
    }

    if metric_probe_items.is_empty() && !metric_only_spaces.is_empty() {
        for tok in metric_only_spaces {
            if let AtomicToken::Spaces { segments, .. } = tok {
                for seg in segments {
                    metric_probe_items.push(PlacedInline::Text(seg.clone()));
                }
            }
        }
    }

    if para.text_alignment_center
        && metric_probe_items
            .iter()
            .any(|it| matches!(it, PlacedInline::Image(im) if im.position_pt.abs() <= 0.05))
    {
        let mut text_asc = 0.0f64;
        let mut text_desc = 0.0f64;
        let mut has_text = false;
        for it in &metric_probe_items {
            if let PlacedInline::Text(seg) = it {
                if seg.text.chars().any(|c| !c.is_whitespace()) {
                    has_text = true;
                    let sz = seg.style.size_pt;
                    text_asc = text_asc.max(seg.style.win_ascent_ratio * sz);
                    text_desc = text_desc.max(seg.style.win_descent_ratio * sz);
                }
            }
        }
        if has_text {
            let mid_rel = 0.5 * (text_asc - text_desc);
            for (_, it) in &mut items {
                if let PlacedInline::Image(img) = it {
                    if img.position_pt.abs() <= 0.05 {
                        let box_h = img.height_pt + img.effect_top_pt + img.effect_bottom_pt;
                        img.position_pt = mid_rel - 0.5 * box_h;
                    }
                }
            }
            for it in &mut metric_probe_items {
                if let PlacedInline::Image(img) = it {
                    if img.position_pt.abs() <= 0.05 {
                        let box_h = img.height_pt + img.effect_top_pt + img.effect_bottom_pt;
                        img.position_pt = mid_rel - 0.5 * box_h;
                    }
                }
            }
        }
    }

    let (height_pt, visual_height_pt, baseline_offset_pt, max_descent_pt, top_extra_lead_pt, bot_extra_lead_pt) =
        compute_word_line_vertical(&metric_probe_items, marker_item_count, para, settings, br_run_style);

    let has_revision = placed_items_have_revision(&items);
    LaidOutLine {
        items,
        y_skip_before_pt: 0.0,
        y_skip_from_clear_break: false,
        height_pt,
        visual_height_pt,
        baseline_offset_pt,
        max_descent_pt,
        top_extra_lead_pt,
        bot_extra_lead_pt,
        ends_with_page_break,
        ends_with_column_break,
        token_end: 0,
        referenced_footnotes,
        has_revision,
    }
}

/// Computes available horizontal line segments inside `[col_x + base_left_rel, col_x + base_right_rel]`
/// at vertical band `[line_y, line_y + est_line_h]` after subtracting active [`FloatExclusion`]s.
pub fn compute_line_horizontal_slots(
    col_x: f64,
    base_left_rel: f64,
    base_right_rel: f64,
    line_y: f64,
    est_line_h: f64,
    tb_line_h: f64,
    exclusions: &[FloatExclusion],
) -> LineSlotResult {
    const MIN_SLOT_W_PT: f64 = 18.0;
    let abs_l = col_x + base_left_rel;
    let abs_r = col_x + base_right_rel;
    if exclusions.is_empty() || abs_r <= abs_l + 4.0 {
        return LineSlotResult::Slots(vec![(base_left_rel, base_right_rel)]);
    }

    let band_top = line_y + 0.5;
    let band_bot = line_y + est_line_h.max(4.0) - 0.5;
    let tb_band_bot = line_y + tb_line_h.max(4.0) - 0.5;
    let mut tb_clear_y: Option<f64> = None;
    let mut blocked: Vec<(f64, f64, f64)> = Vec::new(); // (bx0, bx1, y_bottom)

    for ex in exclusions {
        if ex.wrap_mode == WrapMode::None {
            continue;
        }
        let is_full_width_block =
            ex.x_left_pt <= abs_l + MIN_SLOT_W_PT && ex.x_right_pt >= abs_r - MIN_SLOT_W_PT;
        let eff_bot = if ex.wrap_mode == WrapMode::TopAndBottom || is_full_width_block {
            tb_band_bot
        } else {
            band_bot
        };
        if ex.y_bottom_pt <= band_top || ex.y_top_pt >= eff_bot {
            continue;
        }
        if ex.x_right_pt <= abs_l + 0.5 || ex.x_left_pt >= abs_r - 0.5 {
            continue;
        }
        match ex.wrap_mode {
            WrapMode::None => {}
            WrapMode::TopAndBottom => {
                tb_clear_y = Some(tb_clear_y.map_or(ex.y_bottom_pt, |y| y.max(ex.y_bottom_pt)));
            }
            WrapMode::Square(side) | WrapMode::Tight(side) | WrapMode::Through(side) => {
                let (bx0, bx1) = match side {
                    WrapSide::BothSides => (ex.x_left_pt, ex.x_right_pt),
                    WrapSide::Left => (ex.x_left_pt, abs_r),
                    WrapSide::Right => (abs_l, ex.x_right_pt),
                    WrapSide::Largest => {
                        let left_gap = (ex.x_left_pt - abs_l).max(0.0);
                        let right_gap = (abs_r - ex.x_right_pt).max(0.0);
                        if left_gap >= right_gap {
                            (ex.x_left_pt, abs_r)
                        } else {
                            (abs_l, ex.x_right_pt)
                        }
                    }
                };
                let c0 = bx0.max(abs_l);
                let c1 = bx1.min(abs_r);
                if c1 > c0 + 0.25 {
                    blocked.push((c0, c1, ex.y_bottom_pt));
                }
            }
        }
    }

    if let Some(clear_y) = tb_clear_y {
        return LineSlotResult::PushDown(clear_y);
    }
    if blocked.is_empty() {
        return LineSlotResult::Slots(vec![(base_left_rel, base_right_rel)]);
    }

    let min_clear_y = blocked
        .iter()
        .map(|&(_, _, yb)| yb)
        .fold(f64::INFINITY, f64::min);
    let max_full_block_y = blocked
        .iter()
        .filter(|&&(b0, b1, _)| b0 <= abs_l + MIN_SLOT_W_PT && b1 >= abs_r - MIN_SLOT_W_PT)
        .map(|&(_, _, yb)| yb)
        .fold(f64::NEG_INFINITY, f64::max);
    let push_clear_y = if max_full_block_y.is_finite() {
        max_full_block_y
    } else {
        min_clear_y
    };

    blocked.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut merged: Vec<(f64, f64)> = Vec::with_capacity(blocked.len());
    for (b0, b1, _) in blocked {
        if let Some(last) = merged.last_mut() {
            if b0 <= last.1 + 0.5 {
                last.1 = last.1.max(b1);
                continue;
            }
        }
        merged.push((b0, b1));
    }

    let mut slots: Vec<(f64, f64)> = Vec::new();
    let mut cur = abs_l;
    for (b0, b1) in merged {
        if b0 - cur >= MIN_SLOT_W_PT {
            slots.push((cur - col_x, b0 - col_x));
        }
        cur = cur.max(b1);
    }
    if abs_r - cur >= MIN_SLOT_W_PT {
        slots.push((cur - col_x, abs_r - col_x));
    }

    if slots.is_empty() {
        LineSlotResult::PushDown(if push_clear_y.is_finite() {
            push_clear_y
        } else {
            line_y + est_line_h
        })
    } else {
        LineSlotResult::Slots(slots)
    }
}

/// Computes the vertical coordinate immediately below floats cleared by
/// `<w:br w:type="textWrapping" w:clear="left|right|all"/>` (ECMA-376 §17.3.3.1).
fn compute_clear_floats_y(
    clear: LineBreakClear,
    col_x: f64,
    base_left_rel: f64,
    base_right_rel: f64,
    cur_y: f64,
    exclusions: &[FloatExclusion],
) -> f64 {
    if clear == LineBreakClear::None {
        return cur_y;
    }
    let abs_l = col_x + base_left_rel;
    let abs_r = col_x + base_right_rel;
    let abs_mid = (abs_l + abs_r) * 0.5;
    let mut target_y = cur_y;
    for ex in exclusions {
        if ex.wrap_mode == WrapMode::None || ex.y_bottom_pt <= cur_y + 0.05 {
            continue;
        }
        if ex.x_right_pt <= abs_l + 0.5 || ex.x_left_pt >= abs_r - 0.5 {
            continue;
        }
        let matches_side = match clear {
            LineBreakClear::All => true,
            LineBreakClear::Left => ex.x_left_pt < abs_mid,
            LineBreakClear::Right => ex.x_right_pt > abs_mid,
            LineBreakClear::None => false,
        };
        if matches_side {
            target_y = target_y.max(ex.y_bottom_pt);
        }
    }
    target_y
}

/// Breaks a [`ParagraphIR`] into [`LaidOutLine`]s while flowing around active page [`FloatExclusion`]s.
///
/// Falls back to zero-overhead [`layout_paragraph_lines`] when no exclusion intersects the column.
#[allow(clippy::too_many_arguments)]
pub fn layout_paragraph_lines_with_floats(
    para: &ParagraphIR,
    col_x: f64,
    avail_width_pt: f64,
    start_y: f64,
    col_bottom_y: f64,
    exclusions: &[FloatExclusion],
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> Vec<LaidOutLine> {
    layout_paragraph_lines_with_floats_from_token(
        para,
        col_x,
        avail_width_pt,
        start_y,
        col_bottom_y,
        0,
        exclusions,
        settings,
        pool,
        math_measurer,
        field_ctx,
    )
}

/// Breaks a [`ParagraphIR`] starting at `start_token` while flowing around active [`FloatExclusion`]s.
#[allow(clippy::too_many_arguments)]
pub fn layout_paragraph_lines_with_floats_from_token(
    para: &ParagraphIR,
    col_x: f64,
    avail_width_pt: f64,
    start_y: f64,
    col_bottom_y: f64,
    start_token: usize,
    exclusions: &[FloatExclusion],
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> Vec<LaidOutLine> {
    let any_relevant = exclusions.iter().any(|ex| {
        ex.wrap_mode != WrapMode::None
            && ex.y_bottom_pt > start_y + 0.5
            && ex.x_right_pt > col_x - 36.0
            && ex.x_left_pt < col_x + avail_width_pt + 36.0
    });
    if !any_relevant {
        return layout_paragraph_lines_from_token(
            para,
            avail_width_pt,
            start_token,
            settings,
            pool,
            math_measurer,
            field_ctx,
        );
    }

    if let Some((half_slot_pt, _)) = para.endnote_separator {
        if start_token > 0 {
            return Vec::new();
        }
        let h = (2.0 * half_slot_pt).max(1.0);
        return vec![LaidOutLine {
            items: Vec::new(),
            y_skip_before_pt: 0.0,
            y_skip_from_clear_break: false,
            height_pt: h,
            visual_height_pt: h,
            baseline_offset_pt: half_slot_pt,
            max_descent_pt: half_slot_pt,
            top_extra_lead_pt: 0.0,
            bot_extra_lead_pt: 0.0,
            ends_with_page_break: false,
            ends_with_column_break: false,
            token_end: 0,
            referenced_footnotes: Vec::new(),
            has_revision: false,
        }];
    }

    let compress_cjk = settings.compress_cjk_punctuation
        && !para.bidi
        && matches!(para.align, ParaAlign::Justify | ParaAlign::Distribute);
    let legacy_ja_grid_wrap = compress_cjk
        && settings.theme_east_asia_is_ja
        && settings.use_fe_layout
        && settings.compatibility_mode <= 14
        && para.snap_to_grid
        && para.doc_grid_line_pitch_pt.is_some()
        && para.doc_grid_char_delta_pt.abs() < 1e-4
        && !matches!(para.line_spacing, LineSpacingRule::Exact(_));
    let mut tokens = tokenize_paragraph(para, avail_width_pt, settings, pool, math_measurer, field_ctx);
    let kern_punct_pairs = !compress_cjk
        && settings.use_fe_layout
        && !settings.no_punctuation_kerning
        && !para.bidi
        && para.doc_grid_char_delta_pt.abs() < 1e-4;
    if compress_cjk || kern_punct_pairs {
        apply_cjk_punct_pair_compression(
            &mut tokens,
            settings.theme_east_asia_is_ja,
            !compress_cjk,
        );
    }
    let marker_placement = if start_token == 0 {
        para.list_marker.as_ref().and_then(|lm| {
            if lm.text.is_empty() {
                return None;
            }
            let segs = shape_text_run(pool, &lm.text, &lm.style, para.bidi || lm.style.rtl);
            let w: f64 = segs.iter().map(|s| s.width_pt).sum();
            Some(MarkerPlacement {
                segments: segs,
                width_pt: w,
                align: lm.align,
            })
        })
    } else {
        None
    };

    let (est_h, est_vis_h, est_base, est_desc, est_top_lead, est_bot_lead) =
        compute_word_line_vertical(&[], 0, para, settings, None);

    if start_token >= tokens.len() && marker_placement.is_none() {
        if start_token > 0 {
            return Vec::new();
        }
        let (base_l, base_r) = if para.bidi {
            let l = para.ind_right_pt;
            let r = (avail_width_pt - (para.ind_left_pt + para.ind_first_line_pt)).max(l + 12.0);
            (l, r)
        } else {
            let l = para.ind_left_pt + para.ind_first_line_pt;
            let r = (avail_width_pt - para.ind_right_pt).max(l + 12.0);
            (l, r)
        };
        let mut sim_y = start_y;
        for _ in 0..64 {
            match compute_line_horizontal_slots(col_x, base_l, base_r, sim_y, est_h, est_vis_h, exclusions) {
                LineSlotResult::Slots(_) => break,
                LineSlotResult::PushDown(ny) if ny > sim_y + 0.1 && ny < col_bottom_y => {
                    sim_y = ny;
                }
                LineSlotResult::PushDown(ny) => {
                    sim_y = ny.max(sim_y);
                    break;
                }
            }
        }
        return vec![LaidOutLine {
            items: Vec::new(),
            y_skip_before_pt: (sim_y - start_y).max(0.0),
            y_skip_from_clear_break: false,
            height_pt: est_h,
            visual_height_pt: est_vis_h,
            baseline_offset_pt: est_base,
            max_descent_pt: est_desc,
            top_extra_lead_pt: est_top_lead,
            bot_extra_lead_pt: est_bot_lead,
            ends_with_page_break: false,
            ends_with_column_break: false,
            token_end: 0,
            referenced_footnotes: Vec::new(),
            has_revision: false,
        }];
    }

    let eff_ind_right = effective_right_indent_pt(para, avail_width_pt);
    let mut lines: Vec<LaidOutLine> = Vec::new();
    let mut cursor = start_token;
    let mut marker_pending = marker_placement.is_some();
    let mut trailing_blank_after_br = false;
    let mut trailing_blank_after_col_br = false;
    let hyph_enabled = settings.auto_hyphenation && !para.suppress_hyphens;
    let hyph_zone_pt = settings.hyphenation_zone_pt.max(0.0);
    let shrink_k = 2.0f64;
    let mut sim_y = start_y;
    let mut pending_clear_y: Option<f64> = None;
    let mut pending_y_skip_pt = 0.0f64;
    let mut pending_skip_from_clear = false;
    let mut retry_slots_override: Option<Vec<(f64, f64)>> = None;
    let mut tall_line_retried = false;

    while cursor < tokens.len()
        || trailing_blank_after_br
        || trailing_blank_after_col_br
        || (lines.is_empty() && marker_pending)
    {
        let line_start_cursor = cursor;
        let line_start_marker_pending = marker_pending;
        let line_start_trailing_br = trailing_blank_after_br;
        let line_start_trailing_col_br = trailing_blank_after_col_br;
        let line_start_pending_clear = pending_clear_y;
        let line_start_pending_y_skip = pending_y_skip_pt;
        let line_start_pending_skip_clear = pending_skip_from_clear;
        let mut line_mutated_token: Option<(usize, AtomicToken)> = None;
        if cursor >= tokens.len() && trailing_blank_after_br {
            trailing_blank_after_br = false;
        }
        if cursor >= tokens.len() && trailing_blank_after_col_br {
            trailing_blank_after_col_br = false;
        }
        let leading_break_before_content = marker_pending
            && matches!(
                tokens.get(cursor),
                Some(AtomicToken::ForcedPageBreak | AtomicToken::ForcedColumnBreak)
            )
            && cursor + 1 < tokens.len();
        let is_first_line = (start_token == 0 && lines.is_empty()) || (marker_pending && !leading_break_before_content);
        let eff_first_line = if is_first_line {
            effective_first_line_indent_pt(para, &tokens, avail_width_pt, eff_ind_right)
        } else {
            0.0
        };
        let (base_left_rel, base_right_rel, base_raw_right_rel) = if para.bidi {
            let right_ind = para.ind_left_pt + eff_first_line;
            let l = para.ind_right_pt;
            let raw_r = avail_width_pt - right_ind;
            let r = raw_r.max(l + 12.0);
            (l, r, raw_r)
        } else {
            let l = para.ind_left_pt + eff_first_line;
            let raw_r = avail_width_pt - eff_ind_right;
            let r = raw_r.max(l + 12.0);
            (l, r, raw_r)
        };

        let orig_sim_y = sim_y;
        let mut line_skip_from_clear = std::mem::take(&mut pending_skip_from_clear);
        if let Some(cy) = pending_clear_y.take() {
            if cy > sim_y + 0.05 && sim_y < col_bottom_y - 0.5 {
                sim_y = cy;
                line_skip_from_clear = true;
            }
        }
        // A leading `<w:br w:type="textWrapping" w:clear="left|right|all"/>` at line start
        // jumps vertically below active floats without synthesizing a blank line above them.
        if let Some(&AtomicToken::ForcedClearBreak(ck)) = tokens.get(cursor) {
            if sim_y < col_bottom_y - 0.5 {
                let cy = compute_clear_floats_y(
                    ck,
                    col_x,
                    base_left_rel,
                    base_right_rel,
                    sim_y,
                    exclusions,
                );
                if cy > sim_y + 0.05 {
                    cursor += 1;
                    pending_y_skip_pt += cy - orig_sim_y;
                    pending_skip_from_clear = true;
                    sim_y = cy;
                    if cursor >= tokens.len() {
                        trailing_blank_after_br = true;
                    }
                    continue;
                }
            }
        }

        let tb_check_h = match para.line_spacing {
            LineSpacingRule::Auto(mult) if mult > 1.2 => est_vis_h,
            _ => est_h,
        };
        let active_slots = if let Some(forced_slots) = retry_slots_override.take() {
            forced_slots
        } else if sim_y < col_bottom_y - 0.5 {
            let mut resolved_slots = vec![(base_left_rel, base_right_rel)];
            for _ in 0..64 {
                match compute_line_horizontal_slots(
                    col_x,
                    base_left_rel,
                    base_right_rel,
                    sim_y,
                    est_h,
                    tb_check_h,
                    exclusions,
                ) {
                    LineSlotResult::Slots(s) => {
                        resolved_slots = s;
                        break;
                    }
                    LineSlotResult::PushDown(ny) => {
                        if ny > sim_y + 0.1 {
                            sim_y = ny;
                            if sim_y >= col_bottom_y - 0.5 {
                                resolved_slots = vec![(base_left_rel, base_right_rel)];
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                }
            }
            resolved_slots
        } else {
            // Lines already overflowing past the current page's bottom will land on the next page
            // where this page's floats do not apply.
            vec![(base_left_rel, base_right_rel)]
        };

        let y_skip_before_pt = (sim_y - orig_sim_y).max(0.0) + std::mem::take(&mut pending_y_skip_pt);
        let mut combined_items: Vec<(f64, PlacedInline)> = Vec::new();
        let mut combined_fns: Vec<i64> = Vec::new();
        let mut max_h = 0.0f64;
        let mut max_vis_h = 0.0f64;
        let mut max_base = 0.0f64;
        let mut max_desc = 0.0f64;
        let mut max_top_lead = 0.0f64;
        let mut max_bot_lead = 0.0f64;
        let mut any_page_break = false;
        let mut any_column_break = false;

        for (slot_idx, &(slot_l, slot_r)) in active_slots.iter().enumerate() {
            if slot_idx > 0 && cursor >= tokens.len() {
                break;
            }
            let mut slot_max_x = slot_r.max(slot_l + 8.0);
            // ECMA-376 §17.3.1.12: when a left-side wrapping float pushes a paragraph's first line
            // past its left indent, MS Word still applies positive `firstLine` indentation relative
            // to the float's right edge rather than absorbing it into the float width.
            let mut cur_x = if is_first_line
                && slot_idx == 0
                && !para.bidi
                && para.list_marker.is_none()
                && para.ind_first_line_pt > 0.5
                && slot_l > base_left_rel + 0.5
                && slot_l + para.ind_first_line_pt + 18.0 <= slot_max_x
            {
                slot_l + para.ind_first_line_pt
            } else {
                slot_l
            };
            let mut line_tokens: Vec<AtomicToken> = Vec::new();
            let mut marker_on_this_slot: Option<(f64, Vec<ShapedSegment>)> = None;

            if marker_pending && !leading_break_before_content && slot_idx == 0 {
                marker_pending = false;
                if let Some(ref mp) = marker_placement {
                    let suffix = para
                        .list_marker
                        .as_ref()
                        .map_or(MarkerSuffixKind::Tab, |m| m.suffix);
                    let skip_list_hang =
                        settings.skip_hanging_numbering_tab || para.hanging_tab_cleared;
                    if para.bidi {
                        let anchor_r = slot_max_x;
                        let marker_x = match mp.align {
                            MarkerAlignKind::Start => anchor_r - mp.width_pt,
                            MarkerAlignKind::Center => anchor_r - mp.width_pt * 0.5,
                            MarkerAlignKind::End => anchor_r,
                        };
                        marker_on_this_slot = Some((marker_x, mp.segments.clone()));
                        let after_marker_from_right = (avail_width_pt - marker_x).max(0.0);
                        let text_from_right = match suffix {
                            MarkerSuffixKind::Tab => resolve_list_tab_x(
                                after_marker_from_right,
                                para.ind_left_pt,
                                eff_first_line,
                                skip_list_hang,
                                &para.tabs,
                                settings.default_tab_stop_pt,
                            ),
                            MarkerSuffixKind::Space => {
                                after_marker_from_right + para.p_mark_style.size_pt * 0.25
                            }
                            MarkerSuffixKind::Nothing => after_marker_from_right,
                        };
                        slot_max_x = (avail_width_pt - text_from_right).max(slot_l + 8.0);
                    } else {
                        let marker_x = match mp.align {
                            MarkerAlignKind::Start => slot_l,
                            MarkerAlignKind::Center => slot_l - mp.width_pt * 0.5,
                            MarkerAlignKind::End => slot_l - mp.width_pt,
                        };
                        marker_on_this_slot = Some((marker_x, mp.segments.clone()));
                        let after_marker_x = marker_x + mp.width_pt;
                        match suffix {
                            MarkerSuffixKind::Tab => {
                                let tab_x = resolve_list_tab_x(
                                    after_marker_x,
                                    slot_l.max(para.ind_left_pt),
                                    eff_first_line,
                                    skip_list_hang,
                                    &para.tabs,
                                    settings.default_tab_stop_pt,
                                );
                                if matches!(para.align, ParaAlign::Center | ParaAlign::Right)
                                    && tab_x > slot_max_x - 1.0
                                    && after_marker_x + para.p_mark_style.size_pt * 0.25 < slot_max_x
                                {
                                    cur_x = after_marker_x + para.p_mark_style.size_pt * 0.25;
                                } else {
                                    cur_x = tab_x;
                                }
                            }
                            MarkerSuffixKind::Space => {
                                cur_x = after_marker_x + para.p_mark_style.size_pt * 0.25;
                            }
                            MarkerSuffixKind::Nothing => {
                                cur_x = after_marker_x;
                            }
                        }
                    }
                }
            }

            // Skip leading breakable spaces at the start of a wrapped slot (other than the very start of paragraph).
            if !(is_first_line && slot_idx == 0) && slot_idx > 0 {
                while cursor < tokens.len() && tokens[cursor].is_trailing_space() {
                    cursor += 1;
                }
                if cursor >= tokens.len() {
                    break;
                }
            }

            let text_start_x = cur_x;
            let raw_slot_max_x = if slot_idx == 0 && base_raw_right_rel <= base_left_rel {
                base_raw_right_rel
            } else {
                slot_max_x
            };
            let raw_line_avail_w = raw_slot_max_x - text_start_x;
            let line_avail_w = if raw_line_avail_w <= 0.0 {
                0.0
            } else {
                (slot_max_x - text_start_x).max(0.0)
            };
            let mut acc_w = 0.0f64;
            let mut trailing_sp_w = 0.0f64;
            let mut space_count = 0usize;
            let mut space_total_w = 0.0f64;
            let mut punct_shrink_total_pt = 0.0f64;
            let mut cjk_overflow_hang_pt = 0.0f64;
            let mut ended_mandatory = false;
            let mut ended_page_break = false;
            let mut ended_column_break = false;
            let mut slot_br_style: Option<ResolvedRunStyle> = None;
            let mut active_non_left_tab: Option<(TabAlignKind, f64, f64)> = None;
            let has_later_slot = slot_idx + 1 < active_slots.len();

            while cursor < tokens.len() {
                let mut tok = tokens[cursor].clone();
                if ((compress_cjk
                    && !(settings.theme_east_asia_is_ja
                        && settings.compatibility_mode >= 15
                        && is_first_line))
                    || para.top_line_punct)
                    && line_tokens.is_empty()
                    && acc_w == 0.0
                {
                    compress_line_start_opening_cjk(&mut tok, settings.theme_east_asia_is_ja);
                }
                match tok {
                    AtomicToken::ForcedLineBreak => {
                        cursor += 1;
                        ended_mandatory = true;
                        if cursor >= tokens.len() {
                            trailing_blank_after_br = true;
                        }
                        break;
                    }
                    AtomicToken::ForcedStyledLineBreak(st) => {
                        slot_br_style = Some(*st);
                        cursor += 1;
                        ended_mandatory = true;
                        if cursor >= tokens.len() {
                            trailing_blank_after_br = true;
                        }
                        break;
                    }
                    AtomicToken::ForcedClearBreak(ck) => {
                        cursor += 1;
                        ended_mandatory = true;
                        let cy = compute_clear_floats_y(
                            ck,
                            col_x,
                            base_left_rel,
                            base_right_rel,
                            sim_y,
                            exclusions,
                        );
                        if cy > sim_y + 0.05 {
                            pending_clear_y = Some(cy);
                        }
                        if cursor >= tokens.len() {
                            trailing_blank_after_br = true;
                        }
                        break;
                    }
                    AtomicToken::ForcedColumnBreak => {
                        cursor += 1;
                        ended_mandatory = true;
                        ended_column_break = true;
                        if cursor >= tokens.len() {
                            trailing_blank_after_col_br = true;
                        }
                        break;
                    }
                    AtomicToken::ForcedPageBreak => {
                        cursor += 1;
                        if para.in_table {
                            continue;
                        }
                        ended_mandatory = true;
                        ended_page_break = true;
                        break;
                    }
                    AtomicToken::Spaces {
                        width_pt,
                        shrinkable_count,
                        shrinkable_w_pt,
                        ..
                    } => {
                        acc_w += width_pt;
                        trailing_sp_w += width_pt;
                        space_count += shrinkable_count;
                        space_total_w += shrinkable_w_pt;
                        line_tokens.push(tok);
                        cursor += 1;
                    }
                    AtomicToken::Tab { is_list_tab, .. } => {
                        if let Some((prev_align, prev_stop_x, prev_acc)) = active_non_left_tab.take() {
                            match prev_align {
                                TabAlignKind::Right | TabAlignKind::Decimal => {
                                    acc_w = (prev_stop_x - text_start_x).max(acc_w);
                                }
                                TabAlignKind::Center => {
                                    let seg_w = (acc_w - prev_acc).max(0.0);
                                    acc_w = (prev_stop_x + seg_w * 0.5 - text_start_x).max(acc_w);
                                }
                                _ => {}
                            }
                        }
                        let abs_x = text_start_x + (acc_w - trailing_sp_w);
                    let mut stop = if is_list_tab {
                        TabStopIR {
                            pos_pt: resolve_list_tab_x(
                                abs_x,
                                para.ind_left_pt,
                                para.ind_first_line_pt,
                                settings.skip_hanging_numbering_tab || para.hanging_tab_cleared,
                                &para.tabs,
                                settings.default_tab_stop_pt,
                            ),
                            align: TabAlignKind::Left,
                            leader: TabLeaderKind::None,
                            is_num_tab: true,
                        }
                    } else {
                        resolve_tab_stop(
                            abs_x,
                            para.ind_left_pt,
                            para.ind_first_line_pt,
                            settings.no_tab_hang_ind || para.hanging_tab_cleared,
                            &para.tabs,
                            settings.default_tab_stop_pt,
                        )
                    };
                    let is_explicit_tab = !is_list_tab
                        && para.tabs.iter().any(|t| {
                            t.align != TabAlignKind::Clear && (t.pos_pt - stop.pos_pt).abs() < 0.1
                        });
                    let slot_tab_clamp_x = tab_right_limit(para, is_explicit_tab, avail_width_pt, slot_max_x);
                    if matches!(stop.align, TabAlignKind::Right | TabAlignKind::Decimal) {
                        stop.pos_pt = stop.pos_pt.min(slot_tab_clamp_x);
                    }
                        if matches!(stop.align, TabAlignKind::Left)
                            && stop.pos_pt > slot_tab_clamp_x + 1.0
                            && !line_tokens.is_empty()
                        {
                            cursor += 1;
                            break;
                        }
                        trailing_sp_w = 0.0;
                        if matches!(stop.align, TabAlignKind::Left) {
                            acc_w = (stop.pos_pt - text_start_x).max(acc_w);
                            active_non_left_tab = None;
                        } else {
                            active_non_left_tab = Some((stop.align, stop.pos_pt, acc_w));
                        }
                        line_tokens.push(tok);
                        cursor += 1;
                    }
                    AtomicToken::PositionalTab {
                        align,
                        relative_to_margin,
                        ..
                    } => {
                        let target_x = resolve_ptab_pos(
                            align,
                            relative_to_margin,
                            avail_width_pt,
                            para.ind_left_pt,
                            para.ind_right_pt,
                        )
                        .clamp(slot_l, slot_max_x);
                        trailing_sp_w = 0.0;
                        if matches!(align, TabAlignKind::Left) {
                            acc_w = (target_x - text_start_x).max(acc_w);
                            active_non_left_tab = None;
                        } else {
                            active_non_left_tab = Some((align, target_x, acc_w));
                        }
                        line_tokens.push(tok);
                        cursor += 1;
                    }
                    AtomicToken::Word {
                        ref raw_text,
                        ref style,
                        rtl,
                        width_pt,
                        ..
                    } => {
                        let prev_visible_w = acc_w - trailing_sp_w;
                        let prev_spaces = space_count;
                        let cand_visible_w = acc_w + width_pt;
                        let kashida_reserve = if settings.compatibility_mode >= 15
                            && para.align == ParaAlign::Justify
                            && para.bidi
                            && para.kashida_level >= 2
                            && active_non_left_tab.is_none()
                            && (cursor + 1 < tokens.len() || !lines.is_empty())
                        {
                            arabic_kashida_line_reserve(&line_tokens, &tok, para.kashida_level)
                        } else {
                            0.0
                        };
                        if cand_visible_w + kashida_reserve <= line_avail_w + 1e-3 {
                            if compress_cjk {
                                punct_shrink_total_pt += available_cjk_punct_shrink_pt(
                                    &tok,
                                    settings.theme_east_asia_is_ja,
                                );
                            }
                            acc_w = cand_visible_w;
                            trailing_sp_w = 0.0;
                            line_tokens.push(tok);
                            cursor += 1;
                            continue;
                        }
                        if compress_cjk
                            && active_non_left_tab.is_none()
                            && prev_visible_w <= line_avail_w + punct_shrink_total_pt + 1e-3
                        {
                            let cand_punct_shrink = available_cjk_punct_shrink_pt(
                                &tok,
                                settings.theme_east_asia_is_ja,
                            );
                            let raw_punct_shrink = punct_shrink_total_pt + cand_punct_shrink;
                            let total_punct_shrink = if legacy_ja_grid_wrap {
                                raw_punct_shrink.min(para.p_mark_style.size_pt * 0.5)
                            } else {
                                raw_punct_shrink
                            };
                            let overflow = cand_visible_w - line_avail_w;
                            if total_punct_shrink > 0.0 && overflow <= total_punct_shrink + 1e-3 {
                                punct_shrink_total_pt = raw_punct_shrink;
                                acc_w = cand_visible_w;
                                trailing_sp_w = 0.0;
                                line_tokens.push(tok);
                                cursor += 1;
                                continue;
                            }
                        }

                        // ECMA-376 §17.3.1.21 (`<w:overflowPunct>`): outside table cells, allow a
                        // trailing CJK punctuation mark (or a compressed adjacent closing pair
                        // such as `）】` under JIS X 4051) to hang past the right margin instead of
                        // pulling the preceding character onto the next line via kinsoku.
                        if para.overflow_punct
                            && !para.in_table
                            && !para.bidi
                            && active_non_left_tab.is_none()
                            && !line_tokens.is_empty()
                        {
                            if let Some(punct_w) = cjk_overflow_punct_tail_width(&tok)
                                && !tokens
                                    .get(cursor + 1)
                                    .is_some_and(starts_with_cjk_no_start_punct_token)
                            {
                                let is_para_end = cursor + 1 == tokens.len();
                                let max_hang = if is_para_end { punct_w } else { punct_w * 0.55 };
                                let eff_avail_w = line_avail_w
                                    + if compress_cjk {
                                        punct_shrink_total_pt
                                    } else {
                                        0.0
                                    };
                                if (cand_visible_w - eff_avail_w) <= max_hang + 0.1
                                    && (acc_w + (width_pt - punct_w).max(0.0)) <= eff_avail_w + 0.25
                                {
                                    cjk_overflow_hang_pt = punct_w;
                                    line_tokens.push(tok);
                                    cursor += 1;
                                    break;
                                } else if let Some(shrunk_tok) =
                                    try_cjk_intra_token_closing_pair_overflow(
                                        &tok,
                                        acc_w,
                                        line_avail_w,
                                        is_para_end,
                                    )
                                {
                                    line_tokens.push(shrunk_tok);
                                    cursor += 1;
                                    break;
                                }
                            } else if let Some(next_tok) = tokens.get(cursor + 1)
                                && !tokens
                                    .get(cursor + 2)
                                    .is_some_and(starts_with_cjk_no_start_punct_token)
                                && let Some((shrunk_first, second_tok)) =
                                    try_cjk_closing_pair_overflow(
                                        &tok,
                                        next_tok,
                                        acc_w,
                                        line_avail_w,
                                        cursor + 2 == tokens.len(),
                                    )
                            {
                                line_tokens.push(shrunk_first);
                                line_tokens.push(second_tok);
                                cursor += 2;
                                break;
                            }
                        }

                        if allows_legacy_ascii_overhang(para, settings)
                            && active_non_left_tab.is_none()
                            && (!line_tokens.is_empty() || raw_text.chars().count() > 1)
                            && tokens
                                .get(cursor + 1)
                                .is_none_or(|next| can_break_between(&tok, next))
                        {
                            if let Some(punct_w) = ascii_overflow_punct_tail_width(&tok)
                                && (cand_visible_w - punct_w) <= line_avail_w + 1e-3
                            {
                                line_tokens.push(tok);
                                cursor += 1;
                                break;
                            }
                        }

                        if para.align == ParaAlign::Justify
                            && para.kashida_level == 0
                            && active_non_left_tab.is_none()
                            && settings.compatibility_mode >= 15
                            && space_count > 0
                        {
                            let (rb_w, rb_sp) =
                                non_breaking_rollback_extent(&line_tokens, &tok);
                            let eff_prev_w = (prev_visible_w - rb_w).max(0.0);
                            let eff_prev_spaces = prev_spaces.saturating_sub(rb_sp);
                            let max_shrink = space_total_w * 0.25;
                            let overflow = cand_visible_w - line_avail_w;
                            if eff_prev_w <= line_avail_w && overflow <= max_shrink {
                                let stretch_prev = (line_avail_w - eff_prev_w).max(0.0)
                                    / (eff_prev_spaces.max(1) as f64);
                                let shrink_cand = overflow / (space_count.max(1) as f64);
                                if stretch_prev > shrink_k * shrink_cand {
                                    acc_w = cand_visible_w;
                                    trailing_sp_w = 0.0;
                                    line_tokens.push(tok);
                                    cursor += 1;
                                    continue;
                                }
                            }
                        }
                        let rem_before_word = line_avail_w - prev_visible_w;
                        let eff_hyph_zone = if para.align == ParaAlign::Justify {
                            0.0
                        } else {
                            hyph_zone_pt
                        };
                        let allow_hyph = hyph_enabled
                            && (line_tokens.is_empty() || rem_before_word > eff_hyph_zone);
                        let budget_for_prefix = line_avail_w - acc_w;
                        if allow_hyph && budget_for_prefix > style.size_pt * 1.2 {
                            if let Some((pref_tok, rem_tok)) =
                                try_hyphenate_word(raw_text, style, rtl, budget_for_prefix, pool)
                            {
                                if line_mutated_token.is_none() {
                                    line_mutated_token = Some((cursor, tokens[cursor].clone()));
                                }
                                line_tokens.push(pref_tok);
                                tokens[cursor] = rem_tok;
                                break;
                            }
                        }
                        let has_visible_content = line_tokens.iter().any(|t| !t.is_non_visual());
                        let has_leading_spaces_only = !has_visible_content
                            && lines.is_empty()
                            && combined_items.is_empty()
                            && marker_on_this_slot.is_none()
                            && acc_w > 1e-3
                            && width_pt <= line_avail_w + 1e-3
                            && line_tokens
                                .iter()
                                .any(|t| matches!(t, AtomicToken::Spaces { .. }));
                        if !has_visible_content
                            && !line_tokens.is_empty()
                            && (acc_w > line_avail_w + 1e-3 || has_leading_spaces_only)
                        {
                            break;
                        }
                        if !has_visible_content && has_later_slot {
                            // Try placing the oversized word into the next slot on the same line.
                            break;
                        }
                        let is_stuck_oversized_cluster = has_visible_content
                            && acc_w + width_pt > line_avail_w + 1e-3
                            && is_entire_line_non_breaking_with(&line_tokens, &tok)
                            && (line_avail_w - acc_w) >= style.size_pt * 1.5;
                        let allow_char_wrap_here = !para.word_wrap
                            && has_visible_content
                            && (line_avail_w - acc_w) > 1e-3;
                        let keep_short_narrow_cell_label = para.in_table
                            && is_first_line
                            && eff_first_line == 0.0
                            && para.ind_first_line_pt > 0.0
                            && tokens.len() == 1
                            && raw_text.chars().count() <= 2;
                        if (!has_visible_content || is_stuck_oversized_cluster || allow_char_wrap_here)
                            && raw_text.chars().count() > 1
                            && !keep_short_narrow_cell_label
                        {
                            let lvl = tok.bidi_level(u8::from(para.bidi));
                            let split_budget = if !has_visible_content {
                                if raw_line_avail_w <= 0.0 {
                                    0.0
                                } else {
                                    line_avail_w
                                }
                            } else {
                                (line_avail_w - acc_w).max(0.0)
                            };
                            if let Some((pref_tok, rem_tok)) = emergency_split_word(
                                raw_text,
                                style,
                                rtl,
                                lvl,
                                split_budget,
                                allow_char_wrap_here && has_visible_content && !is_stuck_oversized_cluster,
                                pool,
                            ) {
                                line_tokens.push(pref_tok);
                                tokens[cursor] = rem_tok;
                                break;
                            }
                        }
                        let is_unbreakable_closing_punct = has_visible_content
                            && is_entire_line_non_breaking_with(&line_tokens, &tok)
                            && (matches!(
                                raw_text.as_str(),
                                ")" | "]" | "}" | "," | "." | ";" | ":" | "!" | "?"
                            ) || (para.in_table
                                && is_first_line
                                && eff_first_line == 0.0
                                && para.ind_first_line_pt > 0.0
                                && tokens.len() == 2
                                && cursor == 1
                                && raw_text.chars().count() == 1));
                        if (!has_visible_content && combined_items.is_empty())
                            || is_unbreakable_closing_punct
                        {
                            acc_w += width_pt;
                            trailing_sp_w = 0.0;
                            line_tokens.push(tok);
                            cursor += 1;
                            let next_is_attached_punct = matches!(
                                tokens.get(cursor),
                                Some(next_tok @ AtomicToken::Word { raw_text: nt, .. })
                                    if (matches!(
                                        nt.as_str(),
                                        ")" | "]" | "}" | "," | "." | ";" | ":" | "!" | "?"
                                    ) || (para.in_table
                                        && is_first_line
                                        && eff_first_line == 0.0
                                        && para.ind_first_line_pt > 0.0
                                        && tokens.len() == 2
                                        && cursor == 1
                                        && nt.chars().count() == 1))
                                        && line_tokens
                                            .last()
                                            .is_some_and(|prev| !can_break_between(prev, next_tok))
                            );
                            if next_is_attached_punct {
                                continue;
                            }
                        } else if has_visible_content
                            && (para.bidi
                                || !rollback_trailing_non_left_tab(
                                    &mut line_tokens,
                                    active_non_left_tab,
                                    acc_w,
                                    &mut cursor,
                                ))
                        {
                            rollback_non_breaking_suffix(&mut line_tokens, &tok, &mut cursor);
                        }
                        break;
                    }
                    AtomicToken::ReviewAnchor(_) => {
                        line_tokens.push(tok);
                        cursor += 1;
                    }
                    AtomicToken::Image(_)
                | AtomicToken::Composite(_)
                | AtomicToken::Ruby(_)
                | AtomicToken::CombinedText(_)
                | AtomicToken::Math(_) => {
                        let w = tok.natural_width();
                        let cand_w = acc_w + w;
                        let has_visible_content = line_tokens.iter().any(|t| !t.is_non_visual());
                        let fits_active_non_left_tab = match active_non_left_tab {
                            Some((TabAlignKind::Right | TabAlignKind::Decimal, stop_x, acc_at_tab)) => {
                                let seg_w = (acc_w - acc_at_tab) + w;
                                if !para.bidi {
                                    let eff_stop_x = stop_x.min(avail_width_pt.max(slot_max_x));
                                    let avail_to_stop =
                                        (eff_stop_x - (text_start_x + acc_at_tab)).max(0.0);
                                    seg_w <= avail_to_stop + 1e-3
                                        || (acc_at_tab <= 1e-3
                                            && acc_w - acc_at_tab <= 1e-3
                                            && w <= line_avail_w)
                                } else {
                                    let avail_to_stop =
                                        (stop_x - (text_start_x + acc_at_tab)).max(0.0);
                                    seg_w <= avail_to_stop + 1.0
                                        || (acc_w - acc_at_tab <= 1e-3 && w <= line_avail_w)
                                }
                            }
                            Some((TabAlignKind::Center, stop_x, acc_at_tab)) => {
                                let seg_w = (acc_w - acc_at_tab) + w;
                                stop_x + seg_w * 0.5 <= slot_max_x + 1.0
                            }
                            _ => false,
                        };
                        if cand_w <= line_avail_w + 1e-3
                            || fits_active_non_left_tab
                            || (!has_visible_content
                                && acc_w <= 1e-3
                                && !has_later_slot
                                && combined_items.is_empty())
                        {
                            let is_disp = matches!(&tok, AtomicToken::Math(m) if m.display);
                            acc_w = cand_w;
                            trailing_sp_w = 0.0;
                            line_tokens.push(tok);
                            cursor += 1;
                            let followed_by_tab_or_br = matches!(
                                tokens.get(cursor),
                                Some(
                                    AtomicToken::PositionalTab { .. }
                                        | AtomicToken::Tab { .. }
                                        | AtomicToken::ForcedLineBreak
                                        | AtomicToken::ForcedStyledLineBreak(_)
                                        | AtomicToken::ForcedClearBreak(_)
                                )
                            );
                            if is_disp && !followed_by_tab_or_br {
                                ended_mandatory = true;
                                break;
                            }
                        } else {
                            if has_visible_content
                                && (para.bidi
                                    || !rollback_trailing_non_left_tab(
                                        &mut line_tokens,
                                        active_non_left_tab,
                                        acc_w,
                                        &mut cursor,
                                    ))
                            {
                                rollback_non_breaking_suffix(&mut line_tokens, &tok, &mut cursor);
                            }
                            break;
                        }
                    }
                }
            }

            let is_last_line = (cursor >= tokens.len() || ended_mandatory) && !has_later_slot;
            trim_trailing_line_spaces(
                &mut line_tokens,
                line_avail_w,
                acc_w,
                para.align,
                is_last_line,
                None,
            );

            if compress_cjk && !line_tokens.is_empty() {
                let has_tabs = line_tokens
                    .iter()
                    .any(|t| matches!(t, AtomicToken::Tab { .. } | AtomicToken::PositionalTab { .. }));
                if !has_tabs {
                    let raw_w: f64 = line_tokens.iter().map(AtomicToken::natural_width).sum();
                    if cjk_overflow_hang_pt > 0.0 && line_tokens.len() > 1 {
                        let body_over = (raw_w - cjk_overflow_hang_pt) - line_avail_w;
                        if body_over > 1e-3 {
                            let last_idx = line_tokens.len() - 1;
                            compress_cjk_punct_on_line(
                                &mut line_tokens[..last_idx],
                                body_over,
                                settings.theme_east_asia_is_ja,
                                settings.compress_cjk_kana,
                            );
                        }
                    } else if raw_w > line_avail_w + 1e-3 {
                        compress_cjk_punct_on_line(
                            &mut line_tokens,
                            raw_w - line_avail_w,
                            settings.theme_east_asia_is_ja,
                            settings.compress_cjk_kana,
                        );
                    }
                }
            }

            if line_tokens.is_empty() && marker_on_this_slot.is_none() && !ended_mandatory {
                continue;
            }

            let justify_this_line = (para.align == ParaAlign::Justify && !is_last_line)
                || (para.align == ParaAlign::Distribute && (!para.thai_distribute || !is_last_line));

            let slot_line = position_line_items(
                para,
                avail_width_pt,
                settings,
                pool,
                marker_on_this_slot,
                text_start_x,
                slot_max_x,
                &line_tokens,
                &[],
                justify_this_line,
                ended_page_break,
                ended_column_break,
                slot_br_style.as_ref(),
            );
            combined_items.extend(slot_line.items);
            combined_fns.extend(slot_line.referenced_footnotes);
            max_h = max_h.max(slot_line.height_pt);
            max_vis_h = max_vis_h.max(slot_line.visual_height_pt);
            max_base = max_base.max(slot_line.baseline_offset_pt);
            max_desc = max_desc.max(slot_line.max_descent_pt);
            max_top_lead = max_top_lead.max(slot_line.top_extra_lead_pt);
            max_bot_lead = max_bot_lead.max(slot_line.bot_extra_lead_pt);
            any_page_break |= slot_line.ends_with_page_break;
            any_column_break |= slot_line.ends_with_column_break;

            if ended_mandatory {
                break;
            }
        }

        if max_h <= 0.0 {
            max_h = est_h;
            max_vis_h = est_vis_h;
            max_base = est_base;
            max_desc = est_desc;
            max_top_lead = est_top_lead;
            max_bot_lead = est_bot_lead;
        }

        // If a tall inline element (inline picture, composite, or equation) expanded this line's
        // actual vertical band `[sim_y, sim_y + tall_probe_h]` into a float exclusion that did not
        // intersect the initial `est_h` probe, re-break this line against the narrowed slots
        // (or push below a `TopAndBottom` obstacle), matching MS Word's tall-line float wrap.
        let tall_probe_h = match para.line_spacing {
            LineSpacingRule::Auto(mult) if mult > 1.2 => max_vis_h,
            _ => max_h,
        };
        if !tall_line_retried && tall_probe_h > est_h + 1.0 && sim_y < col_bottom_y - 0.5 {
            match compute_line_horizontal_slots(
                col_x,
                base_left_rel,
                base_right_rel,
                sim_y,
                tall_probe_h,
                tall_probe_h,
                exclusions,
            ) {
                LineSlotResult::Slots(new_slots) if new_slots != active_slots => {
                    if let Some((m_idx, orig_tok)) = line_mutated_token {
                        tokens[m_idx] = orig_tok;
                    }
                    cursor = line_start_cursor;
                    marker_pending = line_start_marker_pending;
                    trailing_blank_after_br = line_start_trailing_br;
                    trailing_blank_after_col_br = line_start_trailing_col_br;
                    pending_clear_y = line_start_pending_clear;
                    pending_y_skip_pt = line_start_pending_y_skip;
                    pending_skip_from_clear = line_start_pending_skip_clear;
                    sim_y = orig_sim_y;
                    retry_slots_override = Some(new_slots);
                    tall_line_retried = true;
                    continue;
                }
                LineSlotResult::PushDown(ny) if ny > sim_y + 0.1 && ny < col_bottom_y - 0.5 => {
                    if let Some((m_idx, orig_tok)) = line_mutated_token {
                        tokens[m_idx] = orig_tok;
                    }
                    cursor = line_start_cursor;
                    marker_pending = line_start_marker_pending;
                    trailing_blank_after_br = line_start_trailing_br;
                    trailing_blank_after_col_br = line_start_trailing_col_br;
                    pending_clear_y = line_start_pending_clear;
                    pending_y_skip_pt = line_start_pending_y_skip + (ny - orig_sim_y).max(0.0);
                    pending_skip_from_clear = line_start_pending_skip_clear;
                    sim_y = ny;
                    tall_line_retried = true;
                    continue;
                }
                _ => {}
            }
        }
        tall_line_retried = false;

        let has_revision = placed_items_have_revision(&combined_items);
        lines.push(LaidOutLine {
            items: combined_items,
            y_skip_before_pt,
            y_skip_from_clear_break: line_skip_from_clear,
            height_pt: max_h,
            visual_height_pt: max_vis_h,
            baseline_offset_pt: max_base,
            max_descent_pt: max_desc,
            top_extra_lead_pt: max_top_lead,
            bot_extra_lead_pt: max_bot_lead,
            ends_with_page_break: any_page_break,
            ends_with_column_break: any_column_break,
            token_end: cursor,
            referenced_footnotes: combined_fns,
            has_revision,
        });
        sim_y += max_h;

        if cursor >= tokens.len() && !trailing_blank_after_br && !trailing_blank_after_col_br {
            break;
        }
    }

    lines
}

fn emit_token_items(
    tok: &AtomicToken,
    cur_x: &mut f64,
    delta_per_space: f64,
    items: &mut Vec<(f64, PlacedInline)>,
    metric_probe_items: &mut Vec<PlacedInline>,
) {
    match tok {
        AtomicToken::Word { segments, .. } => {
            for seg in segments {
                let w = seg.width_pt;
                metric_probe_items.push(PlacedInline::Text(seg.clone()));
                items.push((*cur_x, PlacedInline::Text(seg.clone())));
                *cur_x += w;
            }
        }
        AtomicToken::Spaces {
            segments,
            width_pt,
            space_count,
            ..
        } => {
            if segments.is_empty() {
                let adj_w =
                    (*width_pt + delta_per_space * (*space_count as f64)).max(*width_pt * 0.25);
                *cur_x += adj_w;
            } else {
                for seg in segments {
                    let mut adj_seg = seg.clone();
                    if delta_per_space.abs() > 1e-5 && adj_seg.render_size_pt > 0.0 {
                        let delta_em = delta_per_space / adj_seg.render_size_pt;
                        for g in &mut adj_seg.glyphs {
                            if g.is_space {
                                g.x_advance_em =
                                    (g.x_advance_em + delta_em).max(g.x_advance_em * 0.25);
                            }
                        }
                        adj_seg.width_pt = adj_seg
                            .glyphs
                            .iter()
                            .map(|g| g.x_advance_em * adj_seg.render_size_pt)
                            .sum();
                    }
                    let w = adj_seg.width_pt;
                    metric_probe_items.push(PlacedInline::Text(adj_seg.clone()));
                    items.push((*cur_x, PlacedInline::Text(adj_seg)));
                    *cur_x += w;
                }
            }
        }
        AtomicToken::Image(img) => {
            let w = img.width_pt;
            metric_probe_items.push(PlacedInline::Image(img.clone()));
            items.push((*cur_x, PlacedInline::Image(img.clone())));
            *cur_x += w;
        }
        AtomicToken::Composite(comp) => {
            let w = comp.width_pt;
            metric_probe_items.push(PlacedInline::Composite(comp.clone()));
            items.push((*cur_x, PlacedInline::Composite(comp.clone())));
            *cur_x += w;
        }
        AtomicToken::Ruby(rb) => {
            let w = rb.width_pt;
            metric_probe_items.push(PlacedInline::Ruby(rb.clone()));
            items.push((*cur_x, PlacedInline::Ruby(rb.clone())));
            *cur_x += w;
        }
        AtomicToken::CombinedText(cb) => {
            let w = cb.width_pt;
            metric_probe_items.push(PlacedInline::CombinedText(cb.clone()));
            items.push((*cur_x, PlacedInline::CombinedText(cb.clone())));
            *cur_x += w;
        }
        AtomicToken::Math(m) => {
            let w = m.width_pt;
            metric_probe_items.push(PlacedInline::Math(m.clone()));
            items.push((*cur_x, PlacedInline::Math(m.clone())));
            *cur_x += w;
        }
        AtomicToken::ReviewAnchor(card_id) => {
            items.push((*cur_x, PlacedInline::ReviewAnchor(*card_id)));
        }
        AtomicToken::Tab { .. }
        | AtomicToken::PositionalTab { .. }
        | AtomicToken::ForcedLineBreak
        | AtomicToken::ForcedStyledLineBreak(_)
        | AtomicToken::ForcedClearBreak(_)
        | AtomicToken::ForcedColumnBreak
        | AtomicToken::ForcedPageBreak => {}
    }
}

/// Canonicalizes East Asian font family names recognized by Word Far East Line Services.
pub(crate) fn canonical_east_asian_declared_font(family: &str) -> Option<&'static str> {
    match family.trim().to_ascii_lowercase().as_str() {
        "ms gothic" | "ｍｓ ゴシック" | "ms-gothic" => Some("MS Gothic"),
        "ms pgothic" | "ｍｓ ｐゴシック" => Some("MS PGothic"),
        "ms ui gothic" => Some("MS UI Gothic"),
        "ms mincho" | "ｍｓ 明朝" | "ms-mincho" => Some("MS Mincho"),
        "ms pmincho" | "ｍｓ ｐ明朝" | "ms-pmincho" => Some("MS PMincho"),
        "yu mincho" | "yumincho" | "yu mincho light" | "yu mincho demibold" | "游明朝"
        | "游明朝 light" | "游明朝 demibold" => {
            Some("Yu Mincho")
        }
        "yu gothic" | "yugothic" | "yu gothic light" | "yu gothic medium" | "yu gothic ui"
        | "游ゴシック" | "游ゴシック light" | "游ゴシック medium" | "游ゴシック ui" => {
            Some("Yu Gothic")
        }
        "biz udpgothic" | "biz-udpgothic" | "biz udpゴシック" => Some("BIZ UDPGothic"),
        "simsun" | "宋体" | "宋體" => Some("SimSun"),
        "nsimsun" | "新宋体" | "新宋體" => Some("NSimSun"),
        "simhei" | "黑体" | "黑體" => Some("SimHei"),
        "pmingliu" | "新細明體" | "新细明体" | "mingliu" | "細明體" | "细明体" => {
            Some("PMingLiU")
        }
        "malgun gothic" | "맑은 고딕" => Some("Malgun Gothic"),
        "meiryo" | "メイリオ" => Some("Meiryo"),
        "meiryo ui" | "メイリオ ui" => Some("Meiryo UI"),
        "dengxian" | "等线" | "等線" => Some("DengXian"),
        "dengxian light" | "等线 light" | "等線 light" => Some("DengXian Light"),
        "dfkai-sb" | "標楷體" | "标楷体" => Some("DFKai-SB"),
        "microsoft yahei" | "microsoft yahei ui" | "微软雅黑" | "微軟雅黑" => {
            Some("Microsoft YaHei")
        }
        "microsoft jhenghei" | "microsoft jhenghei ui" | "微軟正黑體" | "微软正黑体" => {
            Some("Microsoft JhengHei")
        }
        "stzhongsong" | "华文中宋" | "華文中宋" => Some("STZhongsong"),
        "batang" | "batangche" | "바탕" | "바탕체" => Some("Batang"),
        "gungsuh" | "gungsuhche" | "궁서" | "궁서체" => Some("Gungsuh"),
        "gulim" | "gulimche" | "굴림" | "굴림체" => Some("Gulim"),
        "dotum" | "dotumche" | "돋움" | "돋움체" => Some("Dotum"),
        "fangsong" | "仿宋" => Some("FangSong"),
        "fangsong_gb2312" | "仿宋_gb2312" => Some("FangSong_GB2312"),
        "kaiti" | "stkaiti" | "楷体" | "楷體" | "华文楷体" | "華文楷體" => Some("KaiTi"),
        "kaiti_gb2312" | "楷体_gb2312" | "楷體_gb2312" => Some("KaiTi_GB2312"),
        other => {
            if other
                .chars()
                .any(|c| matches!(c as u32, 0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF))
            {
                Some("Batang")
            } else if other.starts_with("方正") {
                Some("FangSong_GB2312")
            } else if other.contains("ゴシック")
                && !other.contains("ｍｓ")
                && !other.contains("ＭＳ")
            {
                Some("MS Gothic")
            } else {
                None
            }
        }
    }
}

/// Returns `(ascent_ratio, descent_ratio, natural_ratio)` used by Word's Far East Line Services
/// (where single-line advance is `1.3 * natural_ratio * size_pt` and glyphs center inside the slot).
pub(crate) fn east_asian_line_metrics(
    family: &str,
    minimum_on_grid: bool,
) -> Option<(f64, f64, f64)> {
    let canon = canonical_east_asian_declared_font(family)?;
    let metrics = match canon {
        "Malgun Gothic" => (2229.0 / 2048.0, 495.0 / 2048.0, 2724.0 / 2048.0),
        "Microsoft YaHei" | "DFKai-SB" | "FangSong_GB2312" | "KaiTi_GB2312" if minimum_on_grid => {
            (2167.0 / 2048.0, 536.0 / 2048.0, 2703.0 / 2048.0)
        }
        "Microsoft YaHei" | "DFKai-SB" | "FangSong_GB2312" | "KaiTi_GB2312" => {
            (1663.0 / 2048.0, 519.0 / 2048.0, 2703.0 / 2048.0)
        }
        "Meiryo UI" => (1798.0 / 2048.0, 250.0 / 2048.0, 2601.0 / 2048.0),
        "Meiryo" => (1798.0 / 2048.0, 250.0 / 2048.0, 3072.0 / 2048.0),
        "Yu Gothic" => (1802.0 / 2048.0, 246.0 / 2048.0, 2636.0 / 2048.0),
        "BIZ UDPGothic" => (1802.0 / 2048.0, 246.0 / 2048.0, 1.0),
        "MS Gothic" | "MS PGothic" | "MS UI Gothic" | "MS Mincho" | "MS PMincho" | "SimSun"
        | "NSimSun" | "SimHei" | "PMingLiU" | "FangSong" | "KaiTi" => (220.0 / 256.0, 36.0 / 256.0, 1.0),
        "DengXian" | "DengXian Light" => (1839.0 / 2048.0, 316.0 / 2048.0, 2155.0 / 2048.0),
        "STZhongsong" => (0.8, 0.2, 1.0),
        "Yu Mincho" => (2038.0 / 2048.0, 598.0 / 2048.0, 2636.0 / 2048.0),
        "Microsoft JhengHei" => (2194.0 / 2048.0, 536.0 / 2048.0, 2730.0 / 2048.0),
        "Batang" | "Gungsuh" | "Gulim" | "Dotum" => (878.0 / 1024.0, 146.0 / 1024.0, 1.0),
        _ => return None,
    };
    Some(metrics)
}

/// Computes exact Microsoft Word line height, visual ink height, and baseline offset
/// from `OS/2` + `hhea` metrics, including real fallback-face metrics, Far East `1.3x`
/// line services, and `<w:docGrid>` snapping.
fn compute_word_line_vertical(
    items: &[PlacedInline],
    marker_item_count: usize,
    para: &ParagraphIR,
    settings: &WordLayoutSettings,
    br_run_style: Option<&ResolvedRunStyle>,
) -> (f64, f64, f64, f64, f64, f64) {
    let p_mark = &para.p_mark_style;
    let rule = para.line_spacing;
    let minimum_on_grid = !para.in_table
        && para.snap_to_grid
        && para.doc_grid_line_pitch_pt.is_some()
        && matches!(rule, LineSpacingRule::AtLeast(_));

    let resolve_effective_fe_face =
        |declared: &'static str, actual: Option<&'static str>, is_explicit: bool| -> &'static str {
            if settings.use_fe_layout
                && is_explicit
                && matches!(declared, "Batang" | "Gungsuh" | "Gulim" | "Dotum")
                && actual != Some(declared)
                && (crate::metrics::is_pure_rust() || !crate::metrics::has_exact_font(declared))
            {
                actual
                    .filter(|a| !matches!(*a, "Batang" | "Gungsuh" | "Gulim" | "Dotum"))
                    .unwrap_or("Malgun Gothic")
            } else if matches!(
                declared,
                "FangSong" | "KaiTi" | "SimHei" | "DFKai-SB" | "FangSong_GB2312" | "KaiTi_GB2312"
            )
                && actual != Some(declared)
                && (crate::metrics::is_pure_rust() || !crate::metrics::has_exact_font(declared))
            {
                actual
                    .filter(|a| {
                        !matches!(
                            *a,
                            "FangSong"
                                | "KaiTi"
                                | "SimHei"
                                | "DFKai-SB"
                                | "FangSong_GB2312"
                                | "KaiTi_GB2312"
                        )
                    })
                    .unwrap_or("Microsoft YaHei")
            } else if matches!(declared, "Meiryo UI" | "Meiryo")
                && actual != Some(declared)
                && (crate::metrics::is_pure_rust() || !crate::metrics::has_exact_font(declared))
            {
                actual.unwrap_or(declared)
            } else {
                declared
            }
        };

    let p_mark_hyphen_pgothic = p_mark.requested_family.trim().eq_ignore_ascii_case("ms-pgothic");
    let p_mark_fe_face = if p_mark_hyphen_pgothic {
        Some("Yu Gothic")
    } else {
        if let Some(f) = canonical_east_asian_declared_font(&p_mark.requested_family) {
            Some(resolve_effective_fe_face(f, None, true))
        } else if para.p_mark_hint_east_asia
            && settings.use_fe_layout
            && para.doc_grid_line_pitch_pt.is_some()
        {
            p_mark
                .east_asia_family
                .as_deref()
                .and_then(canonical_east_asian_declared_font)
                .map(|f| resolve_effective_fe_face(f, None, false))
        } else {
            None
        }
    };
    let mut p_mark_fe_grid_test = 0.0f64;
    let (p_mark_asc, p_mark_desc, p_mark_single, p_mark_glyph_asc, p_mark_glyph_desc) =
        if let Some((fe_asc, fe_desc, fe_nat)) =
            p_mark_fe_face.and_then(|f| east_asian_line_metrics(f, minimum_on_grid))
        {
            let sz = p_mark.size_pt;
            let nat_box = (fe_asc + fe_desc) * sz;
            let mark_on_grid = !para.in_table
                && items.is_empty()
                && !p_mark_hyphen_pgothic
                && para.snap_to_grid
                && matches!(rule, LineSpacingRule::Auto(_))
                && para.p_mark_hint_east_asia
                && para
                    .doc_grid_line_pitch_pt
                    .is_some_and(|pitch| nat_box <= pitch + 1e-5);
            let single = if mark_on_grid {
                nat_box
            } else if !para.snap_to_grid
                && matches!(p_mark_fe_face, Some("DengXian" | "DengXian Light"))
            {
                // Off-grid (`<w:snapToGrid w:val="0"/>`, e.g. footers), DengXian uses its full
                // OS/2 winAscent + winDescent natural box (`2155 / 2048`) under 1.3x FE spacing.
                nat_box * 1.3
            } else {
                fe_nat * 1.3 * sz
            };
            // Legacy fixed-grid CJK faces (`natural <= 1.01`: MS Mincho/MS Gothic/SimSun/DengXian)
            // and `Microsoft YaHei`/`DFKai-SB` (`USE_TYPO_METRICS = 0`) test `1.3 * natural * sz`
            // against `linePitch`, whereas modern Win10 `USE_TYPO_METRICS = 1` faces (`Yu Mincho`,
            // `Yu Gothic`) test their natural hhea box.
            p_mark_fe_grid_test = if (mark_on_grid
                || (fe_nat > 1.2
                    && !matches!(
                        p_mark_fe_face,
                        Some("Microsoft YaHei" | "DFKai-SB" | "Meiryo" | "Meiryo UI")
                    )))
                && !p_mark_hyphen_pgothic
            {
                nat_box
            } else {
                single
            };
            let extra = (single - nat_box).max(0.0);
            (
                fe_asc * sz + extra * 0.5,
                fe_desc * sz + extra * 0.5,
                single,
                fe_asc * sz,
                fe_desc * sz,
            )
        } else {
            let asc = p_mark.win_ascent_ratio * p_mark.size_pt;
            let desc = p_mark.win_descent_ratio * p_mark.size_pt;
            let single = (p_mark.word_single_ratio * p_mark.size_pt).max(asc + desc);
            (asc, desc, single, asc, desc)
        };

    // In modern Western-dominant paragraphs (`compat >= 14`, non-CJK base face, no FE layout),
    // an isolated inline CJK quotation does not promote the whole line to Far East 1.3x spacing,
    // though an explicitly authored East Asian face on a run (e.g. MS Gothic checkbox) still does.
    let mut line_latin_chars = 0usize;
    let mut line_cjk_chars = 0usize;
    for item in items {
        if let PlacedInline::Text(seg) = item {
            for ch in seg.text.chars() {
                if is_east_asian_scalar(ch) {
                    line_cjk_chars += 1;
                } else if ch.is_alphabetic()
                    && matches!(ch, 'A'..='Z' | 'a'..='z' | '\u{00C0}'..='\u{024F}' | '\u{1E00}'..='\u{1EFF}')
                {
                    line_latin_chars += 1;
                }
            }
        }
    }
    let western_dominant_modern = settings.compatibility_mode >= 14
        && !settings.use_fe_layout
        && canonical_east_asian_declared_font(&p_mark.requested_family).is_none()
        && line_latin_chars > line_cjk_chars;

    let mut has_visible_text = false;
    let mut has_non_ws_text = false;
    let mut max_non_ws_size_pt = 0.0f64;
    for item in items {
        if let PlacedInline::Text(seg) = item {
            if seg.text.chars().any(|c| !c.is_whitespace()) {
                has_non_ws_text = true;
                max_non_ws_size_pt = max_non_ws_size_pt.max(seg.style.size_pt);
            }
        }
    }
    let mut has_inline_image = false;
    let mut has_inline_composite = false;
    let mut has_inline_math = false;
    let mut max_img_run_metrics: Option<(f64, f64, f64)> = None;
    let mut has_cjk_text = false;
    let mut has_fe_segment = false;
    let mut max_fe_natural_box = 0.0f64;
    let mut max_non_fe_natural = 0.0f64;
    let mut max_text_descent = 0.0f64;
    let mut max_text_single = 0.0f64;
    let mut max_text_size_pt = 0.0f64;

    let mut max_win_ascent = 0.0f64;
    let mut max_top_with_ext = 0.0f64;
    let mut max_ext_base_top = 0.0f64;
    let mut max_win_descent = 0.0f64;
    let mut max_glyph_ascent = 0.0f64;
    let mut max_glyph_descent = 0.0f64;
    let mut max_typo_descent = 0.0f64;
    let mut max_single = 0.0f64;
    let mut has_body_text = false;
    let mut body_win_ascent = 0.0f64;
    let mut body_top_with_ext = 0.0f64;
    let mut body_win_descent = 0.0f64;
    let mut body_single = 0.0f64;
    let mut marker_win_ascent = 0.0f64;
    let mut marker_top_with_ext = 0.0f64;
    let mut marker_ext_base_top = 0.0f64;
    let mut marker_win_descent = 0.0f64;
    let mut marker_single = 0.0f64;

    for (item_idx, item) in items.iter().enumerate() {
        let is_marker_item = item_idx < marker_item_count;
        match item {
            PlacedInline::Text(seg) => {
                if seg.glyphs.is_empty() && seg.text.is_empty() {
                    continue;
                }
                has_visible_text = true;
                let seg_is_ws_only = !seg.text.chars().any(|c| !c.is_whitespace());
                if !seg_is_ws_only {
                    has_non_ws_text = true;
                }
                let st = &seg.style;
                // In MS Word, an unstyled oversized whitespace run does not inflate the
                // line box above the visible glyphs on a line that already has visible text.
                if seg_is_ws_only
                    && has_non_ws_text
                    && st.size_pt > max_non_ws_size_pt + 0.5
                    && (!para.bidi
                        || seg.text.chars().count() >= 2
                        || (para.p_mark_style.size_pt > 0.5
                            && st.size_pt > para.p_mark_style.size_pt + 0.5))
                    && !st.underline
                    && !st.strike
                    && st.bg_color.is_none()
                    && st.highlight.is_none()
                {
                    continue;
                }
                let seg_is_cjk = seg.text.chars().any(is_east_asian_scalar);
                let seg_has_ballot = seg.text.chars().any(|c| matches!(c, '☐' | '☑' | '☒'));
                if seg_is_cjk {
                    has_cjk_text = true;
                }
                max_text_size_pt = max_text_size_pt.max(st.size_pt);
                let seg_hyphen_pgothic = st.requested_family.trim().eq_ignore_ascii_case("ms-pgothic");
                let explicit_run_fe = if seg_hyphen_pgothic {
                    Some("Yu Gothic")
                } else {
                    canonical_east_asian_declared_font(&st.requested_family)
                };
                let explicit_ws_only_fe = explicit_run_fe.is_some()
                    && !seg_is_cjk
                    && seg_is_ws_only
                    && has_non_ws_text;
                if explicit_ws_only_fe {
                    if let Some((fe_asc, fe_desc, _)) =
                        explicit_run_fe.and_then(|f| east_asian_line_metrics(f, minimum_on_grid))
                    {
                        let sz = st.size_pt;
                        let asc = fe_asc * sz;
                        let desc = fe_desc * sz;
                        let single = asc + desc;
                        max_non_fe_natural = max_non_fe_natural.max(single);
                        max_text_descent = max_text_descent.max(desc);
                        max_text_single = max_text_single.max(single);
                        max_win_ascent = max_win_ascent.max(asc);
                        max_win_descent = max_win_descent.max(desc);
                        max_typo_descent = max_typo_descent.max(desc);
                        max_single = max_single.max(single);
                        if !is_marker_item {
                            has_body_text = true;
                            body_win_ascent = body_win_ascent.max(asc);
                            body_win_descent = body_win_descent.max(desc);
                            body_single = body_single.max(single);
                        }
                        continue;
                    }
                }
                // For CJK segments, the `w:eastAsia` slot takes precedence over `w:ascii`/`w:hAnsi`
                // per ECMA-376 §17.3.2.26 (e.g. runs with `ascii="Meiryo UI"` and `eastAsia="MS Gothic"`
                // use MS Gothic's line height on pure-CJK lines and Meiryo UI only when visible ASCII runs appear).
                let seg_fe_face = if seg_is_cjk {
                    st.east_asia_family
                        .as_deref()
                        .and_then(canonical_east_asian_declared_font)
                        .map(|f| {
                            resolve_effective_fe_face(
                                f,
                                seg.face_east_asian_family,
                                explicit_run_fe == Some(f),
                            )
                        })
                        .or_else(|| {
                            explicit_run_fe
                                .map(|ef| resolve_effective_fe_face(ef, seg.face_east_asian_family, true))
                        })
                        .or_else(|| {
                            canonical_east_asian_declared_font(&st.resolved_family)
                                .map(|f| resolve_effective_fe_face(f, seg.face_east_asian_family, false))
                        })
                        .or(seg.face_east_asian_family)
                } else if let Some(ef) = explicit_run_fe {
                    Some(resolve_effective_fe_face(ef, seg.face_east_asian_family, true))
                } else if western_dominant_modern {
                    None
                } else if para.p_mark_hint_east_asia
                    && settings.use_fe_layout
                    && (line_latin_chars == 0 || line_cjk_chars > 0)
                    && !seg.text.chars().any(|c| c.is_alphabetic())
                {
                    st.east_asia_family
                        .as_deref()
                        .and_then(canonical_east_asian_declared_font)
                        .map(|f| resolve_effective_fe_face(f, seg.face_east_asian_family, false))
                        .or(p_mark_fe_face)
                } else {
                    None
                };
                if let Some((fe_asc, fe_desc, fe_nat)) =
                    seg_fe_face.and_then(|f| east_asian_line_metrics(f, minimum_on_grid))
                {
                    has_fe_segment = true;
                    let sz = if st.position_pt.abs() < 1e-3 {
                        st.size_pt
                    } else {
                        st.render_size_pt()
                    };
                    let nat_box = (fe_asc + fe_desc) * sz;
                    let single = if !para.snap_to_grid
                        && matches!(seg_fe_face, Some("DengXian" | "DengXian Light"))
                    {
                        (nat_box * 1.3).max(nat_box)
                    } else {
                        (fe_nat * 1.3 * sz).max(nat_box)
                    };
                    let extra = (single - nat_box).max(0.0);
                    let asc = fe_asc * sz + extra * 0.5 + st.position_pt.max(0.0);
                    let desc = fe_desc * sz + extra * 0.5 + (-st.position_pt).max(0.0);
                    let eff_single = single.max(asc + desc);
                    // `Microsoft YaHei` (`msyh.ttc`, `USE_TYPO_METRICS = 0`) is tested against its
                    // full line height on `docGrid` in MS Word, whereas modern Win10 CJK fonts
                    // (`Yu Mincho`/`Yu Gothic`, `USE_TYPO_METRICS = 1`) use their natural box.
                    let fe_grid_h = if fe_nat > 1.2
                        && !matches!(
                            seg_fe_face,
                            Some("Microsoft YaHei" | "DFKai-SB" | "Meiryo" | "Meiryo UI")
                        )
                        && !seg_hyphen_pgothic
                    {
                        nat_box
                    } else {
                        eff_single
                    };
                    max_fe_natural_box = max_fe_natural_box.max(fe_grid_h);
                    max_text_descent = max_text_descent.max(desc);
                    max_text_single = max_text_single.max(eff_single);
                    max_win_ascent = max_win_ascent.max(asc);
                    max_top_with_ext = max_top_with_ext.max((eff_single - desc).max(asc));
                    max_win_descent = max_win_descent.max(desc);
                    max_glyph_ascent =
                        max_glyph_ascent.max(fe_asc * sz + st.position_pt.max(0.0));
                    max_glyph_descent =
                        max_glyph_descent.max(fe_desc * sz + (-st.position_pt).max(0.0));
                    max_typo_descent = max_typo_descent.max(fe_desc * sz);
                    max_single = max_single.max(eff_single);
                    if !is_marker_item {
                        has_body_text = true;
                        body_win_ascent = body_win_ascent.max(asc);
                        body_top_with_ext = body_top_with_ext.max((eff_single - desc).max(asc));
                        body_win_descent = body_win_descent.max(desc);
                        body_single = body_single.max(eff_single);
                    }
                    continue;
                }
                let use_face_metrics = (seg_is_cjk
                    || (seg.rtl && !seg.is_fallback_face)
                    || seg_has_ballot)
                    && seg.face_word_single_ratio > 0.1;
                let seg_has_latin_ext = seg
                    .text
                    .chars()
                    .any(|c| matches!(c as u32, 0x0100..=0x024F | 0x1E00..=0x1EFF));
                let seg_has_emoji = !is_marker_item
                    && seg
                        .text
                        .chars()
                        .any(super::font_pool::is_emoji_char);
                let has_native_emoji = crate::metrics::has_exact_font("Segoe UI Emoji");
                let use_fallback_floor = !use_face_metrics
                    && seg.is_fallback_face
                    && !crate::metrics::is_pure_rust()
                    && ((crate::metrics::has_exact_font(&st.requested_family) && seg_has_latin_ext)
                        || (seg_has_emoji && has_native_emoji))
                    && seg.face_word_single_ratio > 0.1;
                // In Open-font mode, `Baskerville Old Face` substitutes to `Liberation Serif`
                // which natively covers Latin Extended-A/B diacritics that Windows `BASKVILL.TTF`
                // lacks and GDI-links to `Calibri` (`1950/550/2500` at 2048 upem).
                let use_open_bask_latin_ext_floor = !use_face_metrics
                    && !use_fallback_floor
                    && crate::metrics::is_pure_rust()
                    && seg_has_latin_ext
                    && st.requested_family.eq_ignore_ascii_case("Baskerville Old Face");
                // In Open-font mode (or on non-Windows hosts lacking `Segoe UI Emoji`),
                // emoji fallback uses `Segoe UI Emoji` vertical metrics (`2202/522/2724`
                // at 2048 upem) as MS Word does on Windows.
                let use_open_emoji_floor = !use_face_metrics
                    && !use_fallback_floor
                    && (crate::metrics::is_pure_rust() || !has_native_emoji)
                    && seg_has_emoji;
                let eff_asc_r = if use_face_metrics {
                    seg.face_win_ascent_ratio
                } else if use_fallback_floor {
                    st.win_ascent_ratio.max(seg.face_win_ascent_ratio)
                } else if use_open_bask_latin_ext_floor {
                    st.win_ascent_ratio.max(1950.0 / 2048.0)
                } else if use_open_emoji_floor {
                    st.win_ascent_ratio.max(2202.0 / 2048.0)
                } else {
                    st.win_ascent_ratio
                };
                let eff_desc_r = if use_face_metrics {
                    seg.face_win_descent_ratio
                } else if use_fallback_floor {
                    st.win_descent_ratio.max(seg.face_win_descent_ratio)
                } else if use_open_bask_latin_ext_floor {
                    st.win_descent_ratio.max(550.0 / 2048.0)
                } else if use_open_emoji_floor {
                    st.win_descent_ratio.max(522.0 / 2048.0)
                } else {
                    st.win_descent_ratio
                };
                let eff_single_r = if use_face_metrics {
                    seg.face_word_single_ratio
                } else if use_fallback_floor {
                    st.word_single_ratio.max(seg.face_word_single_ratio)
                } else if use_open_bask_latin_ext_floor {
                    st.word_single_ratio.max(2500.0 / 2048.0)
                } else if use_open_emoji_floor {
                    st.word_single_ratio.max(2724.0 / 2048.0)
                } else {
                    st.word_single_ratio
                };
                let eff_ext_r = if use_face_metrics {
                    seg.face_ext_leading_ratio
                } else {
                    st.ext_leading_ratio
                };
                if st.position_pt.abs() < 1e-3 {
                    // In MS Word, `w:vertAlign` (`superscript`/`subscript`) scales and shifts glyphs
                    // visually without inflating the paragraph line box beyond the base run's `size_pt`.
                    let sz = st.size_pt;
                    let asc = eff_asc_r * sz;
                    let desc = eff_desc_r * sz;
                    let single = (eff_single_r * sz).max(asc + desc);
                    let ext_base_top = asc + eff_ext_r * sz;
                    // A `Courier New` hollow-circle (`'o'`) list bullet has a deep monospace
                    // `winDescent` (`615/2048`) despite a smaller total box (`1.133em`) than body
                    // fonts like `Calibri` (`1.221em`); MS Word does not let it inflate line height.
                    let defer_compact_bullet = is_marker_item
                        && seg.text.trim() == "o"
                        && st.requested_family.eq_ignore_ascii_case("Courier New");
                    if defer_compact_bullet {
                        marker_win_ascent = marker_win_ascent.max(asc);
                        marker_top_with_ext = marker_top_with_ext.max((single - desc).max(asc));
                        marker_ext_base_top = marker_ext_base_top.max(ext_base_top);
                        marker_win_descent = marker_win_descent.max(desc);
                        marker_single = marker_single.max(single);
                    } else {
                        max_non_fe_natural = max_non_fe_natural.max(asc + desc);
                        max_text_descent = max_text_descent.max(desc);
                        max_text_single = max_text_single.max(single);
                        max_win_ascent = max_win_ascent.max(asc);
                        max_top_with_ext = max_top_with_ext.max((single - desc).max(asc));
                        max_ext_base_top = max_ext_base_top.max(ext_base_top);
                        max_win_descent = max_win_descent.max(desc);
                        max_glyph_ascent = max_glyph_ascent.max(asc);
                        max_glyph_descent = max_glyph_descent.max(desc);
                        max_typo_descent = max_typo_descent.max(st.typo_descent_ratio * sz);
                        max_single = max_single.max(single);
                        if !is_marker_item {
                            has_body_text = true;
                            body_win_ascent = body_win_ascent.max(asc);
                            body_top_with_ext = body_top_with_ext.max((single - desc).max(asc));
                            body_win_descent = body_win_descent.max(desc);
                            body_single = body_single.max(single);
                        }
                    }
                } else {
                    let rsz = st.render_size_pt().max(1.0);
                    let base_asc = eff_asc_r * rsz;
                    let base_desc = eff_desc_r * rsz;
                    let ext = (eff_single_r * rsz - (base_asc + base_desc)).max(0.0);
                    let (asc, desc, single) = if st.position_pt > 0.0 {
                        // ECMA-376 §17.3.2.24: raising a run shifts its bottom edge upward by
                        // `position_pt`, so the effective descent shrinks by `position_pt`
                        // while external leading is preserved.
                        let a = base_asc + st.position_pt;
                        let d = (base_desc - st.position_pt).max(0.0);
                        (a, d, a + d + ext)
                    } else {
                        let a = base_asc;
                        let d = base_desc + (-st.position_pt);
                        (a, d, a + d)
                    };
                    max_non_fe_natural = max_non_fe_natural.max(single);
                    max_text_descent = max_text_descent.max(desc);
                    max_text_single = max_text_single.max(single);
                    max_win_ascent = max_win_ascent.max(asc);
                    max_top_with_ext = max_top_with_ext.max((single - desc).max(asc));
                    max_ext_base_top = max_ext_base_top.max(asc + eff_ext_r * rsz);
                    max_win_descent = max_win_descent.max(desc);
                    max_glyph_ascent = max_glyph_ascent.max(asc);
                    max_glyph_descent = max_glyph_descent.max(desc);
                    max_single = max_single.max(single);
                    if !is_marker_item {
                        has_body_text = true;
                        body_win_ascent = body_win_ascent.max(asc);
                        body_top_with_ext = body_top_with_ext.max((single - desc).max(asc));
                        body_win_descent = body_win_descent.max(desc);
                        body_single = body_single.max(single);
                    }
                }
            }
            PlacedInline::KashidaBar(_) | PlacedInline::ReviewAnchor(_) => {}
            PlacedInline::Image(img) => {
                has_inline_image = true;
                if img.height_pt > 0.5
                    && let Some((ra, rd, rs)) = img.run_line_metrics
                {
                    max_img_run_metrics = Some(match max_img_run_metrics {
                        Some((a, d, s)) => (a.max(ra), d.max(rd), s.max(rs)),
                        None => (ra, rd, rs),
                    });
                }
                let base_desc = if has_non_ws_text {
                    max_text_descent
                } else {
                    0.0
                };
                let box_h = img.height_pt + img.effect_top_pt + img.effect_bottom_pt;
                let (asc, desc) = if img.position_pt < -0.05 {
                    // Lowered inline graphics (e.g. OLE Equation 3.0 with `<w:position w:val="-14"/>`)
                    // extend `-position_pt` below the baseline, reducing above-baseline ascent by the
                    // same amount rather than adding `base_desc` on top of the full box height.
                    let shift = -img.position_pt;
                    ((box_h - shift).max(0.0), shift.max(base_desc))
                } else if img.position_pt > 0.05 {
                    (box_h + img.position_pt, base_desc)
                } else {
                    (box_h, base_desc)
                };
                max_win_ascent = max_win_ascent.max(asc);
                max_win_descent = max_win_descent.max(desc);
                max_single = max_single.max(asc + desc);
            }
            PlacedInline::Composite(comp) => {
                has_inline_image = true;
                has_inline_composite = true;
                let desc = if has_non_ws_text {
                    max_text_descent
                } else {
                    0.0
                };
                max_win_ascent = max_win_ascent.max(comp.height_pt);
                max_win_descent = max_win_descent.max(desc);
                max_glyph_ascent = max_glyph_ascent.max(comp.height_pt);
                max_glyph_descent = max_glyph_descent.max(desc);
                max_single = max_single.max(comp.height_pt + desc);
            }
            PlacedInline::Ruby(rb) => {
                has_visible_text = true;
                has_non_ws_text = true;
                max_text_size_pt = max_text_size_pt.max(rb.base_size_pt);
                max_non_fe_natural = max_non_fe_natural.max(rb.ascent_pt + rb.descent_pt);
                max_text_descent = max_text_descent.max(rb.descent_pt);
                max_text_single = max_text_single.max(rb.base_single_pt);
                max_win_ascent = max_win_ascent.max(rb.ascent_pt);
                max_win_descent = max_win_descent.max(rb.descent_pt);
                max_single = max_single.max(rb.single_pt.max(max_win_ascent + max_win_descent));
                if !is_marker_item {
                    has_body_text = true;
                    body_win_ascent = body_win_ascent.max(rb.ascent_pt);
                    body_win_descent = body_win_descent.max(rb.descent_pt);
                    body_single = body_single.max(rb.single_pt);
                }
            }
            PlacedInline::CombinedText(cb) => {
                has_visible_text = true;
                has_non_ws_text = true;
                max_text_size_pt = max_text_size_pt.max(cb.base_size_pt);
                max_non_fe_natural = max_non_fe_natural.max(cb.ascent_pt + cb.descent_pt);
                max_text_descent = max_text_descent.max(cb.descent_pt);
                max_text_single = max_text_single.max(cb.single_pt);
                max_win_ascent = max_win_ascent.max(cb.ascent_pt);
                max_win_descent = max_win_descent.max(cb.descent_pt);
                max_single = max_single.max(cb.single_pt.max(max_win_ascent + max_win_descent));
                if !is_marker_item {
                    has_body_text = true;
                    body_win_ascent = body_win_ascent.max(cb.ascent_pt);
                    body_win_descent = body_win_descent.max(cb.descent_pt);
                    body_single = body_single.max(cb.single_pt);
                }
            }
            PlacedInline::Math(m) => {
                has_inline_math = true;
                let asc = m.baseline_pt;
                let desc = (m.height_pt - m.baseline_pt).max(0.0);
                max_win_ascent = max_win_ascent.max(asc);
                max_win_descent = max_win_descent.max(desc);
                max_single = max_single.max(max_win_ascent + max_win_descent);
            }
        }
    }

    if marker_single > 0.0 && (!has_body_text || marker_single > body_single + 0.05) {
        max_non_fe_natural = max_non_fe_natural.max(marker_win_ascent + marker_win_descent);
        max_text_single = max_text_single.max(marker_single);
        max_win_ascent = max_win_ascent.max(marker_win_ascent);
        max_top_with_ext = max_top_with_ext.max(marker_top_with_ext);
        max_ext_base_top = max_ext_base_top.max(marker_ext_base_top);
        max_win_descent = max_win_descent.max(marker_win_descent);
        max_single = max_single.max(marker_single);
    }

    if !has_visible_text {
        // ECMA-376 §17.3.3.1: when a line with no text runs ends in `<w:r><w:br/></w:r>`,
        // MS Word uses the larger vertical metrics of the `<w:br/>` run and paragraph mark
        // (e.g. a 0-height inline divider followed by a 12pt `<w:br/>` inside a 9pt header).
        let (eff_mark_asc, eff_mark_desc, eff_mark_single, eff_mark_g_asc, eff_mark_g_desc, eff_mark_sz) =
            if let Some(br_st) = br_run_style {
                let br_asc = br_st.win_ascent_ratio * br_st.size_pt;
                let br_desc = br_st.win_descent_ratio * br_st.size_pt;
                let br_single = (br_st.word_single_ratio * br_st.size_pt).max(br_asc + br_desc);
                if br_single > p_mark_single + 0.05 {
                    (br_asc, br_desc, br_single, br_asc, br_desc, br_st.size_pt)
                } else {
                    (p_mark_asc, p_mark_desc, p_mark_single, p_mark_glyph_asc, p_mark_glyph_desc, p_mark.size_pt)
                }
            } else {
                (p_mark_asc, p_mark_desc, p_mark_single, p_mark_glyph_asc, p_mark_glyph_desc, p_mark.size_pt)
            };
        max_text_single = eff_mark_single;
        max_text_size_pt = eff_mark_sz;
        if has_inline_image && !has_inline_math {
            // A standalone inline image without sibling text sits flush on the bottom of its
            // line slot in MS Word (no extra `p_mark_desc` below the image); tiny non-zero icons
            // still keep at least the larger of the empty paragraph/break mark height and the
            // host drawing run's own `<w:rPr>` line height.
            let (floor_asc, floor_desc, floor_single) = match max_img_run_metrics {
                Some((ra, rd, rs)) if rs > eff_mark_single + 0.05 => (ra, rd, rs),
                _ => (eff_mark_asc, eff_mark_desc, eff_mark_single),
            };
            if max_single < floor_single {
                max_text_single = max_text_single.max(floor_single);
                max_win_ascent = max_win_ascent.max(floor_asc);
                max_win_descent = max_win_descent.max(floor_desc);
                max_single = floor_single;
            }
        } else {
            max_win_ascent = max_win_ascent.max(eff_mark_asc);
            max_win_descent = max_win_descent.max(eff_mark_desc);
            max_glyph_ascent = max_glyph_ascent.max(eff_mark_g_asc);
            max_glyph_descent = max_glyph_descent.max(eff_mark_g_desc);
            max_single = max_single.max(eff_mark_single);
        }
    } else if has_inline_image && !has_non_ws_text && !has_inline_math {
        // A line containing only inline images and inter-image whitespace sits flush on the
        // bottom of its slot without adding font descent below the images.
        max_win_descent = 0.0;
        max_single = max_win_ascent.max(p_mark_single);
    } else if !has_non_ws_text && !has_inline_image && !has_inline_math {
        // A whitespace-only line keeps at least the paragraph mark's line metrics while allowing
        // larger-sized space runs (e.g. Heading-styled spaces before a wrapped inline picture)
        // to expand the line height.
        max_win_ascent = max_win_ascent.max(p_mark_asc);
        max_win_descent = max_win_descent.max(p_mark_desc);
        max_single = max_single
            .max(p_mark_single)
            .max(max_win_ascent + max_win_descent);
        max_text_single = max_text_single.max(max_single);
    } else {
        // When runs with different font metrics share a baseline, Word's line box spans
        // `max(winAscent_i + extLeading_i) + max(winDescent_i)` across all runs: a taller
        // external-leading run (e.g. Century Gothic) preserves its leading over a deeper-descent
        // sibling (e.g. Calibri), while a tall zero-leading symbol absorbs smaller siblings' leading.
        let combined = max_top_with_ext.max(max_win_ascent) + max_win_descent;
        max_single = max_single.max(combined);
        if !has_inline_image && !has_inline_math {
            max_text_single = max_text_single.max(combined);
        }
    }

    let (mut h, mut vis_h, mut base, mut desc) = match rule {
        LineSpacingRule::Auto(mult) => {
            // In MS Word, proportional `Auto(mult)` line spacing scales text height, but does NOT
            // multiply an inline image, equation, or taller list marker's extra height by `mult`.
            let eff_body_single =
                body_single.max(body_top_with_ext.max(body_win_ascent) + body_win_descent);
            let h = if (has_inline_image || has_inline_math) && max_single > max_text_single + 0.5 {
                let base_lead = max_text_single.max(p_mark_single);
                let extra_leading = (mult - 1.0).max(0.0) * base_lead;
                (max_text_single * mult).max(max_single + extra_leading).max(1.0)
            } else if marker_item_count > 0
                && has_body_text
                && mult > 1.0
                && max_single > eff_body_single + 0.05
            {
                if settings.compatibility_mode >= 15 || !settings.has_settings_xml {
                    let top = max_top_with_ext.max(max_win_ascent);
                    let bottom =
                        (body_win_descent + (mult - 1.0) * eff_body_single).max(max_win_descent);
                    (top + bottom).max(max_single).max(1.0)
                } else {
                    (eff_body_single * mult + (max_single - eff_body_single)).max(1.0)
                }
            } else {
                (max_single * mult).max(1.0)
            };
            // Word checks whether the last line fits at the bottom of a page/column against
            // its visible single-line height (without trailing extra proportional leading),
            // except double-spaced (`>= 1.9x`) standalone display-math lines whose full
            // proportional line advance is reserved before breaking across pages.
            let vis_h = if mult > 1.0 && !(has_inline_math && !has_visible_text && mult >= 1.9) {
                max_single.min(h).max(1.0)
            } else {
                h
            };
            let base_top = max_ext_base_top.max(max_win_ascent);
            let base = if mult < 1.0
                && !((has_inline_image || has_inline_math) && max_single > max_text_single + 0.5)
            {
                (base_top * mult).min(h)
            } else {
                base_top.min(h)
            };
            (h, vis_h, base, max_win_descent)
        }
        LineSpacingRule::AtLeast(min_pt) => {
            let h = max_single.max(min_pt).max(1.0);
            let extra_top = (h - max_single).max(0.0);
            let base_top = max_ext_base_top.max(max_win_ascent);
            (h, h, (base_top + extra_top).min(h), max_win_descent)
        }
        LineSpacingRule::Exact(exact_pt) => {
            if has_inline_composite && !has_non_ws_text && max_single > exact_pt {
                // Standalone DrawingML inline group/shape (`<wpg:wgp>` / `<wpc:wpc>`) reserves
                // its full inline extent rather than clipping under `lineRule="exact"`.
                (max_single, max_single, max_win_ascent, max_win_descent)
            } else {
                let h = exact_pt.max(1.0);
                let base = if has_inline_image && !has_visible_text {
                    if h >= max_single {
                        (max_win_ascent + (h - max_single)).min(h)
                    } else {
                        (h - max_win_descent).clamp(h * 0.65, h)
                    }
                } else if max_win_descent > h * 0.25 {
                    // Complex-script faces with deep diacritic winDescent (e.g. Simplified Arabic)
                    // anchor their Exact baseline near the typographic descent (~0.20 * h from bottom)
                    // rather than pushing the entire line upward by the full winDescent box.
                    let eff_desc = max_win_descent.min(max_typo_descent.max(h * 0.19).min(h * 0.23));
                    (h - eff_desc).clamp(h * 0.65, h)
                } else if h >= max_single {
                    // MS Word positions the baseline at ~80% of an Exact line slot (20% below
                    // baseline), bounded so the font's winDescent still clears the slot bottom.
                    (h * 0.80).min(h - max_win_descent).clamp(h * 0.65, h)
                } else {
                    (h - max_win_descent).clamp(h * 0.65, h)
                };
                (h, h, base, (h - base).max(0.0))
            }
        }
    };

    // ECMA-376 §17.6.5: snap line advance to `<w:docGrid w:linePitch="..."/>` when active.
    if let Some(pitch) = para.doc_grid_line_pitch_pt.filter(|&p| p > 0.5) {
        if para.snap_to_grid && !matches!(rule, LineSpacingRule::Exact(_)) {
            let natural_box = max_win_ascent + max_win_descent;
            // On a snapped document grid, external leading belongs to the grid rather than the
            // glyph box, so Word tests `winAscent + winDescent` against `linePitch` (e.g. 14pt
            // Times New Roman `15.50pt <= 15.6pt` stays on 1 grid row rather than jumping to 2).
            let grid_test_single = if !has_visible_text && p_mark_fe_grid_test > 0.0 {
                p_mark_fe_grid_test
            } else if has_fe_segment {
                max_fe_natural_box.max(max_non_fe_natural)
            } else {
                natural_box
            };
            if has_inline_image && max_single > max_text_single + 0.5 {
                let grid_h = match rule {
                    LineSpacingRule::Auto(mult) if mult >= 1.99 => natural_box + p_mark_desc,
                    _ => natural_box,
                };
                let snapped = (grid_h / pitch - 1e-9).ceil().max(1.0) * pitch;
                let extra_top = ((snapped - natural_box) * 0.5).max(0.0);
                h = snapped;
                vis_h = snapped;
                base = max_win_ascent + extra_top;
                desc = max_win_descent;
            } else {
                let snapped = match rule {
                    LineSpacingRule::AtLeast(min_pt)
                        if min_pt <= 0.0
                            || (para.character_grid_pitch_pt.is_some()
                                && settings.theme_east_asia_is_ja
                                && min_pt > pitch + 1e-5) =>
                    {
                        h
                    }
                    LineSpacingRule::AtLeast(min_pt) => {
                        let eff_h = if min_pt > pitch + 1e-5 {
                            h.max(min_pt)
                        } else {
                            h.min(grid_test_single.max(min_pt))
                        };
                        if eff_h <= pitch + 1e-5 {
                            pitch
                        } else {
                            ((eff_h / pitch - 1e-9).ceil().max(1.0)) * pitch
                        }
                    }
                    LineSpacingRule::Auto(mult) => {
                        let is_whole_multi =
                            mult >= 1.99 && (mult - mult.round()).abs() < 0.02;
                        let is_fractional_multi = mult > 1.0 + 1e-5 && !is_whole_multi;
                        // For fractional proportional line spacing (e.g. 1.5x `line="360"`),
                        // MS Word tests full single-line advance (including external leading)
                        // against `linePitch` before deciding whether a line stays on `pitch * mult`
                        // or snaps up to whole grid multiples (`ceil(single * mult / pitch) * pitch`).
                        let eff_grid_test = if is_fractional_multi && !has_fe_segment && p_mark_fe_grid_test <= 0.0 {
                            max_single.max(grid_test_single)
                        } else {
                            grid_test_single
                        };
                        let ea_prop = !para.in_table
                            && settings.use_fe_layout
                            && mult > 1.0 + 1e-5
                            && eff_grid_test > pitch + 1e-5;
                        if has_inline_math
                            && max_single > pitch + 1e-5
                            && max_single > max_text_single + 0.5
                        {
                            ((max_single / pitch - 1e-9).ceil().max(1.0)) * pitch
                        } else if ea_prop {
                            let eff_sz = max_text_size_pt.max(p_mark.size_pt);
                            let eff_h = eff_grid_test.max(eff_sz * mult);
                            ((eff_h / pitch - 1e-9).ceil().max(1.0)) * pitch
                        } else if !has_visible_text
                            && !para.in_table
                            && !para.bidi
                            && is_whole_multi
                            && grid_test_single <= pitch + 1e-5
                        {
                            pitch * mult.round()
                        } else if eff_grid_test <= pitch + 1e-5 {
                            pitch * mult
                        } else {
                            let eff_h = (eff_grid_test * mult).max(1.0);
                            ((eff_h / pitch - 1e-9).ceil().max(1.0)) * pitch
                        }
                    }
                    LineSpacingRule::Exact(_) => h,
                };

                if snapped > 0.5 {
                    let single_slot = if grid_test_single <= pitch + 1e-5 {
                        pitch
                    } else {
                        ((grid_test_single / pitch - 1e-9).ceil().max(1.0)) * pitch
                    };
                    let extra_top = if (para.text_alignment_baseline || !settings.use_fe_layout)
                        && !para.in_table
                        && matches!(rule, LineSpacingRule::Auto(mult) if mult > 1.0 + 1e-5)
                    {
                        ((snapped - natural_box) * 0.5).max(0.0)
                    } else if matches!(rule, LineSpacingRule::Auto(_)) && has_cjk_text {
                        ((single_slot - natural_box) * 0.5).max(0.0)
                    } else {
                        ((snapped - max_single) * 0.5).max(0.0)
                    };
                    h = snapped;
                    base = (max_win_ascent + extra_top).min(h);
                    desc = max_win_descent;
                    vis_h = match rule {
                        LineSpacingRule::Auto(mult) if mult > 1.0 + 1e-5 => {
                            single_slot.max(base + desc).min(snapped).max(1.0)
                        }
                        LineSpacingRule::Auto(_) if !items.is_empty() || snapped > pitch + 1e-5 => {
                            (base + desc).min(snapped).max(1.0)
                        }
                        _ => snapped,
                    };
                }
            }
        }
    }

    let eff_glyph_asc = if max_glyph_ascent > 0.0 {
        max_glyph_ascent
    } else {
        max_win_ascent
    };
    let eff_glyph_desc = if max_glyph_descent > 0.0 {
        max_glyph_descent
    } else {
        max_win_descent
    };
    let top_extra_lead = (base - eff_glyph_asc).max(0.0).min((h - 1.0).max(0.0));
    let bot_extra_lead = (h - (base + eff_glyph_desc))
        .max(0.0)
        .min((vis_h - 1.0).max(0.0));

    (h, vis_h, base, desc, top_extra_lead, bot_extra_lead)
}

/// Maps each `InlineIR` index (`0..=para.inlines.len()`) to its starting atomic token index
/// in `tokenize_paragraph` so anchors positioned mid-paragraph resolve onto their true split page.
pub fn paragraph_inline_token_offsets(
    para: &ParagraphIR,
    avail_width_pt: f64,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> Vec<usize> {
    tokenize_paragraph_with_inline_offsets(para, avail_width_pt, settings, pool, math_measurer, field_ctx).1
}

fn tokenize_paragraph(
    para: &ParagraphIR,
    avail_width_pt: f64,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> Vec<AtomicToken> {
    tokenize_paragraph_with_inline_offsets(para, avail_width_pt, settings, pool, math_measurer, field_ctx).0
}

fn tokenize_paragraph_with_inline_offsets(
    para: &ParagraphIR,
    avail_width_pt: f64,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> (Vec<AtomicToken>, Vec<usize>) {
    enum ResolvedPiece<'a> {
        Text {
            text: String,
            style: &'a ResolvedRunStyle,
            explicit_rtl: bool,
            border: Option<super::ir::BorderStroke>,
        },
        Footnote {
            footnote_id: i64,
            mark_text: &'a str,
            style: &'a ResolvedRunStyle,
        },
        Tab(&'a ResolvedRunStyle),
        PositionalTab {
            align: TabAlignKind,
            leader: TabLeaderKind,
            relative_to_margin: bool,
            style: &'a ResolvedRunStyle,
        },
        LineBreak,
        StyledLineBreak(&'a ResolvedRunStyle),
        ClearBreak(LineBreakClear),
        ColumnBreak,
        PageBreak,
        Image(&'a InlineImageIR),
        Composite(&'a InlineCompositeIR),
        Ruby(&'a RubyInlineIR),
        CombinedText(&'a CombinedTextInlineIR),
        Math(&'a super::math_layout::MathIR),
        MathFallback(&'a MathFallbackIR),
        ReviewAnchor(usize),
    }

    let mut pieces: Vec<ResolvedPiece<'_>> = Vec::with_capacity(para.inlines.len());
    let mut piece_to_inline_idx: Vec<usize> = Vec::with_capacity(para.inlines.len());
    let mut needs_bidi = para.bidi;
    for (inl_idx, inline) in para.inlines.iter().enumerate() {
        let len_before = pieces.len();
        match inline {
            InlineIR::Text(run) => {
                if run.style.rtl || run.text.chars().any(is_strong_rtl_char) {
                    needs_bidi = true;
                }
                pieces.push(ResolvedPiece::Text {
                    text: run.text.clone(),
                    style: &run.style,
                    explicit_rtl: run.style.rtl,
                    border: None,
                });
            }
            InlineIR::BorderedText { run, border } => {
                if run.style.rtl || run.text.chars().any(is_strong_rtl_char) {
                    needs_bidi = true;
                }
                pieces.push(ResolvedPiece::Text {
                    text: run.text.clone(),
                    style: &run.style,
                    explicit_rtl: run.style.rtl,
                    border: Some(*border),
                });
            }
            InlineIR::Field {
                kind,
                fallback_text,
                style,
            } => {
                let resolved = match field_ctx {
                    Some(ctx) => ctx.format_field(*kind),
                    None => {
                        if fallback_text.is_empty() {
                            "1".to_string()
                        } else {
                            fallback_text.clone()
                        }
                    }
                };
                if style.rtl || resolved.chars().any(is_strong_rtl_char) {
                    needs_bidi = true;
                }
                pieces.push(ResolvedPiece::Text {
                    text: resolved,
                    style,
                    explicit_rtl: style.rtl,
                    border: None,
                });
            }
            InlineIR::FootnoteRef {
                footnote_id,
                mark_text,
                style,
            } => pieces.push(ResolvedPiece::Footnote {
                footnote_id: *footnote_id,
                mark_text,
                style,
            }),
            InlineIR::Tab(style) => pieces.push(ResolvedPiece::Tab(style)),
            InlineIR::PositionalTab {
                align,
                leader,
                relative_to_margin,
                style,
            } => pieces.push(ResolvedPiece::PositionalTab {
                align: *align,
                leader: *leader,
                relative_to_margin: *relative_to_margin,
                style,
            }),
            InlineIR::LineBreak => pieces.push(ResolvedPiece::LineBreak),
            InlineIR::StyledLineBreak(st) => pieces.push(ResolvedPiece::StyledLineBreak(st)),
            InlineIR::ClearBreak(c) => pieces.push(ResolvedPiece::ClearBreak(*c)),
            InlineIR::ColumnBreak => {
                // In MS Word, `<w:br w:type="column"/>` inside a table cell is a no-op.
                if !para.in_table {
                    pieces.push(ResolvedPiece::ColumnBreak);
                }
            }
            InlineIR::PageBreak => pieces.push(ResolvedPiece::PageBreak),
            InlineIR::InlineImage(img) => pieces.push(ResolvedPiece::Image(img)),
            InlineIR::InlineComposite(comp) => pieces.push(ResolvedPiece::Composite(comp)),
            InlineIR::Ruby(rb) => pieces.push(ResolvedPiece::Ruby(rb)),
            InlineIR::CombinedText(cb) => pieces.push(ResolvedPiece::CombinedText(cb)),
            InlineIR::Math(m) => pieces.push(ResolvedPiece::Math(m)),
            InlineIR::MathFallback(m) => pieces.push(ResolvedPiece::MathFallback(m)),
            InlineIR::ReviewAnchor(id) => pieces.push(ResolvedPiece::ReviewAnchor(*id)),
        }
        if pieces.len() > len_before {
            piece_to_inline_idx.push(inl_idx);
        }
    }

    // Run paragraph-wide UAX #9 BiDi analysis once across all runs so neutral punctuation
    // (parentheses, colons, spaces) spanning `<w:r>` boundaries resolves at the true paragraph level.
    let bidi_levels: Option<(Vec<u8>, Vec<Option<(usize, usize)>>)> = if needs_bidi {
        let mut flat = String::new();
        let mut ranges: Vec<Option<(usize, usize)>> = Vec::with_capacity(pieces.len());
        for piece in &pieces {
            match piece {
                ResolvedPiece::Text { text, .. } => {
                    let s = flat.len();
                    flat.push_str(text);
                    ranges.push(Some((s, flat.len())));
                }
                ResolvedPiece::Tab(_) | ResolvedPiece::PositionalTab { .. } => {
                    flat.push('\t');
                    ranges.push(None);
                }
                ResolvedPiece::LineBreak
                | ResolvedPiece::StyledLineBreak(_)
                | ResolvedPiece::ClearBreak(_)
                | ResolvedPiece::ColumnBreak
                | ResolvedPiece::PageBreak => {
                    flat.push('\n');
                    ranges.push(None);
                }
                ResolvedPiece::ReviewAnchor(_) => {
                    ranges.push(None);
                }
                ResolvedPiece::Image(_)
                | ResolvedPiece::Composite(_)
                | ResolvedPiece::Ruby(_)
                | ResolvedPiece::CombinedText(_)
                | ResolvedPiece::Math(_)
                | ResolvedPiece::MathFallback(_)
                | ResolvedPiece::Footnote { .. } => {
                    flat.push('\u{FFFC}');
                    ranges.push(None);
                }
            }
        }
        let default_lvl = if para.bidi {
            Some(unicode_bidi::Level::rtl())
        } else {
            Some(unicode_bidi::Level::ltr())
        };
        let info = BidiInfo::new(&flat, default_lvl);
        let lvls: Vec<u8> = info.levels.iter().map(|l| l.number()).collect();
        Some((lvls, ranges))
    } else {
        None
    };

    let char_delta = para.doc_grid_char_delta_pt;
    let legacy_cell_hyphen_budget_pt = if para.in_table
        && settings.use_fe_layout
        && settings.compress_cjk_punctuation
        && settings.compatibility_mode <= 14
    {
        Some(
            (avail_width_pt
                - para.ind_left_pt.max(0.0)
                - para.ind_right_pt.max(0.0)
                - para.ind_first_line_pt.max(0.0))
            .max(0.0),
        )
    } else {
        None
    };
    let mut out = Vec::new();
    let mut inline_tok_starts: Vec<usize> = vec![usize::MAX; para.inlines.len() + 1];
    for (p_idx, piece) in pieces.into_iter().enumerate() {
        let inl_idx = piece_to_inline_idx[p_idx];
        if inline_tok_starts[inl_idx] == usize::MAX {
            inline_tok_starts[inl_idx] = out.len();
        }
        match piece {
            ResolvedPiece::Text {
                text,
                style,
                explicit_rtl,
                border,
            } => {
                if text.is_empty() {
                    continue;
                }
                let out_start = out.len();
                let mut used_bidi = false;
                if let Some((ref lvls, ref ranges)) = bidi_levels {
                    if let Some((start_b, end_b)) = ranges[p_idx] {
                        used_bidi = true;
                        let sub_lvls = &lvls[start_b..end_b];
                        let mut pos = 0usize;
                        while pos < text.len() {
                            let mut lvl = sub_lvls[pos];
                            let mut end = pos + 1;
                            while end < text.len()
                                && (!text.is_char_boundary(end) || sub_lvls[end] == lvl)
                            {
                                end += 1;
                            }
                            let slice = &text[pos..end];
                            // If a neutral-only slice sits inside an explicit `<w:rtl/>` run in an
                            // LTR paragraph, respect the run's RTL level.
                            if explicit_rtl
                                && lvl == 0
                                && slice.chars().all(|c| !c.is_ascii_alphanumeric())
                            {
                                lvl = 1;
                            }
                            let eff_char_delta =
                                if style.skip_doc_grid_char_delta { 0.0 } else { char_delta };
                            split_directional_slice(
                                slice,
                                style,
                                lvl % 2 == 1,
                                lvl,
                                eff_char_delta,
                                para.kinsoku,
                                legacy_cell_hyphen_budget_pt,
                                pool,
                                &mut out,
                            );
                            pos = end;
                        }
                    }
                }
                if !used_bidi {
                    let eff_char_delta =
                        if style.skip_doc_grid_char_delta { 0.0 } else { char_delta };
                    split_directional_slice(
                        &text,
                        style,
                        false,
                        0,
                        eff_char_delta,
                        para.kinsoku,
                        legacy_cell_hyphen_budget_pt,
                        pool,
                        &mut out,
                    );
                }
                if let Some(bdr) = border {
                    for tok in &mut out[out_start..] {
                        match tok {
                            AtomicToken::Word { segments, .. }
                            | AtomicToken::Spaces { segments, .. } => {
                                for seg in segments {
                                    seg.border = Some(bdr);
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            ResolvedPiece::Footnote {
                footnote_id,
                mark_text,
                style,
            } => {
                let segs = if mark_text.is_empty() {
                    Vec::new()
                } else {
                    shape_text_run(pool, mark_text, style, false)
                };
                let w: f64 = segs.iter().map(|s| s.width_pt).sum();
                if let Some(AtomicToken::Word {
                    raw_text,
                    segments,
                    width_pt,
                    footnote_id: prev_fn,
                    ..
                }) = out.last_mut()
                {
                    if prev_fn.is_none() {
                        raw_text.push_str(mark_text);
                        segments.extend(segs);
                        *width_pt += w;
                        *prev_fn = Some(footnote_id);
                        continue;
                    }
                }
                let base_lvl = u8::from(para.bidi);
                out.push(AtomicToken::Word {
                    raw_text: mark_text.to_string(),
                    style: style.clone(),
                    rtl: false,
                    bidi_level: base_lvl,
                    segments: segs,
                    width_pt: w,
                    footnote_id: Some(footnote_id),
                });
            }
            ResolvedPiece::Tab(style) => out.push(AtomicToken::Tab {
                style: style.clone(),
                is_list_tab: false,
            }),
            ResolvedPiece::PositionalTab {
                align,
                leader,
                relative_to_margin,
                style,
            } => out.push(AtomicToken::PositionalTab {
                align,
                leader,
                relative_to_margin,
                style: style.clone(),
            }),
            ResolvedPiece::LineBreak => out.push(AtomicToken::ForcedLineBreak),
            ResolvedPiece::StyledLineBreak(st) => {
                out.push(AtomicToken::ForcedStyledLineBreak(Box::new(st.clone())));
            }
            ResolvedPiece::ClearBreak(c) => out.push(AtomicToken::ForcedClearBreak(c)),
            ResolvedPiece::ColumnBreak => out.push(AtomicToken::ForcedColumnBreak),
            ResolvedPiece::PageBreak => out.push(AtomicToken::ForcedPageBreak),
            ResolvedPiece::Image(img) => out.push(AtomicToken::Image(img.clone())),
            ResolvedPiece::Composite(comp) => out.push(AtomicToken::Composite(comp.clone())),
            ResolvedPiece::Ruby(rb) => out.push(AtomicToken::Ruby(shape_ruby_inline(rb, pool))),
            ResolvedPiece::CombinedText(cb) => {
                out.push(AtomicToken::CombinedText(shape_combined_text_inline(cb, pool)))
            }
            ResolvedPiece::ReviewAnchor(id) => out.push(AtomicToken::ReviewAnchor(id)),
            ResolvedPiece::Math(math) => {
                if let Some(m) = math_measurer.measure_native_math(math, pool) {
                    let max_math_w = (avail_width_pt - para.ind_left_pt - para.ind_right_pt)
                        .max(if para.in_table { 24.0 } else { 72.0 });
                    let should_split_math = if math.display {
                        let tol = if para.in_table { 1.0 } else { 18.0 };
                        m.width_pt > max_math_w + tol
                    } else {
                        m.width_pt > (math.size_pt * 2.5).max(34.0)
                    };
                    if should_split_math && !math.nodes.is_empty() {
                        let chunks = split_oversized_math_nodes(&math.nodes, math.display);
                        if chunks.len() > 1 {
                            let base_lvl = u8::from(para.bidi);
                            let total_chunks = chunks.len();
                            for (ci, chunk_nodes) in chunks.into_iter().enumerate() {
                                let trail_gap_pt = if ci + 1 < total_chunks {
                                    math_chunk_trailing_gap_pt(&chunk_nodes, math.size_pt)
                                } else {
                                    0.0
                                };
                                let sub_ir = super::math_layout::MathIR {
                                    nodes: chunk_nodes,
                                    display: math.display,
                                    size_pt: math.size_pt,
                                    para_size_pt: math.para_size_pt,
                                    color: math.color,
                                    left_pad_em: if ci == 0 { math.left_pad_em } else { 0.0 },
                                    right_pad_em: if ci + 1 == total_chunks {
                                        math.right_pad_em
                                    } else {
                                        0.0
                                    },
                                    has_revision: math.has_revision,
                                };
                                if let Some(mut sm) =
                                    math_measurer.measure_native_math(&sub_ir, pool)
                                {
                                    // Only the final chunk of a wrapped display equation forces a
                                    // mandatory line break; intermediate chunks wrap naturally.
                                    if ci + 1 < total_chunks {
                                        sm.display = false;
                                    }
                                    out.push(AtomicToken::Math(sm));
                                    if trail_gap_pt > 0.05 {
                                        out.push(AtomicToken::Spaces {
                                            rtl: false,
                                            bidi_level: base_lvl,
                                            segments: Vec::new(),
                                            width_pt: trail_gap_pt,
                                            space_count: 0,
                                            shrinkable_count: 0,
                                            shrinkable_w_pt: 0.0,
                                            is_ideographic: false,
                                        });
                                    }
                                }
                            }
                            continue;
                        }
                    }
                    out.push(AtomicToken::Math(m));
                }
            }
            ResolvedPiece::MathFallback(math) => {
                if let Some(m) = math_measurer.measure_math(math) {
                    out.push(AtomicToken::Math(m));
                }
            }
        }
    }

    let raw_end = out.len();
    inline_tok_starts[para.inlines.len()] = raw_end;
    let mut back = raw_end;
    for slot in inline_tok_starts.iter_mut().rev() {
        if *slot == usize::MAX {
            *slot = back;
        } else {
            back = *slot;
        }
    }

    // ECMA-376 §17.3.1.2 (`autoSpaceDE`) & §17.3.1.3 (`autoSpaceDN`): in East Asian layout,
    // MS Word inserts a 1/4-em automatic spacer between adjacent CJK ideographs/kana/hangul
    // and ASCII letters or digits unless explicitly disabled.
    if settings.use_fe_layout && (para.auto_space_de || para.auto_space_dn) && out.len() >= 2 {
        let mut spaced: Vec<AtomicToken> = Vec::with_capacity(out.len() + 8);
        let mut raw_to_spaced: Vec<usize> = Vec::with_capacity(out.len() + 1);
        let is_cjk_autospace = |c: char| {
            matches!(
                c,
                '\u{3041}'..='\u{3096}'
                    | '\u{30A1}'..='\u{30FA}'
                    | '\u{3400}'..='\u{4DBF}'
                    | '\u{4E00}'..='\u{9FFF}'
                    | '\u{AC00}'..='\u{D7AF}'
                    | '\u{F900}'..='\u{FAFF}'
            )
        };
        for tok in out {
            let need_gap = match (spaced.last(), &tok) {
                (
                    Some(AtomicToken::Word {
                        raw_text: a_txt,
                        style: a_st,
                        bidi_level: a_lvl,
                        footnote_id: None,
                        ..
                    }),
                    AtomicToken::Word {
                        raw_text: b_txt,
                        style: b_st,
                        bidi_level: b_lvl,
                        footnote_id: None,
                        ..
                    },
                ) => {
                    match (a_txt.chars().last(), b_txt.chars().next()) {
                        (Some(ac), Some(bc)) => {
                            let dn = para.auto_space_dn
                                && ((is_cjk_autospace(ac) && bc.is_ascii_digit())
                                    || (ac.is_ascii_digit() && is_cjk_autospace(bc)));
                            let de = para.auto_space_de
                                && ((is_cjk_autospace(ac) && bc.is_ascii_alphabetic())
                                    || (ac.is_ascii_alphabetic() && is_cjk_autospace(bc)));
                            if dn || de {
                                Some((0.25 * a_st.size_pt.max(b_st.size_pt), (*a_lvl).min(*b_lvl)))
                            } else {
                                None
                            }
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
            if let Some((gap_pt, lvl)) = need_gap {
                let shrinkable = !settings.compress_cjk_punctuation;
                spaced.push(AtomicToken::Spaces {
                    rtl: false,
                    bidi_level: lvl,
                    segments: Vec::new(),
                    width_pt: gap_pt,
                    space_count: 1,
                    shrinkable_count: usize::from(shrinkable),
                    shrinkable_w_pt: if shrinkable { gap_pt } else { 0.0 },
                    is_ideographic: false,
                });
            }
            raw_to_spaced.push(spaced.len());
            spaced.push(tok);
        }
        raw_to_spaced.push(spaced.len());
        for s in &mut inline_tok_starts {
            *s = raw_to_spaced[(*s).min(raw_to_spaced.len() - 1)];
        }
        return (spaced, inline_tok_starts);
    }

    (out, inline_tok_starts)
}

fn split_directional_slice(
    slice: &str,
    style: &ResolvedRunStyle,
    rtl: bool,
    bidi_level: u8,
    char_delta_pt: f64,
    kinsoku: bool,
    legacy_cell_hyphen_budget_pt: Option<f64>,
    pool: &mut FontPool,
    out: &mut Vec<AtomicToken>,
) {
    let mut idx = 0usize;
    while idx < slice.len() {
        let rest = &slice[idx..];
        let first_ch = rest.chars().next().unwrap();

        if first_ch == '\n' {
            out.push(AtomicToken::ForcedLineBreak);
            idx += 1;
            continue;
        }
        if first_ch == '\r' {
            idx += 1;
            continue;
        }
        if first_ch == '\t' {
            out.push(AtomicToken::Tab {
                style: style.clone(),
                is_list_tab: false,
            });
            idx += 1;
            continue;
        }

        // For RTL Arabic runs spanning words and spaces, shape the contiguous slice in a single
        // OpenType call before slicing back into word/space tokens so inter-word GPOS `kern`
        // pairs with spaces (e.g. calligraphic initial Kaf in Traditional Arabic) are preserved.
        if rtl && char_delta_pt.abs() < 1e-4 && legacy_cell_hyphen_budget_pt.is_none() {
            if let Some(consumed) =
                try_push_kerned_arabic_span(rest, style, bidi_level, pool, out)
            {
                idx += consumed;
                continue;
            }
        }

        if is_breakable_space(first_ch) {
            let mut len = first_ch.len_utf8();
            for ch in rest[len..].chars() {
                if is_breakable_space(ch) {
                    len += ch.len_utf8();
                } else {
                    break;
                }
            }
            let sp_str = &rest[..len];
            let segs = shape_text_run(pool, sp_str, style, rtl);
            let w: f64 = segs.iter().map(|s| s.width_pt).sum();
            let sc = sp_str.chars().count();
            out.push(AtomicToken::Spaces {
                rtl,
                bidi_level,
                segments: segs,
                width_pt: w,
                space_count: sc,
                shrinkable_count: sc,
                shrinkable_w_pt: w,
                is_ideographic: false,
            });
            idx += len;
            continue;
        }

        // Fullwidth ideographic space (U+3000) hangs at line wrap like breakable whitespace
        // (never overflowing onto a blank continuation line), yet retains its 1em advance
        // within the line margin on right/center/left final lines and preserves underlining.
        if first_ch == '\u{3000}' {
            let tok_str = &rest[..first_ch.len_utf8()];
            let segs = if char_delta_pt.abs() > 1e-4 {
                let id_style = ResolvedRunStyle {
                    tracking_pt: style.tracking_pt + char_delta_pt,
                    ..style.clone()
                };
                shape_text_run(pool, tok_str, &id_style, rtl)
            } else {
                shape_text_run(pool, tok_str, style, rtl)
            };
            let w: f64 = segs.iter().map(|s| s.width_pt).sum();
            out.push(AtomicToken::Spaces {
                rtl,
                bidi_level,
                segments: segs,
                width_pt: w,
                space_count: 1,
                shrinkable_count: 0,
                shrinkable_w_pt: 0.0,
                is_ideographic: true,
            });
            idx += first_ch.len_utf8();
            continue;
        }

        // Tibetan syllable segmentation: permit breaks right after tsheg (U+0F0B) or shad (U+0F0D/0F0E)
        // while keeping subjoined letters and vowel signs attached to the syllable.
        if is_tibetan_char(first_ch) {
            let len = next_tibetan_syllable_end(rest);
            if len > 0 {
                let tok_str = &rest[..len];
                push_word_token(tok_str, style, rtl, bidi_level, 0.0, pool, out);
                idx += len;
                continue;
            }
        }

        // Southeast Asian spaceless scripts (Lao, Khmer, Myanmar): segment contiguous
        // runs into orthographic syllable tokens so lines break cleanly without splitting
        // preposed vowels, tone marks, coeng subscripts, or medial stacks.
        // Thai (`0x0E00..=0x0E7F`) stays grouped between whitespace like standard words in
        // Word without a Thai dictionary, falling back to cluster-safe syllable splitting in
        // `emergency_split_word` only when a single contiguous Thai run exceeds the line width.
        if is_sea_syllable_char(first_ch) && !is_thai_char(first_ch) {
            let len = next_sea_syllable_end(rest);
            if len > 0 {
                let tok_str = &rest[..len];
                push_word_token(tok_str, style, rtl, bidi_level, 0.0, pool, out);
                idx += len;
                continue;
            }
        }

        // When OpenType kerning (`w:kern`) is active on a CJK run, shape contiguous CJK
        // sequences as a single run before slicing into kinsoku tokens so cross-glyph GPOS
        // `kern` pairs (e.g. kana/punctuation pairs in Yu Gothic) are preserved.
        let kern_enabled = style.kern_pt > 0.0 && style.render_size_pt() >= style.kern_pt;
        if kern_enabled
            && !rtl
            && char_delta_pt.abs() < 1e-4
            && ((kinsoku && is_cjk_no_end_punct(first_ch)) || is_breakable_cjk_char(first_ch, kinsoku))
        {
            if let Some(consumed) =
                try_push_kerned_cjk_span(rest, style, bidi_level, kinsoku, pool, out)
            {
                idx += consumed;
                continue;
            }
        }

        // CJK kinsoku: opening brackets/quotes (`no-end`) bind to the following glyph so they
        // never dangle at line-end, while closing punctuation/small kana (`no-start`) bind to
        // the preceding glyph so they never begin a wrapped line (disabled when `<w:kinsoku w:val="0"/>`).
        if kinsoku && is_cjk_no_end_punct(first_ch) {
            let mut len = first_ch.len_utf8();
            // Consume any consecutive opening marks plus the first following non-space char.
            let mut attached_base = false;
            for ch in rest[len..].chars() {
                if ch == '\n' || ch == '\r' || ch == '\t' || ch == '\u{3000}' || is_breakable_space(ch) {
                    break;
                }
                if !attached_base {
                    len += ch.len_utf8();
                    if !is_cjk_no_end_punct(ch) {
                        attached_base = true;
                    }
                } else if is_cjk_no_start_punct(ch) {
                    len += ch.len_utf8();
                } else {
                    break;
                }
            }
            let tok_str = &rest[..len];
            push_word_token(tok_str, style, rtl, bidi_level, char_delta_pt, pool, out);
            idx += len;
            continue;
        }

        if is_breakable_cjk_char(first_ch, kinsoku) {
            let mut len = first_ch.len_utf8();
            if kinsoku {
                for ch in rest[len..].chars() {
                    if is_cjk_no_start_punct(ch) {
                        len += ch.len_utf8();
                    } else {
                        break;
                    }
                }
            }
            let tok_str = &rest[..len];
            push_word_token(tok_str, style, rtl, bidi_level, char_delta_pt, pool, out);
            idx += len;
            continue;
        }

        let mut len = 0usize;
        // Under legacy East Asian punctuation compression (`compat <= 14`) inside table cells,
        // MS Word keeps ASCII hyphenated compounds (`[A-Za-z]-[A-Za-z]`, non-URL) unbroken at
        // hyphens so compounds either stay intact on one line or wrap at character boundaries.
        let keep_whole_legacy_hyphen = if legacy_cell_hyphen_budget_pt.is_some() {
            let mut full_len = 0usize;
            for ch in rest.chars() {
                if ch == '\n'
                    || ch == '\r'
                    || ch == '\t'
                    || is_breakable_space(ch)
                    || (full_len > 0 && (is_breakable_cjk(ch) || is_cjk_no_end_punct(ch)))
                {
                    break;
                }
                full_len += ch.len_utf8();
            }
            let cand = &rest[..full_len];
            cand.len() <= 48
                && !cand.contains('.')
                && !cand.starts_with("http://")
                && !cand.starts_with("https://")
                && !cand.starts_with("www.")
                && cand.as_bytes().windows(3).any(|w| {
                    w[0].is_ascii_alphabetic() && w[1] == b'-' && w[2].is_ascii_alphabetic()
                })
        } else {
            false
        };
        for ch in rest.chars() {
            if ch == '\n' || ch == '\r' || ch == '\t' || ch == '\u{3000}' || is_breakable_space(ch) {
                break;
            }
            if len > 0
                && (is_breakable_cjk_char(ch, kinsoku)
                    || (kinsoku && is_cjk_no_end_punct(ch))
                    || is_tibetan_char(ch)
                    || (is_sea_syllable_char(ch) && !is_thai_char(ch)))
            {
                break;
            }
            len += ch.len_utf8();
            if !keep_whole_legacy_hyphen
                && matches!(ch, '-' | '\u{2010}' | '\u{2013}' | '\u{2014}' | '\u{200B}' | '\u{00AD}')
                && len < rest.len()
            {
                let next_is_closing = rest[len..]
                    .chars()
                    .next()
                    .is_some_and(|nc| {
                        matches!(
                            nc,
                            ')' | ']' | '}' | ',' | '.' | ';' | ':' | '!' | '?' | '"' | '\''
                                | '\u{201D}' | '\u{2019}' | '\u{00BB}'
                        ) || is_cjk_no_start_punct(nc)
                    });
                if !next_is_closing {
                    break;
                }
            }
        }
        let word_str = &rest[..len];
        push_word_token(word_str, style, rtl, bidi_level, char_delta_pt, pool, out);
        idx += len;
    }
}

/// In MS Word, a positive `firstLine` indent inside a narrow table cell does not push
/// a short 1-2 character / single-cluster cell label onto a second line when `firstLine`
/// exceeds the cell's usable width. Multi-character words wider than the cell itself
/// (which still wrap across lines even without `firstLine`) keep their native `firstLine`
/// indent so first-line breaks match MS Word.
fn effective_first_line_indent_pt(
    para: &ParagraphIR,
    tokens: &[AtomicToken],
    avail_width_pt: f64,
    eff_ind_right: f64,
) -> f64 {
    if !para.in_table || para.ind_first_line_pt <= 0.0 || para.list_marker.is_some() {
        return para.ind_first_line_pt;
    }
    let band_w = if para.bidi {
        avail_width_pt - para.ind_right_pt - para.ind_left_pt
    } else {
        avail_width_pt - eff_ind_right - para.ind_left_pt
    };
    if para.ind_first_line_pt <= (band_w - 4.0).max(0.0) {
        return para.ind_first_line_pt;
    }
    let mut total_w = 0.0f64;
    let mut total_chars = 0usize;
    for tok in tokens {
        match tok {
            AtomicToken::Word {
                raw_text,
                width_pt,
                ..
            } => {
                total_w += *width_pt;
                total_chars += raw_text.chars().count();
            }
            AtomicToken::ReviewAnchor(_) => {}
            _ => return para.ind_first_line_pt,
        }
    }
    if total_chars == 0 {
        return para.ind_first_line_pt;
    }
    if total_w <= band_w + 0.5 || (total_chars <= 2 && total_w <= band_w.max(12.0) + 6.0) {
        0.0
    } else {
        para.ind_first_line_pt
    }
}

/// Under `<w:docGrid w:type="linesAndChars"|"snapToChars"/>` with `<w:adjustRightInd/>`,
/// MS Word rounds the available East Asian line width down to an integer multiple of the
/// character grid pitch by increasing the effective right indent.
fn effective_right_indent_pt(para: &ParagraphIR, avail_width_pt: f64) -> f64 {
    let mut right = para.ind_right_pt;
    if !para.bidi && para.snap_to_grid && para.adjust_right_ind {
        if let Some(pitch) = para.character_grid_pitch_pt.filter(|&p| p >= 1.0) {
            let has_cjk = para.inlines.iter().any(|inl| match inl {
                InlineIR::Text(tr) | InlineIR::BorderedText { run: tr, .. } => {
                    tr.text.chars().any(is_east_asian_scalar)
                }
                InlineIR::Ruby(_) => true,
                _ => false,
            });
            if has_cjk {
                let hang_pt = (-para.ind_first_line_pt).max(0.0);
                let width = avail_width_pt - para.ind_left_pt - right - hang_pt;
                if width >= pitch {
                    let remainder = (width + 0.025).rem_euclid(pitch) - 0.025;
                    right += remainder.max(0.0);
                }
            }
        }
    }
    right
}

/// Shapes a contiguous run of CJK kinsoku tokens in a single `shape_text_run` call so
/// OpenType GPOS `kern` pairs across adjacent CJK glyphs are preserved, then slices the
/// shaped glyphs back into individual kinsoku `AtomicToken::Word` items.
fn try_push_kerned_cjk_span(
    rest: &str,
    style: &ResolvedRunStyle,
    bidi_level: u8,
    kinsoku: bool,
    pool: &mut FontPool,
    out: &mut Vec<AtomicToken>,
) -> Option<usize> {
    let mut bounds: Vec<(usize, usize)> = Vec::new();
    let mut pos = 0usize;
    while pos < rest.len() {
        let sub = &rest[pos..];
        let ch = sub.chars().next()?;
        if kinsoku && is_cjk_no_end_punct(ch) {
            let mut len = ch.len_utf8();
            let mut attached_base = false;
            for nc in sub[len..].chars() {
                if nc == '\n' || nc == '\r' || nc == '\t' || nc == '\u{3000}' || is_breakable_space(nc) {
                    break;
                }
                if !attached_base {
                    len += nc.len_utf8();
                    if !is_cjk_no_end_punct(nc) {
                        attached_base = true;
                    }
                } else if is_cjk_no_start_punct(nc) {
                    len += nc.len_utf8();
                } else {
                    break;
                }
            }
            bounds.push((pos, pos + len));
            pos += len;
        } else if is_breakable_cjk_char(ch, kinsoku) {
            let mut len = ch.len_utf8();
            if kinsoku {
                for nc in sub[len..].chars() {
                    if is_cjk_no_start_punct(nc) {
                        len += nc.len_utf8();
                    } else {
                        break;
                    }
                }
            }
            bounds.push((pos, pos + len));
            pos += len;
        } else {
            break;
        }
    }
    if bounds.len() < 2 {
        return None;
    }
    let span_str = &rest[..pos];
    let whole_segs = shape_text_run(pool, span_str, style, false);
    if whole_segs.is_empty() {
        return None;
    }
    // Verify monotonic segment text coverage and collect (seg_idx, abs_start, abs_end, glyph).
    let mut seg_bases: Vec<usize> = Vec::with_capacity(whole_segs.len());
    let mut seg_cursor = 0usize;
    for seg in &whole_segs {
        if !span_str[seg_cursor..].starts_with(&seg.text) {
            return None;
        }
        seg_bases.push(seg_cursor);
        seg_cursor += seg.text.len();
    }
    if seg_cursor != pos {
        return None;
    }
    let mut per_tok: Vec<Vec<ShapedSegment>> = vec![Vec::new(); bounds.len()];
    for (si, seg) in whole_segs.iter().enumerate() {
        let seg_base = seg_bases[si];
        let mut ti = 0usize;
        for g in &seg.glyphs {
            let abs_s = seg_base + g.text_range.start;
            let abs_e = seg_base + g.text_range.end;
            while ti < bounds.len() && bounds[ti].1 <= abs_s {
                ti += 1;
            }
            if ti >= bounds.len() || abs_s < bounds[ti].0 || abs_e > bounds[ti].1 {
                return None;
            }
            let (b0, _) = bounds[ti];
            let local_g = PositionedGlyph {
                glyph_id: g.glyph_id,
                x_advance_em: g.x_advance_em,
                x_offset_em: g.x_offset_em,
                y_offset_em: g.y_offset_em,
                text_range: (abs_s - b0)..(abs_e - b0),
                is_space: g.is_space,
            };
            let g_w = local_g.x_advance_em * seg.render_size_pt;
            let append_same = per_tok[ti].last().is_some_and(|prev| {
                prev.face == seg.face
                    && prev.is_fallback_face == seg.is_fallback_face
                    && (prev.render_size_pt - seg.render_size_pt).abs() < 1e-4
            });
            if append_same {
                let prev = per_tok[ti].last_mut().unwrap();
                prev.glyphs.push(local_g);
                prev.width_pt += g_w;
            } else {
                let ns = ShapedSegment {
                    leader_pitch_pt: None,
                    face: seg.face,
                    text: String::new(),
                    render_size_pt: seg.render_size_pt,
                    baseline_shift_pt: seg.baseline_shift_pt,
                    rtl: seg.rtl,
                    style: seg.style.clone(),
                    glyphs: vec![local_g],
                    width_pt: g_w,
                    face_win_ascent_ratio: seg.face_win_ascent_ratio,
                    face_win_descent_ratio: seg.face_win_descent_ratio,
                    face_word_single_ratio: seg.face_word_single_ratio,
                    face_ext_leading_ratio: seg.face_ext_leading_ratio,
                    face_east_asian_family: seg.face_east_asian_family,
                    is_fallback_face: seg.is_fallback_face,
                    border: seg.border,
                };
                per_tok[ti].push(ns);
            }
        }
    }
    for (ti, mut norm_segs) in per_tok.into_iter().enumerate() {
        let (b0, b1) = bounds[ti];
        let tok_str = &span_str[b0..b1];
        for seg in &mut norm_segs {
            let seg_lo = seg.glyphs.iter().map(|g| g.text_range.start).min().unwrap_or(0);
            let seg_hi = seg.glyphs.iter().map(|g| g.text_range.end).max().unwrap_or(seg_lo);
            seg.text = tok_str.get(seg_lo..seg_hi).unwrap_or("").to_string();
            for g in &mut seg.glyphs {
                g.text_range = (g.text_range.start - seg_lo)..(g.text_range.end - seg_lo);
            }
        }
        let w: f64 = norm_segs.iter().map(|s| s.width_pt).sum();
        out.push(AtomicToken::Word {
            raw_text: tok_str.to_string(),
            style: style.clone(),
            rtl: false,
            bidi_level,
            segments: norm_segs,
            width_pt: w,
            footnote_id: None,
        });
    }
    Some(pos)
}

/// Shapes a contiguous RTL Arabic run spanning words and spaces in a single OpenType call
/// so inter-word GPOS `kern` pairs with spaces (such as calligraphic initial Kaf overhanging
/// a preceding space in Traditional Arabic) are preserved, then slices the shaped glyphs
/// back into logical `AtomicToken::Word` and `AtomicToken::Spaces` items.
fn try_push_kerned_arabic_span(
    rest: &str,
    style: &ResolvedRunStyle,
    bidi_level: u8,
    pool: &mut FontPool,
    out: &mut Vec<AtomicToken>,
) -> Option<usize> {
    if style.small_caps {
        return None;
    }
    let mut bounds: Vec<(usize, usize, bool)> = Vec::new();
    let mut pos = 0usize;
    let mut has_arabic = false;
    while pos < rest.len() {
        let sub = &rest[pos..];
        let ch = sub.chars().next()?;
        if ch == '\n'
            || ch == '\r'
            || ch == '\t'
            || ch == '\u{3000}'
            || is_breakable_cjk(ch)
            || is_cjk_no_end_punct(ch)
        {
            break;
        }
        if is_breakable_space(ch) {
            let mut len = ch.len_utf8();
            for nc in sub[len..].chars() {
                if is_breakable_space(nc) {
                    len += nc.len_utf8();
                } else {
                    break;
                }
            }
            bounds.push((pos, pos + len, true));
            pos += len;
        } else {
            let mut len = 0usize;
            for nc in sub.chars() {
                if nc == '\n'
                    || nc == '\r'
                    || nc == '\t'
                    || nc == '\u{3000}'
                    || is_breakable_space(nc)
                    || (len > 0 && (is_breakable_cjk(nc) || is_cjk_no_end_punct(nc)))
                {
                    break;
                }
                if matches!(
                    nc as u32,
                    0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF
                ) {
                    has_arabic = true;
                }
                len += nc.len_utf8();
                if matches!(nc, '-' | '\u{2010}' | '\u{2013}' | '\u{2014}' | '\u{200B}' | '\u{00AD}')
                    && len < sub.len()
                {
                    let next_is_closing = sub[len..]
                        .chars()
                        .next()
                        .is_some_and(|c2| {
                            matches!(
                                c2,
                                ')' | ']' | '}' | ',' | '.' | ';' | ':' | '!' | '?' | '"' | '\''
                                    | '\u{201D}' | '\u{2019}' | '\u{00BB}'
                            ) || is_cjk_no_start_punct(c2)
                        });
                    if !next_is_closing {
                        break;
                    }
                }
            }
            if len == 0 {
                break;
            }
            bounds.push((pos, pos + len, false));
            pos += len;
        }
    }
    if !has_arabic || bounds.len() < 2 {
        return None;
    }

    let span_str = &rest[..pos];
    let whole_segs = shape_text_run(pool, span_str, style, true);
    if whole_segs.is_empty() {
        return None;
    }

    // For `rtl == true`, `shape_text_run` reverses multi-face pieces into visual left-to-right
    // order, so segment texts tile `span_str` from end back to start.
    let mut seg_bases: Vec<usize> = Vec::with_capacity(whole_segs.len());
    let mut seg_cursor = pos;
    for seg in &whole_segs {
        if seg.text.len() > seg_cursor || !span_str[..seg_cursor].ends_with(&seg.text) {
            return None;
        }
        seg_cursor -= seg.text.len();
        seg_bases.push(seg_cursor);
    }
    if seg_cursor != 0 {
        return None;
    }

    let mut per_tok: Vec<Vec<ShapedSegment>> = vec![Vec::new(); bounds.len()];
    for (si, seg) in whole_segs.iter().enumerate() {
        let seg_base = seg_bases[si];
        for g in &seg.glyphs {
            let abs_s = seg_base + g.text_range.start;
            let abs_e = seg_base + g.text_range.end;
            let ti = bounds.partition_point(|&(_, hi, _)| hi <= abs_s);
            if ti >= bounds.len() || abs_s < bounds[ti].0 || abs_e > bounds[ti].1 {
                return None;
            }
            let (b0, _, _) = bounds[ti];
            let local_g = PositionedGlyph {
                glyph_id: g.glyph_id,
                x_advance_em: g.x_advance_em,
                x_offset_em: g.x_offset_em,
                y_offset_em: g.y_offset_em,
                text_range: (abs_s - b0)..(abs_e - b0),
                is_space: g.is_space,
            };
            let g_w = local_g.x_advance_em * seg.render_size_pt;
            let append_same = per_tok[ti].last().is_some_and(|prev| {
                prev.face == seg.face && prev.is_fallback_face == seg.is_fallback_face
            });
            if append_same {
                let prev = per_tok[ti].last_mut().unwrap();
                prev.glyphs.push(local_g);
                prev.width_pt += g_w;
            } else {
                let ns = ShapedSegment {
                    leader_pitch_pt: None,
                    face: seg.face,
                    text: String::new(),
                    render_size_pt: seg.render_size_pt,
                    baseline_shift_pt: seg.baseline_shift_pt,
                    rtl: seg.rtl,
                    style: seg.style.clone(),
                    glyphs: vec![local_g],
                    width_pt: g_w,
                    face_win_ascent_ratio: seg.face_win_ascent_ratio,
                    face_win_descent_ratio: seg.face_win_descent_ratio,
                    face_word_single_ratio: seg.face_word_single_ratio,
                    face_ext_leading_ratio: seg.face_ext_leading_ratio,
                    face_east_asian_family: seg.face_east_asian_family,
                    is_fallback_face: seg.is_fallback_face,
                    border: seg.border,
                };
                per_tok[ti].push(ns);
            }
        }
    }

    for (ti, mut norm_segs) in per_tok.into_iter().enumerate() {
        let (b0, b1, is_sp) = bounds[ti];
        let tok_str = &span_str[b0..b1];
        for seg in &mut norm_segs {
            let seg_lo = seg.glyphs.iter().map(|g| g.text_range.start).min().unwrap_or(0);
            let seg_hi = seg.glyphs.iter().map(|g| g.text_range.end).max().unwrap_or(seg_lo);
            seg.text = tok_str.get(seg_lo..seg_hi).unwrap_or("").to_string();
            for g in &mut seg.glyphs {
                g.text_range = (g.text_range.start - seg_lo)..(g.text_range.end - seg_lo);
            }
        }
        if is_sp {
            if norm_segs.is_empty() {
                norm_segs = shape_text_run(pool, tok_str, style, true);
            }
            let w: f64 = norm_segs.iter().map(|s| s.width_pt).sum();
            let sc = tok_str.chars().count();
            let shrinkable_count = tok_str.chars().filter(|&c| c != '\u{3000}').count();
            let shrinkable_w_pt = if shrinkable_count == sc {
                w
            } else if shrinkable_count == 0 {
                0.0
            } else {
                norm_segs
                    .iter()
                    .filter(|s| !s.text.contains('\u{3000}'))
                    .map(|s| s.width_pt)
                    .sum()
            };
            out.push(AtomicToken::Spaces {
                rtl: true,
                bidi_level,
                segments: norm_segs,
                width_pt: w,
                space_count: sc,
                shrinkable_count,
                shrinkable_w_pt,
                is_ideographic: false,
            });
        } else {
            let w: f64 = norm_segs.iter().map(|s| s.width_pt).sum();
            out.push(AtomicToken::Word {
                raw_text: tok_str.to_string(),
                style: style.clone(),
                rtl: true,
                bidi_level,
                segments: norm_segs,
                width_pt: w,
                footnote_id: None,
            });
        }
    }
    Some(pos)
}

fn push_word_token(
    word_str: &str,
    style: &ResolvedRunStyle,
    rtl: bool,
    bidi_level: u8,
    char_delta_pt: f64,
    pool: &mut FontPool,
    out: &mut Vec<AtomicToken>,
) {
    let eff_style;
    let use_style = if char_delta_pt.abs() > 1e-4 && word_str.chars().any(is_east_asian_scalar) {
        eff_style = ResolvedRunStyle {
            tracking_pt: style.tracking_pt + char_delta_pt,
            ..style.clone()
        };
        &eff_style
    } else {
        style
    };
    let segs = shape_text_run(pool, word_str, use_style, rtl);
    let w: f64 = segs.iter().map(|s| s.width_pt).sum();
    out.push(AtomicToken::Word {
        raw_text: word_str.to_string(),
        style: use_style.clone(),
        rtl,
        bidi_level,
        segments: segs,
        width_pt: w,
        footnote_id: None,
    });
}

fn try_hyphenate_word(
    raw_text: &str,
    style: &ResolvedRunStyle,
    rtl: bool,
    budget_pt: f64,
    pool: &mut FontPool,
) -> Option<(AtomicToken, AtomicToken)> {
    if rtl {
        return None;
    }
    if raw_text.contains('\u{00AD}') {
        let mut best_split: Option<(AtomicToken, usize)> = None;
        for (idx, ch) in raw_text.char_indices() {
            if ch == '\u{00AD}' && idx > 0 {
                let prefix_clean: String = raw_text[..idx]
                    .chars()
                    .filter(|&c| c != '\u{00AD}')
                    .chain(std::iter::once('-'))
                    .collect();
                let segs = shape_text_run(pool, &prefix_clean, style, false);
                let w: f64 = segs.iter().map(|s| s.width_pt).sum();
                if w <= budget_pt {
                    best_split = Some((
                        AtomicToken::Word {
                            raw_text: prefix_clean,
                            style: style.clone(),
                            rtl: false,
                            bidi_level: 0,
                            segments: segs,
                            width_pt: w,
                            footnote_id: None,
                        },
                        idx + ch.len_utf8(),
                    ));
                } else {
                    break;
                }
            }
        }
        if let Some((pref_tok, rem_byte)) = best_split {
            let rem_str = &raw_text[rem_byte..];
            if !rem_str.is_empty() {
                let rem_segs = shape_text_run(pool, rem_str, style, false);
                let rem_w: f64 = rem_segs.iter().map(|s| s.width_pt).sum();
                return Some((
                    pref_tok,
                    AtomicToken::Word {
                        raw_text: rem_str.to_string(),
                        style: style.clone(),
                        rtl: false,
                        bidi_level: 0,
                        segments: rem_segs,
                        width_pt: rem_w,
                        footnote_id: None,
                    },
                ));
            }
        }
    }

    let lead_bytes = raw_text
        .char_indices()
        .find(|&(_, c)| c.is_alphabetic())
        .map(|(i, _)| i)?;
    let trail_start = raw_text
        .char_indices()
        .rev()
        .find(|&(_, c)| c.is_alphabetic())
        .map(|(i, c)| i + c.len_utf8())?;
    if trail_start <= lead_bytes {
        return None;
    }
    let core = &raw_text[lead_bytes..trail_start];
    if !core.chars().all(char::is_alphabetic) {
        return None;
    }
    let total_letters = core.chars().count();
    if total_letters <= 4 {
        return None;
    }

    let lang = detect_hypher_lang(core, style.lang.as_deref())?;
    let syllables: Vec<&str> = hypher::hyphenate(core, lang).collect();
    if syllables.len() < 2 {
        return None;
    }

    let mut acc_bytes = lead_bytes;
    let mut acc_letters = 0usize;
    let mut best: Option<(AtomicToken, usize)> = None;

    for syl in &syllables[..syllables.len() - 1] {
        acc_bytes += syl.len();
        acc_letters += syl.chars().count();
        let rem_letters = total_letters - acc_letters;
        if acc_letters < 2 || rem_letters < 2 {
            continue;
        }
        let mut cand = String::with_capacity(acc_bytes + 2);
        cand.push_str(&raw_text[..acc_bytes]);
        cand.push('-');
        let segs = shape_text_run(pool, &cand, style, false);
        let w: f64 = segs.iter().map(|s| s.width_pt).sum();
        if w <= budget_pt {
            best = Some((
                AtomicToken::Word {
                    raw_text: cand,
                    style: style.clone(),
                    rtl: false,
                    bidi_level: 0,
                    segments: segs,
                    width_pt: w,
                    footnote_id: None,
                },
                acc_bytes,
            ));
        } else {
            break;
        }
    }

    let (pref_tok, split_at) = best?;
    let rem_str = &raw_text[split_at..];
    let rem_segs = shape_text_run(pool, rem_str, style, false);
    let rem_w: f64 = rem_segs.iter().map(|s| s.width_pt).sum();
    Some((
        pref_tok,
        AtomicToken::Word {
            raw_text: rem_str.to_string(),
            style: style.clone(),
            rtl: false,
            bidi_level: 0,
            segments: rem_segs,
            width_pt: rem_w,
            footnote_id: None,
        },
    ))
}

fn emergency_split_word(
    raw_text: &str,
    style: &ResolvedRunStyle,
    rtl: bool,
    bidi_level: u8,
    budget_pt: f64,
    require_fit: bool,
    pool: &mut FontPool,
) -> Option<(AtomicToken, AtomicToken)> {
    let boundaries = cluster_boundaries(raw_text);
    if boundaries.len() <= 2 {
        return None;
    }

    let mut lo = 1usize;
    let mut hi = boundaries.len() - 2;
    let mut best_k = if require_fit { 0usize } else { 1usize };
    while lo <= hi {
        let mid = (lo + hi) / 2;
        let sub = &raw_text[..boundaries[mid]];
        let segs = shape_text_run(pool, sub, style, rtl);
        let w: f64 = segs.iter().map(|s| s.width_pt).sum();
        if w <= budget_pt + 1e-3 {
            best_k = mid;
            lo = mid + 1;
        } else if mid == 1 {
            break;
        } else {
            hi = mid - 1;
        }
    }

    if best_k == 0 {
        return None;
    }
    let split_byte = boundaries[best_k];
    let pref_str = &raw_text[..split_byte];
    let rem_str = &raw_text[split_byte..];
    if pref_str.is_empty() || rem_str.is_empty() {
        return None;
    }
    let pref_segs = shape_text_run(pool, pref_str, style, rtl);
    let pref_w: f64 = pref_segs.iter().map(|s| s.width_pt).sum();
    let rem_segs = shape_text_run(pool, rem_str, style, rtl);
    let rem_w: f64 = rem_segs.iter().map(|s| s.width_pt).sum();
    Some((
        AtomicToken::Word {
            raw_text: pref_str.to_string(),
            style: style.clone(),
            rtl,
            bidi_level,
            segments: pref_segs,
            width_pt: pref_w,
            footnote_id: None,
        },
        AtomicToken::Word {
            raw_text: rem_str.to_string(),
            style: style.clone(),
            rtl,
            bidi_level,
            segments: rem_segs,
            width_pt: rem_w,
            footnote_id: None,
        },
    ))
}

fn detect_hypher_lang(word: &str, lang_hint: Option<&str>) -> Option<hypher::Lang> {
    if word.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c)) {
        if let Some(h) = lang_hint {
            let primary = h.split(['-', '_']).next().unwrap_or("");
            if primary.eq_ignore_ascii_case("uk") {
                return hypher::Lang::from_iso(*b"uk");
            }
            if primary.eq_ignore_ascii_case("bg") {
                return hypher::Lang::from_iso(*b"bg");
            }
        }
        return hypher::Lang::from_iso(*b"ru");
    }
    if let Some(h) = lang_hint {
        let primary = h.split(['-', '_']).next().unwrap_or("").to_ascii_lowercase();
        if let Ok(iso) = <[u8; 2]>::try_from(primary.as_bytes()) {
            if let Some(l) = hypher::Lang::from_iso(iso) {
                return Some(l);
            }
        }
    }
    hypher::Lang::from_iso(*b"en")
}

fn tab_right_limit(para: &ParagraphIR, explicit: bool, width: f64, edge: f64) -> f64 {
    if explicit && !para.bidi && edge + 0.5 >= width - effective_right_indent_pt(para, width) {
        width.max(edge)
    } else {
        edge
    }
}

fn resolve_list_tab_x(
    after_marker_x: f64,
    ind_left_pt: f64,
    ind_first_line_pt: f64,
    skip_hanging_tab: bool,
    tabs: &[TabStopIR],
    default_tab_pt: f64,
) -> f64 {
    // ECMA-376 §17.3.1.38: a paragraph's hanging indent (`ind_first_line_pt < 0`) establishes
    // an implicit numbering tab stop at `ind_left_pt` (unless suppressed by compat settings or
    // `<w:tab w:val="clear"/>` at `ind_left_pt`), competing with explicit left/num tab stops.
    let explicit_next = tabs
        .iter()
        .find(|t| t.align == TabAlignKind::Left && t.pos_pt > after_marker_x + 0.01)
        .map(|t| t.pos_pt);
    let hanging_next = (!skip_hanging_tab && ind_first_line_pt < -0.01)
        .then(|| {
            if ind_left_pt > after_marker_x + 0.01 {
                Some(ind_left_pt)
            } else if tabs.iter().any(|t| t.is_num_tab && t.pos_pt <= 0.01)
                && (after_marker_x - ind_left_pt).abs() <= 0.6
            {
                Some(ind_left_pt.max(after_marker_x))
            } else {
                None
            }
        })
        .flatten();
    match (explicit_next, hanging_next) {
        (Some(ex), Some(hg)) => ex.min(hg),
        (Some(ex), None) => ex,
        (None, Some(hg)) => hg,
        (None, None) => next_default_tab(after_marker_x, default_tab_pt),
    }
}

fn resolve_tab_stop(
    cur_x: f64,
    ind_left_pt: f64,
    ind_first_line_pt: f64,
    skip_hanging_tab: bool,
    tabs: &[TabStopIR],
    default_tab_pt: f64,
) -> TabStopIR {
    // ECMA-376 §17.3.1.38: a hanging indent (`ind_first_line_pt < 0`) establishes an implicit
    // left tab stop at `ind_left_pt` that competes with explicit tab stops and default stops.
    let implicit_hang = (!skip_hanging_tab && ind_first_line_pt < -0.5 && ind_left_pt > cur_x + 0.5)
        .then_some(TabStopIR {
            pos_pt: ind_left_pt,
            align: TabAlignKind::Left,
            leader: TabLeaderKind::None,
            is_num_tab: false,
        });
    let explicit_next = tabs.iter().copied().find(|t| t.pos_pt > cur_x + 0.05);
    match (explicit_next, implicit_hang) {
        (Some(ex), Some(imp)) => {
            if imp.pos_pt < ex.pos_pt {
                imp
            } else {
                ex
            }
        }
        (Some(ex), None) => ex,
        (None, Some(imp)) => imp,
        (None, None) => TabStopIR {
            pos_pt: next_default_tab(cur_x, default_tab_pt),
            align: TabAlignKind::Left,
            leader: TabLeaderKind::None,
            is_num_tab: false,
        },
    }
}

fn next_default_tab(cur_x: f64, default_tab_pt: f64) -> f64 {
    let step = default_tab_pt.max(6.0);
    let n = ((cur_x + 0.5) / step).floor() + 1.0;
    (n * step).max(cur_x + 2.0)
}

/// Standard Unicode UAX #9 Rule L2 visual reordering over resolved embedding levels.
fn visual_reorder_tokens(tokens: &[AtomicToken], para_bidi: bool) -> Vec<AtomicToken> {
    if tokens.len() <= 1 {
        return tokens.to_vec();
    }
    let base_level = u8::from(para_bidi);
    let mut out = tokens.to_vec();
    let mut levels: Vec<u8> = out.iter().map(|t| t.bidi_level(base_level)).collect();

    let mut max_lvl = 0u8;
    let mut min_odd = u8::MAX;
    for &lvl in &levels {
        if lvl > max_lvl {
            max_lvl = lvl;
        }
        if lvl % 2 == 1 && lvl < min_odd {
            min_odd = lvl;
        }
    }
    if min_odd > max_lvl {
        return out;
    }

    for target in (min_odd..=max_lvl).rev() {
        let mut i = 0usize;
        while i < levels.len() {
            if levels[i] >= target {
                let mut j = i + 1;
                while j < levels.len() && levels[j] >= target {
                    j += 1;
                }
                out[i..j].reverse();
                levels[i..j].reverse();
                i = j;
            } else {
                i += 1;
            }
        }
    }
    out
}

fn trim_trailing_line_spaces(
    line_tokens: &mut Vec<AtomicToken>,
    line_avail_w: f64,
    acc_w: f64,
    align: ParaAlign,
    is_last_line: bool,
    mut trimmed_out: Option<&mut Vec<AtomicToken>>,
) {
    let trim_all_ideographic = !is_last_line
        && matches!(
            align,
            ParaAlign::Justify | ParaAlign::Distribute | ParaAlign::Right | ParaAlign::Center
        );
    let has_tabs = line_tokens
        .iter()
        .any(|t| matches!(t, AtomicToken::Tab { .. } | AtomicToken::PositionalTab { .. }));
    let mut cur_w = if has_tabs {
        acc_w
    } else {
        line_tokens.iter().map(AtomicToken::natural_width).sum()
    };
    while let Some(AtomicToken::Spaces {
        is_ideographic,
        width_pt,
        ..
    }) = line_tokens.last()
    {
        let should_trim = if !*is_ideographic || trim_all_ideographic {
            true
        } else {
            cur_w > line_avail_w + 1e-3
        };
        if !should_trim {
            break;
        }
        cur_w = (cur_w - *width_pt).max(0.0);
        if let Some(sp) = line_tokens.pop() {
            if let Some(out) = trimmed_out.as_deref_mut() {
                out.push(sp);
            }
        }
    }
}

fn is_breakable_space(ch: char) -> bool {
    matches!(ch, ' ' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{205F}')
}

fn is_indic_virama_or_joiner(ch: char) -> bool {
    matches!(
        ch as u32,
        0x094D // Devanagari virama
            | 0x09CD // Bengali virama
            | 0x0A4D // Gurmukhi virama
            | 0x0ACD // Gujarati virama
            | 0x0B4D // Oriya virama
            | 0x0BCD // Tamil virama
            | 0x0C4D // Telugu virama
            | 0x0CCD // Kannada virama
            | 0x0D4D // Malayalam virama
            | 0x0DCA // Sinhala al-lakuna
            | 0x1039 // Myanmar virama
            | 0x17D2 // Khmer coeng
            | 0x200D // ZWJ
    )
}

fn is_sea_preposed_vowel(ch: char) -> bool {
    matches!(ch as u32, 0x0E40..=0x0E44 | 0x0EC0..=0x0EC4)
}

/// Returns cluster-safe byte boundaries (`[0, ..., s.len()]`) that never split inside
/// Unicode combining sequences, Indic akshara conjuncts (virama + consonant), Khmer coeng
/// subscripts, Myanmar virama/medial stacks, Tibetan clusters, or Thai/Lao preposed-vowel clusters.
pub(crate) fn cluster_boundaries(s: &str) -> Vec<usize> {
    let mut out = Vec::with_capacity(s.len().min(64) + 2);
    out.push(0);
    let mut prev: Option<char> = None;
    for (idx, ch) in s.char_indices() {
        if let Some(p) = prev {
            let keep_joined = super::shaper::is_combining_mark(ch)
                || matches!(ch, '\u{200C}' | '\u{200D}' | '\u{0F0B}')
                || is_indic_virama_or_joiner(p)
                || is_sea_preposed_vowel(p)
                || (is_thai_char(p) && is_thai_lao_following_vowel_or_mark(ch));
            if !keep_joined {
                out.push(idx);
            }
        }
        prev = Some(ch);
    }
    out.push(s.len());
    out
}

fn is_tibetan_char(ch: char) -> bool {
    matches!(ch as u32, 0x0F00..=0x0FFF)
}

fn next_tibetan_syllable_end(rest: &str) -> usize {
    let mut len = 0usize;
    let mut saw_break_mark = false;
    for ch in rest.chars() {
        if !is_tibetan_char(ch) {
            break;
        }
        if saw_break_mark && !matches!(ch, '\u{0F0B}' | '\u{0F0C}' | '\u{0F0D}' | '\u{0F0E}' | '\u{0F14}') {
            break;
        }
        len += ch.len_utf8();
        if matches!(ch, '\u{0F0B}' | '\u{0F0D}' | '\u{0F0E}' | '\u{0F14}') {
            saw_break_mark = true;
        }
    }
    len
}

#[inline]
fn is_thai_char(ch: char) -> bool {
    matches!(ch as u32, 0x0E00..=0x0E7F)
}

fn is_sea_syllable_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0E00..=0x0E7F // Thai
            | 0x0E80..=0x0EFF // Lao
            | 0x1000..=0x109F // Myanmar
            | 0x1780..=0x17FF // Khmer
            | 0xAA60..=0xAA7F // Myanmar Ext-A
    )
}

fn is_thai_lao_following_vowel_or_mark(ch: char) -> bool {
    super::shaper::is_combining_mark(ch)
        || matches!(
            ch as u32,
            0x0E30 | 0x0E32 | 0x0E33 | 0x0E45 | 0x0E46 | 0x0E2F
                | 0x0EB0 | 0x0EB2 | 0x0EB3 | 0x0EC6 | 0x0EAF
        )
}

fn is_khmer_myanmar_attached(ch: char) -> bool {
    super::shaper::is_combining_mark(ch)
        || matches!(
            ch as u32,
            0x1039 | 0x103A | 0x17D2 | 0x17D7 | 0x17DC | 0x200C | 0x200D
        )
}

/// Segments one orthographic syllable/cluster from a spaceless SEA script run
/// (Thai, Lao, Khmer, Myanmar) while keeping preposed vowels, tone marks, dependent
/// vowels, coeng subscripts, and virama conjuncts strictly unbroken.
pub(crate) fn next_sea_syllable_end(rest: &str) -> usize {
    let mut chars = rest.char_indices().peekable();
    let Some((_, first)) = chars.next() else {
        return 0;
    };
    let mut len = first.len_utf8();
    let mut prev = first;

    // Leading preposed vowel (Thai/Lao เ แ โ ใ ไ / ເ ແ ໂ ໃ ໄ) binds to the following base consonant.
    if is_sea_preposed_vowel(first) {
        if let Some(&(_, next_ch)) = chars.peek() {
            if is_sea_syllable_char(next_ch) && !is_sea_preposed_vowel(next_ch) {
                chars.next();
                len += next_ch.len_utf8();
                prev = next_ch;
            }
        }
    }

    // Consume combining marks, dependent vowels, coeng/virama + subjoined consonant stacks.
    while let Some(&(_, ch)) = chars.peek() {
        if !is_sea_syllable_char(ch) && !super::shaper::is_combining_mark(ch) && !matches!(ch, '\u{200C}' | '\u{200D}') {
            break;
        }
        if is_indic_virama_or_joiner(prev) {
            // Subjoined/conjunct consonant after coeng/virama stays in the same syllable.
            chars.next();
            len += ch.len_utf8();
            prev = ch;
            continue;
        }
        if is_thai_lao_following_vowel_or_mark(ch) || is_khmer_myanmar_attached(ch) {
            chars.next();
            len += ch.len_utf8();
            prev = ch;
            continue;
        }
        break;
    }
    len
}

/// Evenly distributes extra horizontal space across cluster boundaries in `items` for
/// `w:jc="distribute"` (single-token runs) and `w:jc="thaiDistribute"`, keeping combining
/// marks attached to their base glyphs.
fn distribute_line_clusters(items: &mut [(f64, PlacedInline)], text_start_x: f64, avail_w: f64) {
    let mut total_w = 0.0f64;
    let mut adv_slots = 0usize;
    for (_, it) in items.iter() {
        if let PlacedInline::Text(seg) = it {
            total_w += seg.width_pt;
            adv_slots += seg.glyphs.iter().filter(|g| g.x_advance_em > 1e-4).count();
        }
    }
    if adv_slots <= 1 || avail_w <= total_w + 0.5 {
        return;
    }
    let gap_pt = (avail_w - total_w) / (adv_slots - 1) as f64;
    let mut seen = 0usize;
    let mut cur_x = text_start_x;
    for (x, it) in items.iter_mut() {
        *x = cur_x;
        if let PlacedInline::Text(seg) = it {
            let sz = seg.render_size_pt.max(0.5);
            let gap_em = gap_pt / sz;
            let mut seg_w = 0.0f64;
            for g in &mut seg.glyphs {
                if g.x_advance_em > 1e-4 {
                    seen += 1;
                    if seen < adv_slots {
                        g.x_advance_em += gap_em;
                    }
                }
                seg_w += g.x_advance_em * sz;
            }
            seg.width_pt = seg_w;
            cur_x += seg_w;
        }
    }
}

fn is_strong_rtl_char(ch: char) -> bool {
    matches!(
        unicode_bidi::bidi_class(ch),
        unicode_bidi::BidiClass::R | unicode_bidi::BidiClass::AL | unicode_bidi::BidiClass::AN
    )
}

fn is_east_asian_scalar(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x11FF
            | 0x203B
            | 0x2460..=0x24FF
            | 0x2E80..=0x9FFF
            | 0xAC00..=0xD7FF
            | 0xF900..=0xFAFF
            | 0xFF01..=0xFF9F
            | 0x20000..=0x323AF
    )
}

fn is_breakable_cjk(ch: char) -> bool {
    is_breakable_cjk_char(ch, true)
}

fn is_breakable_cjk_char(ch: char, kinsoku: bool) -> bool {
    let in_cjk = matches!(
        ch as u32,
        0x3001..=0x303F
            | 0x3040..=0x30FF
            | 0x3400..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF01..=0xFF65
            | 0x20000..=0x2FA1F
    );
    if !kinsoku {
        return in_cjk;
    }
    matches!(
        ch as u32,
        0x3040..=0x30FF
            | 0x3400..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF10..=0xFF19
            | 0xFF21..=0xFF3A
            | 0xFF41..=0xFF5A
            | 0x20000..=0x2FA1F
    ) && !is_cjk_no_start_punct(ch)
        && !is_cjk_no_end_punct(ch)
}

fn is_cjk_no_start_punct(ch: char) -> bool {
    matches!(
        ch,
        '，' | '。' | '．' | '、' | '：' | '；' | '？' | '！' | '”' | '’' | '）' | '】' | '》'
            | '」' | '』' | '〕' | '〉' | '］' | '｝' | 'ー' | '々' | '・' | '…' | '—' | '～'
            | '·' | 'ぁ' | 'ぃ' | 'ぅ' | 'ぇ' | 'ぉ' | 'っ' | 'ゃ' | 'ゅ' | 'ょ' | 'ゎ'
            | 'ァ' | 'ィ' | 'ゥ' | 'ェ' | 'ォ' | 'ッ' | 'ャ' | 'ュ' | 'ョ' | 'ヮ' | 'ヶ' | 'ヵ'
            | 'ゝ' | 'ゞ' | 'ヽ' | 'ヾ' | '〻' | '〜' | '‼' | '⁇' | '⁈' | '⁉'
            | '°' | '′' | '″' | '℃' | '‰' | '％' | '〗' | '〙' | '〛' | '〞' | '〟' | '｠'
    )
}

fn is_cjk_no_end_punct(ch: char) -> bool {
    matches!(
        ch,
        '（' | '【' | '《' | '「' | '『' | '“' | '‘' | '〔' | '〈' | '［' | '｛' | '￥' | '＄'
            | '〖' | '〘' | '〚' | '〝' | '｟' | '￡' | '￠'
    )
}

fn is_cjk_closing_bracket_punct(ch: char) -> bool {
    matches!(
        ch,
        '）' | '】' | '」' | '』' | '》' | '〉' | '〕' | '｝' | '］'
    )
}

fn allows_legacy_ascii_overhang(para: &ParagraphIR, settings: &WordLayoutSettings) -> bool {
    para.align == ParaAlign::Justify
        && settings.use_fe_layout
        && settings.compatibility_mode <= 12
        && para.overflow_punct
        && !para.bidi
        && para.ind_right_pt >= -2.0
}

fn ascii_overflow_punct_tail_width(tok: &AtomicToken) -> Option<f64> {
    let AtomicToken::Word {
        raw_text,
        segments,
        style,
        rtl,
        ..
    } = tok
    else {
        return None;
    };
    if *rtl {
        return None;
    }
    let last_ch = raw_text.chars().last()?;
    if !matches!(last_ch, '.' | ',') {
        return None;
    }
    let last_seg = segments.last()?;
    let last_glyph = last_seg.glyphs.last()?;
    let adv_pt = last_glyph.x_advance_em * style.render_size_pt();
    (adv_pt > 0.0).then_some(adv_pt)
}

fn cjk_overflow_punct_tail_width(tok: &AtomicToken) -> Option<f64> {
    let AtomicToken::Word {
        raw_text,
        segments,
        style,
        ..
    } = tok
    else {
        return None;
    };
    let last_ch = raw_text.chars().last()?;
    if !matches!(
        last_ch,
        '。' | '、' | '，' | '．' | '；' | '：' | '！' | '？' | '）' | '】' | '」' | '』' | '》' | '〉' | '〕' | '｝' | '］'
    ) {
        return None;
    }
    let last_seg = segments.last()?;
    let last_glyph = last_seg.glyphs.last()?;
    let adv_pt = last_glyph.x_advance_em * style.render_size_pt();
    (adv_pt > 0.0).then_some(adv_pt)
}

/// Under JIS X 4051 / MS Word Far East Line Services, an adjacent closing CJK punctuation pair
/// (such as `）】` or `）。`) at the right margin compresses the first mark's trailing half-em
/// bearing even under `doNotCompress` so the second mark can hang via `<w:overflowPunct>`.
fn try_cjk_closing_pair_overflow(
    first_tok: &AtomicToken,
    second_tok: &AtomicToken,
    acc_w: f64,
    line_avail_w: f64,
    is_para_end: bool,
) -> Option<(AtomicToken, AtomicToken)> {
    let AtomicToken::Word {
        raw_text: t1,
        segments: s1,
        width_pt: w1,
        style: st1,
        ..
    } = first_tok
    else {
        return None;
    };
    let AtomicToken::Word {
        raw_text: t2,
        width_pt: w2,
        ..
    } = second_tok
    else {
        return None;
    };
    let ch1 = t1.chars().last()?;
    if !is_cjk_closing_bracket_punct(ch1) {
        return None;
    }
    if t2.chars().count() != 1 {
        return None;
    }
    let punct_w2 = cjk_overflow_punct_tail_width(second_tok)?;
    let last_seg = s1.last()?;
    let last_glyph = last_seg.glyphs.last()?;
    if last_glyph.x_advance_em < 0.85 {
        return None;
    }
    let shrink_em = 0.5 * last_glyph.x_advance_em.min(1.0);
    let shrink_pt = shrink_em * st1.render_size_pt();
    let w1_shrunk = (*w1 - shrink_pt).max(0.0);
    let max_hang = if is_para_end { punct_w2 } else { punct_w2 * 0.55 };
    // The base text preceding the closing pair must fit within the line width, while the
    // compressed closing pair itself (`0.5em + 0.5em` visible ink width) may hang up to one
    // punctuation em past the right margin (including under `adjustRightInd`).
    if acc_w + (*w1 - last_glyph.x_advance_em * st1.render_size_pt()).max(0.0) > line_avail_w + 0.25 {
        return None;
    }
    if (acc_w + w1_shrunk + (*w2 - punct_w2 * 0.5).max(0.0) - line_avail_w) > max_hang + 0.1 {
        return None;
    }
    let mut shrunk = first_tok.clone();
    if let AtomicToken::Word {
        segments, width_pt, ..
    } = &mut shrunk
    {
        if let Some(seg) = segments.last_mut() {
            if let Some(g) = seg.glyphs.last_mut() {
                g.x_advance_em = (g.x_advance_em - shrink_em).max(0.2);
                seg.width_pt = (seg.width_pt - shrink_pt).max(0.0);
                *width_pt = (*width_pt - shrink_pt).max(0.0);
            }
        }
    }
    Some((shrunk, second_tok.clone()))
}

/// Handles a single kinsoku-bound token ending with two closing CJK punctuation marks (such as
/// `"由）】"`): compresses the penultimate closing mark's trailing half-em bearing even under
/// `doNotCompress` so the base glyph fits inside `line_avail_w` and the compressed closing pair
/// hangs within `<w:overflowPunct>` allowance.
fn try_cjk_intra_token_closing_pair_overflow(
    tok: &AtomicToken,
    acc_w: f64,
    line_avail_w: f64,
    is_para_end: bool,
) -> Option<AtomicToken> {
    let AtomicToken::Word {
        raw_text,
        segments,
        width_pt,
        ..
    } = tok
    else {
        return None;
    };
    let mut chars_rev = raw_text.chars().rev();
    let ch2 = chars_rev.next()?;
    let ch1 = chars_rev.next()?;
    if !is_cjk_closing_bracket_punct(ch1)
        || !matches!(
            ch2,
            '。' | '、' | '，' | '．' | '！' | '？' | '）' | '】' | '」' | '』' | '》' | '〉' | '〕' | '｝' | '］'
        )
    {
        return None;
    }
    // Locate the last two positioned glyphs across the trailing segments.
    let mut last_two: [(usize, usize); 2] = [(0, 0); 2];
    let mut found = 0usize;
    'outer: for (si, seg) in segments.iter().enumerate().rev() {
        for gi in (0..seg.glyphs.len()).rev() {
            last_two[found] = (si, gi);
            found += 1;
            if found == 2 {
                break 'outer;
            }
        }
    }
    if found < 2 {
        return None;
    }
    let (s2, g2) = last_two[0];
    let (s1, g1) = last_two[1];
    let g1_adv_em = segments[s1].glyphs[g1].x_advance_em;
    let g2_adv_em = segments[s2].glyphs[g2].x_advance_em;
    if g1_adv_em < 0.85 || g2_adv_em <= 0.0 {
        return None;
    }
    let rsz1 = segments[s1].render_size_pt;
    let rsz2 = segments[s2].render_size_pt;
    let w1_pt = g1_adv_em * rsz1;
    let w2_pt = g2_adv_em * rsz2;
    let base_w = (*width_pt - w1_pt - w2_pt).max(0.0);
    if acc_w + base_w > line_avail_w + 0.25 {
        return None;
    }
    let shrink_em = 0.5 * g1_adv_em.min(1.0);
    let shrink_pt = shrink_em * rsz1;
    let w1_shrunk = (w1_pt - shrink_pt).max(0.0);
    let max_hang = if is_para_end { w2_pt } else { w2_pt * 0.55 };
    if (acc_w + base_w + w1_shrunk + w2_pt * 0.5 - line_avail_w) > max_hang + 0.1 {
        return None;
    }
    let mut shrunk = tok.clone();
    if let AtomicToken::Word {
        segments, width_pt, ..
    } = &mut shrunk
    {
        segments[s1].glyphs[g1].x_advance_em = (g1_adv_em - shrink_em).max(0.2);
        segments[s1].width_pt = (segments[s1].width_pt - shrink_pt).max(0.0);
        *width_pt = (*width_pt - shrink_pt).max(0.0);
    }
    Some(shrunk)
}

fn starts_with_cjk_no_start_punct_token(tok: &AtomicToken) -> bool {
    let AtomicToken::Word { raw_text, .. } = tok else {
        return false;
    };
    raw_text.chars().next().is_some_and(is_cjk_no_start_punct)
}

fn is_breakable_after_char(ch: char) -> bool {
    matches!(ch, '-' | '\u{2010}' | '\u{2013}' | '\u{2014}' | '\u{00AD}' | '/' | '\u{200B}')
}

fn is_cjk_justify_boundary(prev: &AtomicToken, next: &AtomicToken) -> bool {
    match (prev, next) {
        (AtomicToken::Word { raw_text: pt, .. }, AtomicToken::Word { raw_text: nt, .. }) => {
            let Some(last_ch) = pt.chars().last() else {
                return false;
            };
            let Some(first_ch) = nt.chars().next() else {
                return false;
            };
            is_east_asian_scalar(last_ch) || is_east_asian_scalar(first_ch)
        }
        (AtomicToken::Word { raw_text: pt, .. }, AtomicToken::Spaces { .. }) => {
            pt.chars().last().is_some_and(is_east_asian_scalar)
        }
        (AtomicToken::Spaces { .. }, AtomicToken::Word { raw_text: nt, .. }) => {
            nt.chars().next().is_some_and(is_east_asian_scalar)
        }
        _ => false,
    }
}

fn can_break_between(prev: &AtomicToken, next: &AtomicToken) -> bool {
    use AtomicToken::*;
    match (prev, next) {
        (
            Spaces { .. }
            | Tab { .. }
            | PositionalTab { .. }
            | ForcedLineBreak
            | ForcedStyledLineBreak(_)
            | ForcedClearBreak(_)
            | ForcedColumnBreak
            | ForcedPageBreak
            | ReviewAnchor(_),
            _,
        )
        | (
            _,
            Spaces { .. }
            | Tab { .. }
            | PositionalTab { .. }
            | ForcedLineBreak
            | ForcedStyledLineBreak(_)
            | ForcedClearBreak(_)
            | ForcedColumnBreak
            | ForcedPageBreak
            | ReviewAnchor(_),
        ) => true,
        (
            Word {
                raw_text: pt,
                style: ps,
                ..
            },
            Word {
                raw_text: nt,
                style: ns,
                ..
            },
        ) => {
            let Some(last_ch) = pt.chars().last() else {
                return true;
            };
            let Some(first_ch) = nt.chars().next() else {
                return true;
            };
            if is_breakable_after_char(last_ch) {
                // Keep URL scheme/path slashes (`://`, `/path/segment`) unbroken when Word splits
                // a hyperlink URL across consecutive `<w:r>` runs with different rsid/lang tags.
                let same_http_link = ps
                    .link_url
                    .as_deref()
                    .is_some_and(|u| {
                        (u.starts_with("http://") || u.starts_with("https://"))
                            && ns.link_url.as_deref() == Some(u)
                    });
                if last_ch == '/'
                    && (same_http_link
                        || pt.ends_with("://")
                        || pt.contains("://")
                        || (pt == "/"
                            && (first_ch.is_alphanumeric()
                                || nt.contains('/')
                                || nt.contains('-')
                                || nt.len() >= 10)))
                {
                    return false;
                }
                return true;
            }
            if matches!(last_ch, '\u{0F0B}' | '\u{0F0D}' | '\u{0F0E}' | '\u{0F14}') {
                return true;
            }
            if is_sea_syllable_char(last_ch) && is_sea_syllable_char(first_ch) {
                return true;
            }
            if is_east_asian_scalar(last_ch) || is_east_asian_scalar(first_ch) {
                return !is_cjk_no_end_punct(last_ch) && !is_cjk_no_start_punct(first_ch);
            }
            false
        }
        (Math(_), Word { raw_text: nt, .. }) => {
            let Some(first_ch) = nt.chars().next() else {
                return true;
            };
            is_east_asian_scalar(first_ch) && !is_cjk_no_start_punct(first_ch)
        }
        (Word { raw_text: pt, .. }, Math(_)) => {
            let Some(last_ch) = pt.chars().last() else {
                return true;
            };
            is_breakable_after_char(last_ch)
                || (is_east_asian_scalar(last_ch) && !is_cjk_no_end_punct(last_ch))
        }
        (Math(_), Math(_)) => true,
        (Image(_) | Composite(_), Word { raw_text: nt, .. }) => {
            !nt.starts_with(['.', ',', ';', ':', '!', '?', ')', ']', '}'])
        }
        (Word { raw_text: pt, .. }, Image(_) | Composite(_)) => !pt.ends_with(['(', '[', '{']),
        (Ruby(_) | CombinedText(_), Word { raw_text: nt, .. }) => nt
            .chars()
            .next()
            .is_none_or(|c| !is_cjk_no_start_punct(c)),
        (Word { raw_text: pt, .. }, Ruby(_) | CombinedText(_)) => pt
            .chars()
            .last()
            .is_none_or(|c| !is_cjk_no_end_punct(c)),
        _ => true,
    }
}

fn ruby_segment_metrics(seg: &ShapedSegment) -> (f64, f64, f64) {
    let sz = seg.style.size_pt;
    let fe_face = canonical_east_asian_declared_font(&seg.style.requested_family)
        .or_else(|| {
            seg.style
                .east_asia_family
                .as_deref()
                .and_then(canonical_east_asian_declared_font)
        })
        .or(seg.face_east_asian_family)
        .map(|f| {
            if f == "Yu Mincho"
                && !crate::metrics::is_pure_rust()
                && !crate::metrics::has_exact_font(f)
            {
                "MS Gothic"
            } else {
                f
            }
        });
    if let Some((fe_asc, fe_desc, fe_nat)) = fe_face.and_then(|f| east_asian_line_metrics(f, false)) {
        let asc = fe_asc * sz;
        let desc = fe_desc * sz;
        let single = (fe_nat * 1.3 * sz).max(asc + desc);
        (asc, desc, single)
    } else {
        let asc = seg.style.typo_ascent_ratio.max(0.75) * sz;
        let desc = seg.style.typo_descent_ratio.max(0.14) * sz;
        let single = (seg.style.word_single_ratio * sz).max(asc + desc);
        (asc, desc, single)
    }
}

fn shape_ruby_inline(ruby: &RubyInlineIR, pool: &mut FontPool) -> PlacedRuby {
    let mut base_segments: Vec<ShapedSegment> = Vec::new();
    let mut base_w = 0.0f64;
    let mut base_asc = 0.0f64;
    let mut base_desc = 0.0f64;
    let mut base_single = 0.0f64;
    let mut base_size_pt = 0.0f64;
    for run in &ruby.base {
        base_size_pt = base_size_pt.max(run.style.size_pt);
        let segs = shape_text_run(pool, &run.text, &run.style, false);
        for seg in segs {
            base_w += seg.width_pt;
            let (asc, desc, sgl) = ruby_segment_metrics(&seg);
            base_asc = base_asc.max(asc);
            base_desc = base_desc.max(desc);
            base_single = base_single.max(sgl);
            base_segments.push(seg);
        }
    }

    let mut guide_segments: Vec<ShapedSegment> = Vec::new();
    let mut guide_w = 0.0f64;
    let mut guide_asc = 0.0f64;
    let mut guide_desc = 0.0f64;
    for run in &ruby.guide {
        let segs = shape_text_run(pool, &run.text, &run.style, false);
        for seg in segs {
            guide_w += seg.width_pt;
            let (asc, desc, _) = ruby_segment_metrics(&seg);
            guide_asc = guide_asc.max(asc);
            guide_desc = guide_desc.max(desc);
            guide_segments.push(seg);
        }
    }

    let width_pt = base_w.max(guide_w).max(0.5);
    let mut base_x_offset_pt = match ruby.align {
        RubyAlignKind::Left => 0.0,
        RubyAlignKind::Right => (width_pt - base_w).max(0.0),
        RubyAlignKind::Center | RubyAlignKind::DistributeLetter | RubyAlignKind::DistributeSpace => {
            ((width_pt - base_w) * 0.5).max(0.0)
        }
    };
    let mut guide_x_offset_pt = match ruby.align {
        RubyAlignKind::Left => 0.0,
        RubyAlignKind::Right => (width_pt - guide_w).max(0.0),
        RubyAlignKind::Center | RubyAlignKind::DistributeLetter | RubyAlignKind::DistributeSpace => {
            ((width_pt - guide_w) * 0.5).max(0.0)
        }
    };

    let extra_guide = width_pt - guide_w;
    if extra_guide > 0.05
        && matches!(
            ruby.align,
            RubyAlignKind::DistributeLetter | RubyAlignKind::DistributeSpace
        )
    {
        let total_glyphs: usize = guide_segments.iter().map(|s| s.glyphs.len()).sum();
        let divisions = match ruby.align {
            RubyAlignKind::DistributeSpace => total_glyphs,
            RubyAlignKind::DistributeLetter => total_glyphs.saturating_sub(1),
            _ => 0,
        };
        if divisions > 0 {
            let gap_pt = extra_guide / divisions as f64;
            guide_x_offset_pt = if ruby.align == RubyAlignKind::DistributeSpace {
                gap_pt * 0.5
            } else {
                0.0
            };
            let mut seen = 0usize;
            for seg in &mut guide_segments {
                let sz = seg.render_size_pt.max(0.5);
                let gap_em = gap_pt / sz;
                for g in &mut seg.glyphs {
                    seen += 1;
                    if seen < total_glyphs {
                        g.x_advance_em += gap_em;
                        seg.width_pt += gap_pt;
                    }
                }
            }
        }
    }

    let extra_base = width_pt - base_w;
    if extra_base > 0.05
        && matches!(
            ruby.align,
            RubyAlignKind::DistributeLetter | RubyAlignKind::DistributeSpace
        )
    {
        let total_glyphs: usize = base_segments.iter().map(|s| s.glyphs.len()).sum();
        let divisions = match ruby.align {
            RubyAlignKind::DistributeSpace => total_glyphs,
            RubyAlignKind::DistributeLetter => total_glyphs.saturating_sub(1),
            _ => 0,
        };
        if divisions > 0 {
            let gap_pt = extra_base / divisions as f64;
            base_x_offset_pt = if ruby.align == RubyAlignKind::DistributeSpace {
                gap_pt * 0.5
            } else {
                0.0
            };
            let mut seen = 0usize;
            for seg in &mut base_segments {
                let sz = seg.render_size_pt.max(0.5);
                let gap_em = gap_pt / sz;
                for g in &mut seg.glyphs {
                    seen += 1;
                    if seen < total_glyphs {
                        g.x_advance_em += gap_em;
                        seg.width_pt += gap_pt;
                    }
                }
            }
        }
    }

    let raise_pt = ruby
        .raise_pt
        .unwrap_or(base_asc + guide_desc + 0.5)
        .max(0.0);
    let ascent_pt = base_asc.max(raise_pt + guide_asc);
    let descent_pt = base_desc;
    let single_pt = (ascent_pt + descent_pt).max(base_single);

    PlacedRuby {
        width_pt,
        base_segments,
        guide_segments,
        base_x_offset_pt,
        guide_x_offset_pt,
        raise_pt,
        ascent_pt,
        descent_pt,
        single_pt,
        base_single_pt: base_single,
        base_size_pt: base_size_pt.max(1.0),
    }
}

fn shape_combined_text_inline(cb: &CombinedTextInlineIR, pool: &mut FontPool) -> PlacedCombinedText {
    let mut top_segments = Vec::new();
    let mut top_w = 0.0f64;
    for run in &cb.top {
        for seg in shape_text_run(pool, &run.text, &run.style, false) {
            top_w += seg.width_pt;
            top_segments.push(seg);
        }
    }
    let mut bottom_segments = Vec::new();
    let mut bottom_w = 0.0f64;
    for run in &cb.bottom {
        for seg in shape_text_run(pool, &run.text, &run.style, false) {
            bottom_w += seg.width_pt;
            bottom_segments.push(seg);
        }
    }
    let (open_str, close_str) = match cb.brackets {
        CombineBracketsKind::None => (None, None),
        CombineBracketsKind::Round => (Some("("), Some(")")),
        CombineBracketsKind::Square => (Some("["), Some("]")),
        CombineBracketsKind::Angle => (Some("<"), Some(">")),
        CombineBracketsKind::Curly => (Some("{"), Some("}")),
    };
    let mut bracket_style = cb.base_style.clone();
    bracket_style.east_asian_combine = false;
    let open_bracket = open_str.and_then(|s| shape_text_run(pool, s, &bracket_style, false).into_iter().next());
    let close_bracket = close_str.and_then(|s| shape_text_run(pool, s, &bracket_style, false).into_iter().next());
    let open_w = open_bracket.as_ref().map_or(0.0, |s| s.width_pt);
    let close_w = close_bracket.as_ref().map_or(0.0, |s| s.width_pt);
    let inner_w = top_w.max(bottom_w).max(0.5);
    let width_pt = open_w + inner_w + close_w;

    let sz = cb.base_style.size_pt.max(1.0);
    let asc = cb.base_style.win_ascent_ratio.max(0.85) * sz;
    let desc = cb.base_style.win_descent_ratio.max(0.15) * sz;
    let single = (cb.base_style.word_single_ratio * sz).max(asc + desc);

    PlacedCombinedText {
        width_pt,
        open_bracket,
        close_bracket,
        top_segments,
        bottom_segments,
        inner_x_offset_pt: open_w,
        top_x_offset_pt: ((inner_w - top_w) * 0.5).max(0.0),
        bottom_x_offset_pt: ((inner_w - bottom_w) * 0.5).max(0.0),
        top_raise_pt: sz * 0.42,
        bottom_drop_pt: sz * 0.12,
        ascent_pt: asc,
        descent_pt: desc,
        single_pt: single,
        base_size_pt: sz,
    }
}

/// Finds the start index `k` of the trailing non-breaking cluster in `line_tokens` attached to
/// `next_tok`, treating zero-width `ReviewAnchor` markers as completely transparent for line breaks.
/// Returns `None` when a break is permitted before `next_tok`.
fn non_breaking_cluster_start(line_tokens: &[AtomicToken], next_tok: &AtomicToken) -> Option<usize> {
    if matches!(next_tok, AtomicToken::ReviewAnchor(_)) {
        return None;
    }
    let last_real = line_tokens
        .iter()
        .rposition(|t| !matches!(t, AtomicToken::ReviewAnchor(_)))?;
    if can_break_between(&line_tokens[last_real], next_tok) {
        return None;
    }
    let mut k = last_real;
    while k > 0 {
        let Some(prev_real) = line_tokens[..k]
            .iter()
            .rposition(|t| !matches!(t, AtomicToken::ReviewAnchor(_)))
        else {
            break;
        };
        if can_break_between(&line_tokens[prev_real], &line_tokens[k]) {
            break;
        }
        k = prev_real;
    }
    // Pull any immediately preceding transparent ReviewAnchors into the same cluster when
    // preceded by a breakable boundary (so an anchor at the start of a wrapped word travels with it).
    while k > 0 && matches!(line_tokens[k - 1], AtomicToken::ReviewAnchor(_)) {
        k -= 1;
    }
    Some(k)
}

/// Returns true when every non-anchor token currently on the line forms one unbroken cluster
/// together with `next_tok`.
fn is_entire_line_non_breaking_with(line_tokens: &[AtomicToken], next_tok: &AtomicToken) -> bool {
    non_breaking_cluster_start(line_tokens, next_tok) == Some(0)
}

/// Returns `(rolled_back_width_pt, rolled_back_shrinkable_spaces)` for the trailing non-breaking
/// suffix that `rollback_non_breaking_suffix` would remove if `next_tok` were rejected.
fn non_breaking_rollback_extent(
    line_tokens: &[AtomicToken],
    next_tok: &AtomicToken,
) -> (f64, usize) {
    let Some(k) = non_breaking_cluster_start(line_tokens, next_tok) else {
        return (0.0, 0);
    };
    if k == 0 || !line_tokens[..k].iter().any(|t| !t.is_non_visual()) {
        return (0.0, 0);
    }
    let mut w = 0.0f64;
    let mut sp = 0usize;
    for t in &line_tokens[k..] {
        w += t.natural_width();
        if let AtomicToken::Spaces {
            shrinkable_count, ..
        } = t
        {
            sp += *shrinkable_count;
        }
    }
    // Also subtract any trailing whitespace immediately preceding the rolled-back cluster.
    let mut m = k;
    while m > 0 && line_tokens[m - 1].is_trailing_space() {
        m -= 1;
        w += line_tokens[m].natural_width();
        if let AtomicToken::Spaces {
            shrinkable_count, ..
        } = &line_tokens[m]
        {
            sp += *shrinkable_count;
        }
    }
    (w, sp)
}

/// Rolls back a trailing right/decimal tab when the first segment after it does not fit before
/// the tab stop on a non-empty line, so the next line opens with the tab (and its leader) + text.
fn rollback_trailing_non_left_tab(
    line_tokens: &mut Vec<AtomicToken>,
    active_non_left_tab: Option<(TabAlignKind, f64, f64)>,
    acc_w: f64,
    cursor: &mut usize,
) -> bool {
    let Some((TabAlignKind::Right | TabAlignKind::Decimal, _, acc_at_tab)) = active_non_left_tab
    else {
        return false;
    };
    if acc_at_tab <= 1e-3 || acc_w - acc_at_tab > 1e-3 {
        return false;
    }
    let Some(tab_idx) = line_tokens
        .iter()
        .rposition(|t| matches!(t, AtomicToken::Tab { .. } | AtomicToken::PositionalTab { .. }))
    else {
        return false;
    };
    if tab_idx == 0
        || !line_tokens[..tab_idx].iter().any(|t| !t.is_non_visual())
        || line_tokens[tab_idx + 1..].iter().any(|t| !t.is_non_visual())
    {
        return false;
    }
    let dropped = line_tokens.len() - tab_idx;
    line_tokens.truncate(tab_idx);
    *cursor -= dropped;
    true
}

/// Rolls back trailing non-breaking adjacent tokens (e.g. formatted word fragments, footnote
/// markers, or attached punctuation across `<w:r>` boundaries) when `next_tok` overflows the line.
fn rollback_non_breaking_suffix(
    line_tokens: &mut Vec<AtomicToken>,
    next_tok: &AtomicToken,
    cursor: &mut usize,
) {
    let Some(k) = non_breaking_cluster_start(line_tokens, next_tok) else {
        return;
    };
    if k > 0 && line_tokens[..k].iter().any(|t| !t.is_non_visual()) {
        let dropped = line_tokens.len() - k;
        line_tokens.truncate(k);
        *cursor -= dropped;
    }
}

/// Returns `(left_shrink_em, right_shrink_em)` for fullwidth CJK punctuation marks under
/// JIS X 4051 / GB/T 15834 (`w:characterSpacingControl w:val="compressPunctuation"`).
fn cjk_punct_shrink_em(ch: char, is_ja: bool) -> (f64, f64) {
    match ch {
        // Opening brackets & quotes: left half of fullwidth cell is blank bearing.
        '\u{FF08}' | '\u{3014}' | '\u{FF3B}' | '\u{FF5B}' | '\u{3008}' | '\u{300A}'
        | '\u{300C}' | '\u{300E}' | '\u{3010}' | '\u{FF5F}' | '\u{3016}' | '\u{3018}'
        | '\u{301D}' | '\u{2018}' | '\u{201C}' => (0.5, 0.0),
        // Closing brackets, quotes, commas, stops & fullwidth sentence punctuation: right half is blank.
        '\u{FF09}' | '\u{3015}' | '\u{FF3D}' | '\u{FF5D}' | '\u{3009}' | '\u{300B}'
        | '\u{300D}' | '\u{300F}' | '\u{3011}' | '\u{FF60}' | '\u{3017}' | '\u{3019}'
        | '\u{301E}' | '\u{301F}' | '\u{2019}' | '\u{201D}' | '\u{3001}' | '\u{3002}'
        | '\u{FF0C}' | '\u{FF0E}' | '\u{FF1B}' | '\u{FF1A}' => (0.0, 0.5),
        // GB (Chinese) compresses fullwidth exclamation/question marks; JIS (Japanese) keeps them fullwidth.
        '\u{FF01}' | '\u{FF1F}' if !is_ja => (0.0, 0.5),
        // Fullwidth middle dot: quarter-em blank bearing on each side.
        '\u{30FB}' | '\u{00B7}' => (0.25, 0.25),
        _ => (0.0, 0.0),
    }
}

fn single_glyph_char(text: &str, g: &PositionedGlyph) -> Option<char> {
    let slice = text.get(g.text_range.clone())?;
    let mut chars = slice.chars();
    let ch = chars.next()?;
    if chars.next().is_none() {
        Some(ch)
    } else {
        None
    }
}

/// Compresses adjacent fullwidth CJK punctuation pairs across token boundaries by half an em
/// (skipping consecutive middle dots), matching Word's `compressPunctuation` pre-pass.
fn apply_cjk_punct_pair_compression(
    tokens: &mut [AtomicToken],
    is_ja: bool,
    require_kern: bool,
) {
    #[derive(Clone, Copy)]
    struct PrevPunct {
        tok_idx: usize,
        seg_idx: usize,
        glyph_idx: usize,
        ch: char,
        avail_right_em: f64,
    }

    let mut prev: Option<PrevPunct> = None;

    for tok_idx in 0..tokens.len() {
        let tok_ok = match &tokens[tok_idx] {
            AtomicToken::Word { style, .. } => {
                !require_kern || (style.kern_pt > 0.0 && style.size_pt + 1e-4 >= style.kern_pt)
            }
            _ => false,
        };
        if !tok_ok {
            prev = None;
            continue;
        }
        let seg_count = match &tokens[tok_idx] {
            AtomicToken::Word { segments, .. } => segments.len(),
            _ => 0,
        };
        for seg_idx in 0..seg_count {
            let glyph_count = match &tokens[tok_idx] {
                AtomicToken::Word { segments, .. } => segments[seg_idx].glyphs.len(),
                _ => 0,
            };
            for glyph_idx in 0..glyph_count {
                let (ch_opt, adv_em, render_sz) = match &tokens[tok_idx] {
                    AtomicToken::Word { segments, .. } => {
                        let seg = &segments[seg_idx];
                        let g = &seg.glyphs[glyph_idx];
                        (single_glyph_char(&seg.text, g), g.x_advance_em, seg.render_size_pt)
                    }
                    _ => (None, 0.0, 0.0),
                };
                let Some(ch) = ch_opt else {
                    prev = None;
                    continue;
                };
                let (mut curr_left, curr_right) = if adv_em >= 0.85 {
                    cjk_punct_shrink_em(ch, is_ja)
                } else {
                    (0.0, 0.0)
                };
                if curr_left == 0.0 && curr_right == 0.0 {
                    prev = None;
                    continue;
                }
                if let Some(p) = prev {
                    let adjacent_middle_dots =
                        matches!(p.ch, '\u{30FB}' | '\u{00B7}') && matches!(ch, '\u{30FB}' | '\u{00B7}');
                    if !adjacent_middle_dots && p.avail_right_em + curr_left >= 0.5 - 1e-6 {
                        let right_take = p.avail_right_em.min(0.5);
                        let left_take = (0.5 - right_take).min(curr_left);
                        if right_take > 0.0 {
                            if let AtomicToken::Word {
                                segments, width_pt, ..
                            } = &mut tokens[p.tok_idx]
                            {
                                let pseg = &mut segments[p.seg_idx];
                                let pg = &mut pseg.glyphs[p.glyph_idx];
                                let delta_em = right_take * pg.x_advance_em.min(1.0);
                                pg.x_advance_em = (pg.x_advance_em - delta_em).max(0.2);
                                let delta_pt = delta_em * pseg.render_size_pt;
                                pseg.width_pt = (pseg.width_pt - delta_pt).max(0.0);
                                *width_pt = (*width_pt - delta_pt).max(0.0);
                            }
                        }
                        if left_take > 0.0 {
                            if let AtomicToken::Word {
                                segments, width_pt, ..
                            } = &mut tokens[tok_idx]
                            {
                                let cseg = &mut segments[seg_idx];
                                let cg = &mut cseg.glyphs[glyph_idx];
                                let delta_em = left_take * adv_em.min(1.0);
                                cg.x_offset_em -= delta_em;
                                cg.x_advance_em = (cg.x_advance_em - delta_em).max(0.2);
                                let delta_pt = delta_em * render_sz;
                                cseg.width_pt = (cseg.width_pt - delta_pt).max(0.0);
                                *width_pt = (*width_pt - delta_pt).max(0.0);
                            }
                            curr_left = (curr_left - left_take).max(0.0);
                        }
                        let _ = curr_left;
                    }
                }
                prev = Some(PrevPunct {
                    tok_idx,
                    seg_idx,
                    glyph_idx,
                    ch,
                    avail_right_em: curr_right,
                });
            }
        }
    }
}

/// Compresses a leading fullwidth opening CJK punctuation mark at the start of a line by 0.5em.
fn compress_line_start_opening_cjk(tok: &mut AtomicToken, is_ja: bool) {
    let AtomicToken::Word {
        segments, width_pt, ..
    } = tok
    else {
        return;
    };
    let Some(seg) = segments.first_mut() else {
        return;
    };
    let Some(g) = seg.glyphs.first_mut() else {
        return;
    };
    if g.x_advance_em < 0.85 || g.x_offset_em < -0.1 {
        return;
    }
    let Some(ch) = single_glyph_char(&seg.text, g) else {
        return;
    };
    let (left_em, _) = cjk_punct_shrink_em(ch, is_ja);
    if left_em >= 0.45 {
        let delta_em = 0.5 * g.x_advance_em.min(1.0);
        g.x_offset_em -= delta_em;
        g.x_advance_em = (g.x_advance_em - delta_em).max(0.2);
        let delta_pt = delta_em * seg.render_size_pt;
        seg.width_pt = (seg.width_pt - delta_pt).max(0.0);
        *width_pt = (*width_pt - delta_pt).max(0.0);
    }
}

/// Remaining compressible CJK punctuation bearing `(left_em, right_em)` on a single glyph.
fn glyph_remaining_cjk_shrink_em(text: &str, g: &PositionedGlyph, is_ja: bool) -> (f64, f64) {
    if g.x_advance_em < 0.85 {
        return (0.0, 0.0);
    }
    let Some(ch) = single_glyph_char(text, g) else {
        return (0.0, 0.0);
    };
    let (l, r) = cjk_punct_shrink_em(ch, is_ja);
    let eff_l = if g.x_offset_em < -0.1 { 0.0 } else { l };
    (eff_l, r)
}

/// Total compressible CJK punctuation width (pt) available inside `tok`.
fn available_cjk_punct_shrink_pt(tok: &AtomicToken, is_ja: bool) -> f64 {
    let AtomicToken::Word { segments, .. } = tok else {
        return 0.0;
    };
    let mut sum = 0.0f64;
    for seg in segments {
        for g in &seg.glyphs {
            let (l, r) = glyph_remaining_cjk_shrink_em(&seg.text, g, is_ja);
            if l + r > 0.0 {
                sum += (l + r) * g.x_advance_em.min(1.0) * seg.render_size_pt;
            }
        }
    }
    sum
}

/// Compresses available fullwidth CJK punctuation bearings (and Japanese kana bearings under
/// `compressPunctuationAndJapaneseKana`) across `line_tokens` to absorb `overflow_pt`.
fn compress_cjk_punct_on_line(
    line_tokens: &mut [AtomicToken],
    mut overflow_pt: f64,
    is_ja: bool,
    compress_kana: bool,
) {
    if overflow_pt <= 1e-4 {
        return;
    }
    // Pass 1: flush right bearing on a line-ending closing CJK mark first (JIS X 4051).
    if let Some(AtomicToken::Word {
        segments, width_pt, ..
    }) = line_tokens.last_mut()
    {
        if let Some(seg) = segments.last_mut() {
            if let Some(g) = seg.glyphs.last_mut() {
                let (_, r) = glyph_remaining_cjk_shrink_em(&seg.text, g, is_ja);
                if r > 0.0 {
                    let max_pt = r * g.x_advance_em.min(1.0) * seg.render_size_pt;
                    let take_pt = overflow_pt.min(max_pt);
                    let take_em = take_pt / seg.render_size_pt.max(0.1);
                    g.x_advance_em = (g.x_advance_em - take_em).max(0.2);
                    seg.width_pt = (seg.width_pt - take_pt).max(0.0);
                    *width_pt = (*width_pt - take_pt).max(0.0);
                    overflow_pt -= take_pt;
                }
            }
        }
    }
    if overflow_pt <= 1e-4 {
        return;
    }
    // Pass 2: distribute remaining compression proportionally across remaining CJK punctuation marks.
    let total_avail: f64 = line_tokens
        .iter()
        .map(|t| available_cjk_punct_shrink_pt(t, is_ja))
        .sum();
    if total_avail > 1e-4 {
        let ratio = (overflow_pt / total_avail).min(1.0);
        let mut absorbed_pt = 0.0f64;
        for tok in line_tokens.iter_mut() {
            let AtomicToken::Word {
                segments, width_pt, ..
            } = tok
            else {
                continue;
            };
            let mut tok_delta_pt = 0.0f64;
            for seg in segments.iter_mut() {
                let mut seg_delta_pt = 0.0f64;
                let text_ref = &seg.text;
                let rsz = seg.render_size_pt;
                for g in seg.glyphs.iter_mut() {
                    let (l, r) = glyph_remaining_cjk_shrink_em(text_ref, g, is_ja);
                    if l + r > 0.0 {
                        let base_em = g.x_advance_em.min(1.0);
                        let dl = l * base_em * ratio;
                        let dr = r * base_em * ratio;
                        g.x_offset_em -= dl;
                        g.x_advance_em = (g.x_advance_em - dl - dr).max(0.2);
                        seg_delta_pt += (dl + dr) * rsz;
                    }
                }
                seg.width_pt = (seg.width_pt - seg_delta_pt).max(0.0);
                tok_delta_pt += seg_delta_pt;
            }
            *width_pt = (*width_pt - tok_delta_pt).max(0.0);
            absorbed_pt += tok_delta_pt;
        }
        overflow_pt -= absorbed_pt;
    }
    // Pass 3 (`compressPunctuationAndJapaneseKana`): slightly tighten fullwidth Hiragana/Katakana
    // side bearings (up to 0.10em per kana) if punctuation compression alone did not absorb overflow.
    if compress_kana && overflow_pt > 1e-4 {
        let is_compressible_kana = |c: char| -> bool {
            matches!(c as u32, 0x3041..=0x3096 | 0x30A1..=0x30FA)
        };
        let mut kana_avail_pt = 0.0f64;
        for tok in line_tokens.iter() {
            if let AtomicToken::Word { segments, .. } = tok {
                for seg in segments {
                    for g in &seg.glyphs {
                        if seg.text.get(g.text_range.clone()).and_then(|s| s.chars().next()).is_some_and(is_compressible_kana) {
                            let cap = (g.x_advance_em - 0.85).clamp(0.0, 0.10);
                            kana_avail_pt += cap * seg.render_size_pt;
                        }
                    }
                }
            }
        }
        if kana_avail_pt > 1e-4 {
            let ratio = (overflow_pt / kana_avail_pt).min(1.0);
            for tok in line_tokens.iter_mut() {
                let AtomicToken::Word { segments, width_pt, .. } = tok else {
                    continue;
                };
                let mut tok_delta_pt = 0.0f64;
                for seg in segments.iter_mut() {
                    let mut seg_delta_pt = 0.0f64;
                    let text_ref = &seg.text;
                    let rsz = seg.render_size_pt;
                    for g in seg.glyphs.iter_mut() {
                        if text_ref.get(g.text_range.clone()).and_then(|s| s.chars().next()).is_some_and(is_compressible_kana) {
                            let cap = (g.x_advance_em - 0.85).clamp(0.0, 0.10);
                            let take_em = cap * ratio;
                            if take_em > 1e-5 {
                                g.x_offset_em -= take_em * 0.5;
                                g.x_advance_em = (g.x_advance_em - take_em).max(0.75);
                                seg_delta_pt += take_em * rsz;
                            }
                        }
                    }
                    seg.width_pt = (seg.width_pt - seg_delta_pt).max(0.0);
                    tok_delta_pt += seg_delta_pt;
                }
                *width_pt = (*width_pt - tok_delta_pt).max(0.0);
            }
        }
    }
}

fn math_nodes_have_matrix_or_eqarr(nodes: &[super::math_layout::MathNode]) -> bool {
    use super::math_layout::MathNode;
    for n in nodes {
        match n {
            MathNode::Matrix { .. } | MathNode::EqArr { .. } => return true,
            MathNode::Delim { elements, .. } => {
                if elements.iter().any(|el| math_nodes_have_matrix_or_eqarr(el)) {
                    return true;
                }
            }
            MathNode::Box { base }
            | MathNode::BorderBox { base, .. }
            | MathNode::Bar { base, .. }
            | MathNode::Accent { base, .. }
            | MathNode::GroupChr { base, .. }
            | MathNode::Phantom { base, .. } => {
                if math_nodes_have_matrix_or_eqarr(base) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn math_nodes_have_tall_construct(nodes: &[super::math_layout::MathNode]) -> bool {
    use super::math_layout::{FracKind, MathNode};
    nodes.iter().any(|n| match n {
        MathNode::Matrix { .. }
        | MathNode::EqArr { .. }
        | MathNode::Nary { .. }
        | MathNode::Radical { .. }
        | MathNode::LimLow { .. }
        | MathNode::LimUpp { .. } => true,
        MathNode::Fraction { kind, num, den } => {
            !matches!(kind, FracKind::Linear)
                || math_nodes_have_tall_construct(num)
                || math_nodes_have_tall_construct(den)
        }
        MathNode::Delim { elements, .. } => elements.iter().any(|e| math_nodes_have_tall_construct(e)),
        MathNode::Box { base } => math_nodes_have_tall_construct(base),
        _ => false,
    })
}

fn flatten_breakable_math_nodes(
    nodes: &[super::math_layout::MathNode],
    allow_tall_delim_flatten: bool,
    out: &mut Vec<super::math_layout::MathNode>,
) {
    use super::math_layout::{MathNode, MathRun, MathScript, MathSty};
    for n in nodes {
        match n {
            MathNode::Delim {
                beg,
                sep,
                end,
                elements,
                ..
            } if !elements.iter().any(|el| {
                if allow_tall_delim_flatten {
                    math_nodes_have_matrix_or_eqarr(el)
                } else {
                    math_nodes_have_tall_construct(el)
                }
            }) && !(allow_tall_delim_flatten
                && elements.len() == 1
                && elements[0].len() <= 4
                && !math_nodes_have_tall_construct(&elements[0])
                && !elements[0]
                    .iter()
                    .any(|n| matches!(n, MathNode::Delim { .. }))) =>
            {
                let make_delim_run = |ch: char| {
                    MathNode::Run(MathRun {
                        text: ch.to_string(),
                        normal_text: false,
                        script: MathScript::Roman,
                        sty: MathSty::Plain,
                        color: None,
                        size_pt: None,
                        underline: false,
                        double_underline: false,
                        strike: false,
                        double_strike: false,
                    })
                };
                if let Some(bc) = *beg {
                    out.push(make_delim_run(bc));
                }
                for (i, el) in elements.iter().enumerate() {
                    if i > 0 {
                        if let Some(sc) = *sep {
                            out.push(make_delim_run(sc));
                        }
                    }
                    flatten_breakable_math_nodes(el, allow_tall_delim_flatten, out);
                }
                if let Some(ec) = *end {
                    out.push(make_delim_run(ec));
                }
            }
            MathNode::Box { base } => {
                flatten_breakable_math_nodes(base, allow_tall_delim_flatten, out);
            }
            other => out.push(other.clone()),
        }
    }
}

/// Splits an oversized inline/display OMML expression (wider than the available line width)
/// at binary/relational operators (`+`, `-`, `−`, `=`, `/`, `,`, `≤`, `≥`, `≈`, `≠`, `→`, `±`)
/// so line breaking matches MS Word's automatic equation wrapping.
pub(super) fn split_oversized_math_nodes(
    nodes: &[super::math_layout::MathNode],
    is_display: bool,
) -> Vec<Vec<super::math_layout::MathNode>> {
    use super::math_layout::{MathNode, MathRun};
    let is_break_op = |c: char| {
        matches!(
            c,
            '+' | '-'
                | '\u{2212}'
                | '='
                | '/'
                | ','
                | ';'
                | '\u{00B1}'
                | '\u{2213}'
                | '\u{2264}'
                | '\u{2265}'
                | '\u{2248}'
                | '\u{2260}'
                | '\u{2192}'
                | '\u{21D2}'
                | '\u{2261}'
        )
    };
    let mut flat = Vec::with_capacity(nodes.len() + 8);
    flatten_breakable_math_nodes(nodes, is_display, &mut flat);

    let mut chunks: Vec<Vec<MathNode>> = Vec::new();
    let mut cur: Vec<MathNode> = Vec::new();
    let mut prev_ch_opt: Option<char> = None;
    for n in flat {
        match n {
            MathNode::Run(r) => {
                if r.text.chars().any(is_break_op) {
                    let mut buf = String::new();
                    for ch in r.text.chars() {
                        let is_unary_sign = matches!(ch, '+' | '-' | '\u{2212}')
                            && prev_ch_opt.is_none_or(|pc| {
                                matches!(
                                    pc,
                                    '(' | '[' | '{' | '=' | ',' | ';' | '/' | '+' | '-' | '\u{2212}'
                                )
                            });
                        buf.push(ch);
                        if !ch.is_whitespace() {
                            prev_ch_opt = Some(ch);
                        }
                        if is_break_op(ch) && !is_unary_sign {
                            cur.push(MathNode::Run(MathRun {
                                text: std::mem::take(&mut buf),
                                ..r.clone()
                            }));
                            chunks.push(std::mem::take(&mut cur));
                        }
                    }
                    if !buf.is_empty() {
                        cur.push(MathNode::Run(MathRun { text: buf, ..r }));
                    }
                } else {
                    if let Some(lc) = r.text.chars().rev().find(|c| !c.is_whitespace()) {
                        prev_ch_opt = Some(lc);
                    }
                    cur.push(MathNode::Run(r));
                }
            }
            other => {
                prev_ch_opt = Some('x');
                cur.push(other);
            }
        }
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

/// Restores TeX/Word inter-atom spacing (`thick`/`med`/`thin`) after the trailing operator of a
/// wrapped OMML chunk so chunks sharing a line do not collapse against the following operand.
fn math_chunk_trailing_gap_pt(nodes: &[super::math_layout::MathNode], size_pt: f64) -> f64 {
    let Some(super::math_layout::MathNode::Run(r)) = nodes.last() else {
        return 0.0;
    };
    let Some(last_ch) = r.text.chars().rev().find(|c| !c.is_whitespace()) else {
        return 0.0;
    };
    let em = match last_ch {
        '=' | '<' | '>' | '\u{2264}' | '\u{2265}' | '\u{2248}' | '\u{2260}' | '\u{2192}'
        | '\u{21D2}' | '\u{2261}' => 5.0 / 18.0,
        '+' | '-' | '\u{2212}' | '\u{00B1}' | '\u{2213}' => 4.0 / 18.0,
        ',' | ';' => 3.0 / 18.0,
        _ => 0.0,
    };
    em * size_pt
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArabicJoinKind {
    NonJoining,
    Transparent,
    RightJoining,
    DualJoining,
}

fn arabic_join_kind(ch: char) -> ArabicJoinKind {
    let cp = ch as u32;
    if matches!(
        cp,
        0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
    ) {
        return ArabicJoinKind::Transparent;
    }
    if matches!(
        ch,
        '\u{0622}'
            | '\u{0623}'
            | '\u{0624}'
            | '\u{0625}'
            | '\u{0627}'
            | '\u{0629}'
            | '\u{062F}'
            | '\u{0630}'
            | '\u{0631}'
            | '\u{0632}'
            | '\u{0648}'
            | '\u{0671}'..='\u{0673}'
            | '\u{0675}'..='\u{0677}'
            | '\u{0688}'..='\u{0699}'
            | '\u{06C0}'
            | '\u{06C3}'..='\u{06CB}'
            | '\u{06CD}'
            | '\u{06CF}'
            | '\u{06D2}'
            | '\u{06D3}'
            | '\u{06D5}'
            | '\u{06EE}'
            | '\u{06EF}'
    ) {
        return ArabicJoinKind::RightJoining;
    }
    if matches!(
        cp,
        0x0626
            | 0x0628
            | 0x062A..=0x062E
            | 0x0633..=0x063A
            | 0x0641..=0x0647
            | 0x0649..=0x064A
            | 0x0678..=0x0687
            | 0x069A..=0x06BF
            | 0x06C1..=0x06C2
            | 0x06CC
            | 0x06CE
            | 0x06D0..=0x06D1
            | 0x06FA..=0x06FC
            | 0x06FF
    ) {
        return ArabicJoinKind::DualJoining;
    }
    ArabicJoinKind::NonJoining
}

fn word_kashida_priority(first: char, second: char) -> u8 {
    if matches!(first, '\u{0633}' | '\u{0634}' | '\u{0635}' | '\u{0636}') {
        5
    } else if matches!(
        second,
        '\u{0629}' | '\u{0647}' | '\u{062F}' | '\u{0630}' | '\u{0631}' | '\u{0632}'
    ) {
        4
    } else if matches!(
        first,
        '\u{0637}'
            | '\u{0638}'
            | '\u{0639}'
            | '\u{063A}'
            | '\u{0641}'
            | '\u{0642}'
            | '\u{0643}'
            | '\u{0644}'
            | '\u{0645}'
    ) {
        3
    } else if matches!(second, '\u{0649}' | '\u{064A}' | '\u{06CC}' | '\u{0648}') {
        2
    } else {
        1
    }
}

/// Finds the highest-priority Arabic joining site in `word` and returns `(insert_byte_idx, priority)`.
fn best_kashida_insert_byte(word: &str) -> Option<(usize, u8)> {
    let mut prev: Option<(usize, char, ArabicJoinKind)> = None;
    let mut best: Option<(usize, u8)> = None;
    for (byte_idx, ch) in word.char_indices() {
        let kind = arabic_join_kind(ch);
        if kind == ArabicJoinKind::Transparent {
            continue;
        }
        if let Some((_, p_ch, p_kind)) = prev {
            if p_kind == ArabicJoinKind::DualJoining
                && matches!(
                    kind,
                    ArabicJoinKind::DualJoining | ArabicJoinKind::RightJoining
                )
            {
                // Avoid splitting obligatory Lam-Alef ligatures.
                let is_lam_alef = p_ch == '\u{0644}'
                    && matches!(
                        ch,
                        '\u{0622}' | '\u{0623}' | '\u{0625}' | '\u{0627}' | '\u{0671}'
                    );
                if !is_lam_alef {
                    let prio = word_kashida_priority(p_ch, ch);
                    if best.is_none_or(|(_, bp)| prio >= bp) {
                        best = Some((byte_idx, prio));
                    }
                }
            }
        }
        prev = Some((byte_idx, ch, kind));
    }
    best
}

/// Estimates Word's modern (`compat >= 15`) line-breaking kashida reserve for
/// `mediumKashida` (`level == 2`, 1.0x) and `highKashida` (`level == 3`, 1.5x).
fn arabic_kashida_line_reserve(
    line_tokens: &[AtomicToken],
    next_tok: &AtomicToken,
    kashida_level: u8,
) -> f64 {
    let scale = match kashida_level {
        2 => 1.0,
        3 => 1.5,
        _ => return 0.0,
    };
    let mut reserve = 0.0f64;
    let mut prev_joinable = false;
    let mut last_sp_w = 0.0f64;
    for tok in line_tokens.iter().chain(std::iter::once(next_tok)) {
        match tok {
            AtomicToken::Word {
                raw_text, rtl, ..
            } => {
                prev_joinable = *rtl && best_kashida_insert_byte(raw_text).is_some();
            }
            AtomicToken::Spaces {
                width_pt,
                space_count,
                ..
            } => {
                if *space_count > 0 {
                    let one_sp = width_pt / (*space_count as f64);
                    last_sp_w = one_sp;
                    if prev_joinable {
                        reserve += one_sp;
                    }
                }
                prev_joinable = false;
            }
            _ => {
                prev_joinable = false;
            }
        }
    }
    if prev_joinable && last_sp_w > 0.0 {
        reserve += last_sp_w;
    }
    reserve * scale
}

struct KashidaConnector {
    glyph_id: u16,
    advance_units: f64,
    metric_delta_em: f64,
}

fn confirm_kashida_site(
    seg: &ShapedSegment,
    left: &PositionedGlyph,
    right: &PositionedGlyph,
    left_ch: char,
    right_ch: char,
    pool: &FontPool,
) -> Option<KashidaConnector> {
    if left.y_offset_em.abs() > 1e-6 || right.y_offset_em.abs() > 1e-6 {
        return None;
    }
    if right.text_range.end != left.text_range.start
        || left.text_range.len() != left_ch.len_utf8()
        || right.text_range.len() != right_ch.len_utf8()
    {
        return None;
    }
    let loaded = pool.get(seg.face.font_id);
    let ttf = ttf_parser::Face::parse(&loaded.bytes, loaded.face_index).ok()?;
    let tatweel = ttf.glyph_index('\u{0640}')?;
    let bounds = ttf.glyph_bounding_box(tatweel)?;
    if bounds.x_min > 0 {
        return None;
    }
    let rb_face = rustybuzz::Face::from_slice(&loaded.bytes, loaded.face_index)?;

    let mut input_buf = [0u8; 16];
    let mut len = 0usize;
    for ch in [right_ch, '\u{0640}', left_ch] {
        len += ch.encode_utf8(&mut input_buf[len..]).len();
    }
    let input = std::str::from_utf8(&input_buf[..len]).ok()?;

    let mut buffer = rustybuzz::UnicodeBuffer::new();
    buffer.push_str(input);
    buffer.set_pre_context(seg.text.get(..right.text_range.start)?);
    buffer.set_post_context(seg.text.get(left.text_range.end..)?);
    buffer.set_direction(rustybuzz::Direction::RightToLeft);
    buffer.set_script(rustybuzz::script::ARABIC);
    buffer.set_flags(rustybuzz::BufferFlags::REMOVE_DEFAULT_IGNORABLES);
    let features = [rustybuzz::Feature::new(
        ttf_parser::Tag::from_bytes(b"kern"),
        1,
        ..,
    )];
    let shaped = rustybuzz::shape(&rb_face, &features, buffer);
    let [a, join, b] = shaped.glyph_infos() else {
        return None;
    };
    let [apos, jpos, bpos] = shaped.glyph_positions() else {
        return None;
    };
    let upem = f64::from(loaded.upem.max(1));
    let h_scale = f64::from(seg.style.text_scale_pct.clamp(10, 600)) / 100.0;
    let apos_adv_em = (f64::from(apos.x_advance) / upem) * h_scale;
    let apos_xoff_em = (f64::from(apos.x_offset) / upem) * h_scale;
    let bpos_xoff_em = (f64::from(bpos.x_offset) / upem) * h_scale;
    let metric_delta_em = left.x_advance_em - apos_adv_em;

    if a.glyph_id != left.glyph_id
        || b.glyph_id != right.glyph_id
        || join.glyph_id != u32::from(tatweel.0)
        || join.cluster as usize != right_ch.len_utf8()
        || jpos.x_advance <= 0
        || jpos.x_offset != 0
        || jpos.y_offset != 0
        || (apos_xoff_em - left.x_offset_em).abs() > 0.01
        || (bpos_xoff_em - right.x_offset_em).abs() > 0.01
        || apos.y_offset != 0
        || bpos.y_offset != 0
        || !(-0.18..=0.25).contains(&metric_delta_em)
        || i32::from(bounds.x_max) < jpos.x_advance
    {
        return None;
    }

    Some(KashidaConnector {
        glyph_id: tatweel.0,
        advance_units: f64::from(jpos.x_advance),
        metric_delta_em,
    })
}

/// Emits a justified RTL visual token slice with Arabic kashida elongation bars (`lowKashida`,
/// `mediumKashida`, `highKashida`), redistributing a portion of the inter-word justification
/// budget into confirmed intra-word tatweel joins without altering total line width or breaks.
#[allow(clippy::too_many_arguments)]
fn emit_rtl_kashida_tokens(
    ordered: &[AtomicToken],
    cur_x: &mut f64,
    delta_per_space: f64,
    total_spaces: usize,
    kashida_level: u8,
    compat_mode: i64,
    pool: &FontPool,
    items: &mut Vec<(f64, PlacedInline)>,
    metric_probe_items: &mut Vec<PlacedInline>,
) {
    let base_limit = match kashida_level {
        1 => 0.50,
        2 => 0.75,
        3 => 1.00,
        _ => 0.0,
    };
    let modern = compat_mode >= 15;
    let limit = base_limit * if modern { 2.0 } else { 1.0 };
    let budget = delta_per_space * (total_spaces as f64);

    if base_limit <= 0.0 || budget <= 0.05 {
        for tok in ordered {
            emit_token_items(tok, cur_x, delta_per_space, items, metric_probe_items);
        }
        return;
    }

    struct SiteCandidate {
        prio: u8,
        tok_idx: usize,
        seg_idx: usize,
        left_glyph_idx: usize,
        render_size_pt: f64,
        connector: KashidaConnector,
    }

    let mut sites: Vec<SiteCandidate> = Vec::new();
    let mut ref_size = 0.0f64;

    for (ti, tok) in ordered.iter().enumerate() {
        let AtomicToken::Word {
            rtl: true,
            segments,
            ..
        } = tok
        else {
            continue;
        };
        let mut word_best: Option<SiteCandidate> = None;
        for (si, seg) in segments.iter().enumerate() {
            if !seg.rtl || seg.glyphs.len() < 2 || seg.render_size_pt <= 0.0 {
                continue;
            }
            ref_size = ref_size.max(seg.render_size_pt);

            for gi in 0..seg.glyphs.len() - 1 {
                let left = &seg.glyphs[gi];
                let right = &seg.glyphs[gi + 1];
                let Some(l_slice) = seg.text.get(left.text_range.clone()) else {
                    continue;
                };
                let Some(r_slice) = seg.text.get(right.text_range.clone()) else {
                    continue;
                };
                let mut l_chars = l_slice.chars();
                let mut r_chars = r_slice.chars();
                let (Some(left_ch), None) = (l_chars.next(), l_chars.next()) else {
                    continue;
                };
                let (Some(right_ch), None) = (r_chars.next(), r_chars.next()) else {
                    continue;
                };
                let rk = arabic_join_kind(right_ch);
                let lk = arabic_join_kind(left_ch);
                if rk != ArabicJoinKind::DualJoining
                    || !matches!(lk, ArabicJoinKind::DualJoining | ArabicJoinKind::RightJoining)
                {
                    continue;
                }
                let is_lam_alef = right_ch == '\u{0644}'
                    && matches!(
                        left_ch,
                        '\u{0622}' | '\u{0623}' | '\u{0625}' | '\u{0627}' | '\u{0671}'
                    );
                if is_lam_alef {
                    continue;
                }
                let prio = word_kashida_priority(right_ch, left_ch);
                if word_best.as_ref().is_some_and(|b| b.prio >= prio) {
                    continue;
                }
                if let Some(connector) = confirm_kashida_site(seg, left, right, left_ch, right_ch, pool)
                {
                    word_best = Some(SiteCandidate {
                        prio,
                        tok_idx: ti,
                        seg_idx: si,
                        left_glyph_idx: gi,
                        render_size_pt: seg.render_size_pt,
                        connector,
                    });
                }
            }
        }
        if let Some(best) = word_best {
            sites.push(best);
        }
    }

    let min_extension = ref_size * if modern { 0.015 } else { 0.035 };
    if sites.is_empty() || ref_size <= 0.0 || budget < min_extension {
        for tok in ordered {
            emit_token_items(tok, cur_x, delta_per_space, items, metric_probe_items);
        }
        return;
    }

    let max_prio = sites.iter().map(|s| s.prio).max().unwrap_or(0);
    let (preferred, other): (Vec<SiteCandidate>, Vec<SiteCandidate>) = if modern {
        sites.into_iter().partition(|s| s.prio == max_prio)
    } else {
        (sites, Vec::new())
    };

    let mut remaining = budget;
    // Keyed by `(tok_idx, seg_idx)` -> `(left_glyph_idx, ins_width_pt, connector)`.
    let mut planned: std::collections::HashMap<(usize, usize), (usize, f64, KashidaConnector)> =
        std::collections::HashMap::new();

    for group in [preferred, other] {
        let count = ((remaining / min_extension).floor() as usize).min(group.len());
        if count == 0 {
            continue;
        }
        let share = remaining / (count as f64);
        for site in group.into_iter().take(count) {
            let ins_w = share.min(site.render_size_pt * limit);
            let delta_pt = site.connector.metric_delta_em * site.render_size_pt;
            let span_pt = ins_w + delta_pt;
            if ins_w > 0.02 && span_pt > 0.05 {
                remaining -= ins_w;
                planned.insert(
                    (site.tok_idx, site.seg_idx),
                    (site.left_glyph_idx, ins_w, site.connector),
                );
            }
        }
    }

    if planned.is_empty() {
        for tok in ordered {
            emit_token_items(tok, cur_x, delta_per_space, items, metric_probe_items);
        }
        return;
    }

    let eff_delta_sp = (remaining / (total_spaces as f64)).max(0.0);

    for (ti, tok) in ordered.iter().enumerate() {
        if let AtomicToken::Word { segments, .. } = tok {
            for (si, seg) in segments.iter().enumerate() {
                if let Some((gi, ins_w, conn)) = planned.get(&(ti, si)) {
                    let left_glyphs = seg.glyphs[..=*gi].to_vec();
                    let right_glyphs = seg.glyphs[*gi + 1..].to_vec();
                    let left_w: f64 = left_glyphs
                        .iter()
                        .map(|g| g.x_advance_em * seg.render_size_pt)
                        .sum();
                    let right_w: f64 = right_glyphs
                        .iter()
                        .map(|g| g.x_advance_em * seg.render_size_pt)
                        .sum();

                    let mut left_seg = seg.clone();
                    left_seg.glyphs = left_glyphs;
                    left_seg.width_pt = left_w;
                    metric_probe_items.push(PlacedInline::Text(left_seg.clone()));
                    items.push((*cur_x, PlacedInline::Text(left_seg)));
                    *cur_x += left_w;

                    let delta_pt = conn.metric_delta_em * seg.render_size_pt;
                    let span_pt = *ins_w + delta_pt;
                    items.push((
                        *cur_x,
                        PlacedInline::KashidaBar(PlacedKashidaBar {
                            font_id: seg.face.font_id,
                            glyph_id: conn.glyph_id,
                            width_pt: *ins_w,
                            render_size_pt: seg.render_size_pt,
                            baseline_shift_pt: seg.baseline_shift_pt,
                            scale_x_per_unit: span_pt / conn.advance_units,
                            x_shift_pt: -delta_pt,
                            color: seg.style.color,
                        }),
                    ));
                    *cur_x += *ins_w;

                    let mut right_seg = seg.clone();
                    right_seg.glyphs = right_glyphs;
                    right_seg.width_pt = right_w;
                    metric_probe_items.push(PlacedInline::Text(right_seg.clone()));
                    items.push((*cur_x, PlacedInline::Text(right_seg)));
                    *cur_x += right_w;
                } else {
                    let w = seg.width_pt;
                    metric_probe_items.push(PlacedInline::Text(seg.clone()));
                    items.push((*cur_x, PlacedInline::Text(seg.clone())));
                    *cur_x += w;
                }
            }
        } else {
            emit_token_items(tok, cur_x, eff_delta_sp, items, metric_probe_items);
        }
    }
}
