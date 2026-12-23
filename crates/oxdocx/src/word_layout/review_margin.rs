//! Native Word All Markup review margin pane, comment/format balloon cards,
//! dotted anchor connectors, 300-DPI print-scale transform, and overflow appendix.
//!
//! Runs 100% natively on `WordDocIR` + `FontPool` + `linebreak` + `krilla` with
//! zero dependency on Typst.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::metrics::get_font_metrics;
use crate::revisions::{MarginCard, insert_soft_breaks, print_transform_pt};

use super::font_pool::{FontId, FontPool};
use super::ir::*;
use super::linebreak::{MathMeasurer, PlacedInline, layout_paragraph_lines};
use super::paginator::{DrawCmd, LaidOutPage, PageScaleTransform};

const PANE_BG_COLOR: RgbColor = RgbColor {
    r: 0xF2,
    g: 0xF2,
    b: 0xF2,
};
const RESOLVED_TEXT_COLOR: RgbColor = RgbColor {
    r: 0xBF,
    g: 0xBF,
    b: 0xBF,
};

#[derive(Debug, Clone, Copy)]
struct PlacedAnchor {
    card_id: usize,
    x: f64,
    y: f64,
}

struct RenderedCard {
    card_id: usize,
    anchor: PlacedAnchor,
    height_pt: f64,
    text_ops: Vec<DrawCmd>,
}

pub(crate) fn collect_valid_bar_xs(ir: &WordDocIR) -> Vec<f64> {
    let mut valid_bar_xs: Vec<f64> = Vec::with_capacity(ir.sections.len() * 4);
    for s in &ir.sections {
        let ml = s.margins.left_pt;
        let gutter = s.margins.gutter_pt;
        let ml_gutter = ml + gutter;
        valid_bar_xs.push(ml - (ml * 0.5).clamp(8.0, 42.0) - 0.375);
        if gutter > 0.5 {
            valid_bar_xs.push(ml_gutter - (ml_gutter * 0.5).clamp(8.0, 42.0) - 0.375);
        }
        let sec_mirror = ir.settings.mirror_margins
            || (ir.settings.even_and_odd_headers
                && gutter > 0.0
                && (ml - gutter - s.margins.right_pt).abs() <= 0.5);
        if sec_mirror {
            let mr = s.margins.right_pt;
            let mr_gutter = mr + gutter;
            valid_bar_xs.push(mr - (mr * 0.5).clamp(8.0, 42.0) - 0.375);
            valid_bar_xs.push(s.page_width_pt - mr + (mr * 0.5).clamp(8.0, 42.0) - 0.375);
            if gutter > 0.5 {
                valid_bar_xs.push(mr_gutter - (mr_gutter * 0.5).clamp(8.0, 42.0) - 0.375);
                valid_bar_xs.push(s.page_width_pt - mr_gutter + (mr_gutter * 0.5).clamp(8.0, 42.0) - 0.375);
            }
            if ir.margin_comments.enabled() {
                valid_bar_xs.push(s.page_width_pt - mr + 3.0 - 0.375);
                if gutter > 0.5 {
                    valid_bar_xs.push(s.page_width_pt - mr_gutter + 3.0 - 0.375);
                }
            }
        }
    }
    valid_bar_xs
}

/// Applies the review margin pane, balloon cards, connectors, print scaling,
/// and optional overflow `Comments` appendix to `pages` when any valid review
/// anchor rendered in the document.
pub(crate) fn apply_review_margin(
    ir: &WordDocIR,
    pages: &mut Vec<LaidOutPage>,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
) {
    if pages.is_empty() {
        return;
    }
    let valid_bar_xs = collect_valid_bar_xs(ir);
    let mut line_metrics_cache: HashMap<FontId, (f64, f64, f64, f64)> = HashMap::new();
    for page in pages.iter_mut() {
        refine_revision_decorations(&mut page.bg_ops, pool, &mut line_metrics_cache);
        refine_revision_decorations(&mut page.ops, pool, &mut line_metrics_cache);
        refine_revision_decorations(&mut page.fg_ops, pool, &mut line_metrics_cache);
        merge_adjacent_change_bars(&mut page.ops, &valid_bar_xs);
    }
    if !ir.margin_comments.enabled() {
        return;
    }
    let cards = ir.margin_comments.cards();
    if cards.is_empty() {
        return;
    }

    // Collect every valid rendered review anchor from every page (and strip marker cmds).
    let mut page_anchors: Vec<Vec<PlacedAnchor>> = Vec::with_capacity(pages.len());
    let mut total_valid = 0usize;
    for page in pages.iter_mut() {
        let mut anchors = Vec::new();
        extract_anchors(&mut page.bg_ops, cards.len(), &mut anchors);
        extract_anchors(&mut page.ops, cards.len(), &mut anchors);
        extract_anchors(&mut page.fg_ops, cards.len(), &mut anchors);
        total_valid += anchors.len();
        page_anchors.push(anchors);
    }

    if total_valid == 0 {
        return;
    }

    let label_font = ir.margin_comments.label_font();
    let balloon_size = ir.margin_comments.balloon_size();
    let body_font = ir
        .margin_comments
        .body_font()
        .or_else(|| {
            let f = ir.default_body_font.trim();
            (!f.is_empty()).then_some(f)
        })
        .unwrap_or("Times New Roman");

    let mut overflow_ids: BTreeSet<usize> = BTreeSet::new();

    for (page_idx, page) in pages.iter_mut().enumerate() {
        let orig_w = page.width_pt;
        let orig_h = page.height_pt;
        let right_margin = page.odd_right_margin_pt;
        let extension = ir.margin_comments.page_width(orig_w, right_margin);
        if extension <= 0.0 {
            continue;
        }
        let transform = print_transform_pt(orig_w, orig_h, extension);
        let k = transform.map_or(1.0, |(scale, _, _)| scale);

        let body_right = orig_w - right_margin;
        let pane_left = body_right + 9.15;
        let pane_width = (orig_w + extension - pane_left).min(257.3);

        if pane_width > 0.0 {
            page.bg_ops.insert(
                0,
                DrawCmd::FillRect {
                    x: pane_left,
                    y: 0.0,
                    w: pane_width,
                    h: orig_h,
                    color: PANE_BG_COLOR,
                },
            );
        }

        let anchors = &mut page_anchors[page_idx];
        if !anchors.is_empty() && pane_width > 0.0 {
            anchors.sort_by(|a, b| {
                a.y.total_cmp(&b.y)
                    .then_with(|| a.x.total_cmp(&b.x))
                    .then_with(|| a.card_id.cmp(&b.card_id))
            });

            let side = pane_left + 16.67 / k;
            let card_width = (pane_left + pane_width - side - 3.4 / k).max(1.0);
            let top_edge = 10.0;
            let bottom_edge = orig_h - 10.0;
            let avail_h = (bottom_edge - top_edge).max(1.0);
            let gap = 0.72 / k;

            // Expand root thread anchors into individual cards sharing the root's anchor point.
            let mut unique_marks: Vec<(usize, PlacedAnchor)> = Vec::new();
            let mut seen: HashSet<usize> = HashSet::new();
            for &anchor in anchors.iter() {
                if !seen.insert(anchor.card_id) {
                    continue;
                }
                let root_card = &cards[anchor.card_id - 1];
                let count = root_card.thread_len.max(1);
                for cid in anchor.card_id..(anchor.card_id + count).min(cards.len() + 1) {
                    unique_marks.push((cid, anchor));
                }
            }

            // Pick the largest font size that fits all cards on the page without overflowing.
            let mut trial_sizes = Vec::with_capacity(9);
            trial_sizes.push(balloon_size);
            for cand in [8.5, 8.0, 7.5, 7.0, 6.5, 6.0, 5.5, 5.0] {
                if cand < balloon_size - 1e-4 {
                    trial_sizes.push(cand);
                }
            }

            let mut chosen_cards: Vec<RenderedCard> = Vec::new();
            let mut chosen_overflow: Vec<usize> = Vec::new();

            for fs in trial_sizes {
                let mut trial: Vec<RenderedCard> = Vec::new();
                let mut trial_overflow: Vec<usize> = Vec::new();
                let mut total = 0.0f64;

                for &(cid, anchor) in &unique_marks {
                    let card = &cards[cid - 1];
                    let (h, text_ops) = layout_card_contents(
                        card,
                        cid,
                        card_width,
                        fs,
                        k,
                        label_font,
                        body_font,
                        &ir.settings,
                        pool,
                        math_measurer,
                    );
                    let needed = if trial.is_empty() { h } else { total + gap + h };
                    if needed <= avail_h {
                        trial.push(RenderedCard {
                            card_id: cid,
                            anchor,
                            height_pt: h,
                            text_ops,
                        });
                        total = needed;
                    } else {
                        trial_overflow.push(cid);
                    }
                }
                chosen_cards = trial;
                chosen_overflow = trial_overflow;
                if chosen_overflow.is_empty() {
                    break;
                }
            }

            for cid in chosen_overflow {
                overflow_ids.insert(cid);
            }

            // Forward + backward non-overlapping vertical layout (matches MS Word / margin.typ).
            let n = chosen_cards.len();
            let mut ys = Vec::with_capacity(n);
            let mut cursor = top_edge;
            for item in &chosen_cards {
                let ideal_y = (item.anchor.y - 9.9).max(top_edge);
                let y = cursor.max(ideal_y);
                ys.push(y);
                cursor = y + item.height_pt + gap;
            }
            if n > 0 {
                let last_bottom = ys[n - 1] + chosen_cards[n - 1].height_pt;
                if last_bottom > bottom_edge {
                    let mut limit = bottom_edge;
                    for idx in (0..n).rev() {
                        let h = chosen_cards[idx].height_pt;
                        let y = ys[idx].min(limit - h).max(top_edge);
                        ys[idx] = y;
                        limit = y - gap;
                    }
                }
            }

            let elbow = pane_left - 3.5 / k;
            let radius = 2.4 / k;
            let stroke_w = 0.36 / k;
            let dot_milli = ((0.54 / k) * 1000.0).round().max(100.0) as u32;

            for (idx, item) in chosen_cards.into_iter().enumerate() {
                let card = &cards[item.card_id - 1];
                let y = ys[idx];
                let ink = RgbColor::parse_hex(if card.resolved {
                    card.border
                } else {
                    card.color
                })
                .unwrap_or(RgbColor::BLACK);
                let fill = RgbColor::parse_hex(card.fill).unwrap_or(RgbColor::WHITE);

                let dotted = BorderStroke {
                    width_pt: 0.18 / k,
                    color: ink,
                    dash: DashKind::Custom {
                        on_milli_pt: dot_milli,
                        off_milli_pt: dot_milli,
                    },
                    space_pt: 0.0,
                };

                let ax = item.anchor.x.min(elbow);
                let foot = item.anchor.y + 2.0;
                if ax < elbow {
                    page.fg_ops.push(DrawCmd::StrokeLine {
                        x1: ax,
                        y1: foot,
                        x2: elbow,
                        y2: foot,
                        stroke: dotted,
                    });
                }
                page.fg_ops.push(DrawCmd::StrokeLine {
                    x1: elbow,
                    y1: foot,
                    x2: side,
                    y2: y + 4.6 / k,
                    stroke: dotted,
                });

                page.fg_ops.push(DrawCmd::RoundedRect {
                    x: side,
                    y,
                    w: card_width,
                    h: item.height_pt,
                    radius,
                    fill: Some(fill),
                    stroke: Some(BorderStroke {
                        width_pt: stroke_w,
                        color: ink,
                        dash: DashKind::Solid,
                        space_pt: 0.0,
                    }),
                });

                let shifted_ops = translate_card_ops(&item.text_ops, side, y);
                page.fg_ops.push(DrawCmd::ClipRect {
                    x: side,
                    y,
                    w: card_width,
                    h: item.height_pt,
                    radius,
                    ops: shifted_ops,
                });
            }
        }

        if let Some((scale, offset_x_pt, offset_y_pt)) = transform {
            page.page_transform = Some(PageScaleTransform {
                scale,
                offset_x_pt,
                offset_y_pt,
                orig_width_pt: orig_w,
                orig_height_pt: orig_h,
            });
        }
    }

    if !overflow_ids.is_empty() {
        append_overflow_pages(ir, pages, &overflow_ids, label_font, body_font, pool, math_measurer);
    }
}

fn extract_anchors(cmds: &mut Vec<DrawCmd>, max_card_id: usize, out: &mut Vec<PlacedAnchor>) {
    let mut kept = Vec::with_capacity(cmds.len());
    for mut cmd in cmds.drain(..) {
        match &mut cmd {
            DrawCmd::ReviewAnchor { x, y, card_id } => {
                if *card_id >= 1 && *card_id <= max_card_id {
                    out.push(PlacedAnchor {
                        card_id: *card_id,
                        x: *x,
                        y: *y,
                    });
                }
                continue;
            }
            DrawCmd::RotatedGroup {
                pivot_x,
                pivot_y,
                ops,
                ..
            } => {
                let mut inner = Vec::new();
                extract_anchors(ops, max_card_id, &mut inner);
                for a in inner {
                    out.push(PlacedAnchor {
                        card_id: a.card_id,
                        x: *pivot_x,
                        y: *pivot_y,
                    });
                }
            }
            DrawCmd::ClipRect { ops, .. } => {
                extract_anchors(ops, max_card_id, out);
            }
            _ => {}
        }
        kept.push(cmd);
    }
    *cmds = kept;
}

fn make_review_run_style_rich(
    family: &str,
    size_pt: f64,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    color: RgbColor,
    rtl: bool,
) -> ResolvedRunStyle {
    let fm = get_font_metrics(Some(family), bold, italic);
    ResolvedRunStyle {
        requested_family: family.to_owned(),
        resolved_family: family.to_owned(),
        high_ansi_family: None,
        east_asia_family: None,
        size_pt,
        bold,
        italic,
        underline,
        double_underline: false,
        strike,
        double_strike: false,
        caps: false,
        small_caps: false,
        vert_align: VertAlignKind::Baseline,
        color,
        highlight: None,
        bg_color: None,
        tracking_pt: 0.0,
        cjk_extra_tracking_pt: 0.0,
        skip_doc_grid_char_delta: true,
        position_pt: 0.0,
        text_scale_pct: 100,
        kern_pt: 0.0,
        ligatures_mask: 0,
        rtl,
        lang: None,
        east_asia_lang: None,
        bidi_lang: None,
        emphasis_mark: EmphasisMarkKind::None,
        east_asian_combine: false,
        east_asian_combine_brackets: CombineBracketsKind::None,
        east_asian_vert: false,
        east_asian_vert_compress: false,
        link_url: None,
        has_revision: false,
        win_ascent_ratio: fm.win_ascent_ratio,
        win_descent_ratio: fm.win_descent_ratio,
        word_single_ratio: fm.word_single_ratio,
        ext_leading_ratio: fm.ext_leading_ratio,
        typo_ascent_ratio: fm.ascent_ratio,
        typo_descent_ratio: fm.descent_ratio,
    }
}

fn make_review_run_style(
    family: &str,
    size_pt: f64,
    bold: bool,
    color: RgbColor,
    rtl: bool,
) -> ResolvedRunStyle {
    make_review_run_style_rich(family, size_pt, bold, false, false, false, color, rtl)
}

fn build_card_paragraph_ir(inlines: Vec<InlineIR>, p_mark_style: ResolvedRunStyle, rtl: bool) -> ParagraphIR {
    ParagraphIR {
        style_id: None,
        align: if rtl { ParaAlign::Right } else { ParaAlign::Left },
        kashida_level: 0,
        bidi: rtl,
        ind_left_pt: 0.0,
        ind_right_pt: 0.0,
        ind_first_line_pt: 0.0,
        mirror_indents: false,
        space_before_pt: 0.0,
        space_after_pt: 0.0,
        before_auto: false,
        after_auto: false,
        contextual_spacing: false,
        direct_contextual_spacing: false,
        line_spacing: LineSpacingRule::Auto(1.0),
        keep_next: false,
        keep_lines: false,
        page_break_before: false,
        widow_control: false,
        suppress_hyphens: true,
        suppress_line_numbers: true,
        word_wrap: true,
        overflow_punct: false,
        kinsoku: true,
        top_line_punct: false,
        thai_distribute: false,
        snap_to_grid: false,
        adjust_right_ind: false,
        auto_space_de: false,
        auto_space_dn: false,
        doc_grid_line_pitch_pt: None,
        doc_grid_char_delta_pt: 0.0,
        character_grid_pitch_pt: None,
        in_table: true,
        outline_level: None,
        num_id: None,
        bg_color: None,
        borders: BoxBorders::default(),
        tabs: Vec::new(),
        hanging_tab_cleared: false,
        list_marker: None,
        frame_pr: None,
        p_mark_style,
        p_mark_hint_east_asia: false,
        inlines,
        anchored_images: Vec::new(),
        anchored_textboxes: Vec::new(),
        endnote_separator: None,
        is_endnote_body: false,
        is_vanished: false,
        is_compact_table_tail_candidate: false,
        has_explicit_ppr: false,
        has_change_bar: false,
        has_para_level_change_bar: false,
        has_direct_spacing_expansion: false,
        has_last_rendered_page_break: false,
        text_alignment_baseline: false,
        text_alignment_center: false,
    }
}

fn card_entry_paragraphs(
    card: &MarginCard,
    one_based_idx: usize,
    fs: f64,
    label_font: &str,
    body_font: &str,
) -> Vec<ParagraphIR> {
    let body_fill = if card.resolved {
        RESOLVED_TEXT_COLOR
    } else {
        RgbColor::BLACK
    };
    let body_style = make_review_run_style(body_font, fs, false, body_fill, card.rtl);

    let mut prefix_runs: Vec<InlineIR> = Vec::new();
    if card.kind == "format" {
        let accent = RgbColor::parse_hex(card.color).unwrap_or(RgbColor::BLACK);
        let fmt_style = make_review_run_style(body_font, fs, true, accent, card.rtl);
        prefix_runs.push(InlineIR::Text(TextRunIR {
            text: "Formatted: ".to_owned(),
            style: fmt_style,
        }));
    } else {
        let tag = if !card.initial.is_empty() {
            card.initial.as_str()
        } else {
            card.author.as_str()
        };
        let ntag = if !card.reply_tag.is_empty() {
            format!("{tag}{}", card.reply_tag)
        } else {
            let num = card.comment_thread_number.unwrap_or(one_based_idx);
            format!("{tag}{num}")
        };
        let lbl_style = make_review_run_style(label_font, fs, true, body_fill, false);
        prefix_runs.push(InlineIR::Text(TextRunIR {
            text: format!("Commented [{ntag}]:"),
            style: lbl_style,
        }));
    }

    if !card.rich_paragraphs.is_empty() && card.kind != "format" {
        let mut rich_lines: Vec<Vec<(String, ResolvedRunStyle)>> = Vec::new();
        for para_runs in &card.rich_paragraphs {
            let mut cur_line: Vec<(String, ResolvedRunStyle)> = Vec::new();
            for r in para_runs {
                let cleaned = insert_soft_breaks(&r.text.replace('\t', " ").replace('\r', ""));
                let run_color = if card.resolved {
                    RESOLVED_TEXT_COLOR
                } else {
                    r.color
                        .as_deref()
                        .and_then(RgbColor::parse_hex)
                        .unwrap_or(body_fill)
                };
                let run_font = r.font.as_deref().unwrap_or(body_font);
                let run_style = make_review_run_style_rich(
                    run_font,
                    fs,
                    r.bold,
                    r.italic,
                    r.underline,
                    r.strike,
                    run_color,
                    card.rtl,
                );
                let mut parts = cleaned.split('\n');
                if let Some(first_part) = parts.next() {
                    if !first_part.is_empty() {
                        cur_line.push((first_part.to_owned(), run_style.clone()));
                    }
                    for next_part in parts {
                        rich_lines.push(std::mem::take(&mut cur_line));
                        if !next_part.is_empty() {
                            cur_line.push((next_part.to_owned(), run_style.clone()));
                        }
                    }
                }
            }
            rich_lines.push(cur_line);
        }
        let mut out = Vec::with_capacity(rich_lines.len().max(1));
        if rich_lines.is_empty() {
            out.push(build_card_paragraph_ir(prefix_runs, body_style, card.rtl));
        } else {
            let mut first_inlines = prefix_runs;
            if !rich_lines[0].is_empty() {
                first_inlines.push(InlineIR::Text(TextRunIR {
                    text: " ".to_owned(),
                    style: body_style.clone(),
                }));
                for (text, style) in rich_lines[0].drain(..) {
                    first_inlines.push(InlineIR::Text(TextRunIR { text, style }));
                }
            }
            out.push(build_card_paragraph_ir(
                first_inlines,
                body_style.clone(),
                card.rtl,
            ));
            for line_runs in rich_lines.into_iter().skip(1) {
                let inlines = line_runs
                    .into_iter()
                    .map(|(text, style)| InlineIR::Text(TextRunIR { text, style }))
                    .collect();
                out.push(build_card_paragraph_ir(
                    inlines,
                    body_style.clone(),
                    card.rtl,
                ));
            }
        }
        return out;
    }

    let clean_body = card.body.replace('\t', " ").replace('\r', "");
    let soft_body = insert_soft_breaks(&clean_body);
    let raw_lines: Vec<&str> = if soft_body.is_empty() {
        Vec::new()
    } else {
        soft_body.split('\n').collect()
    };

    let mut out = Vec::with_capacity(raw_lines.len().max(1));
    if raw_lines.is_empty() {
        out.push(build_card_paragraph_ir(prefix_runs, body_style, card.rtl));
    } else {
        let mut first_inlines = prefix_runs;
        if card.kind != "format" && !raw_lines[0].is_empty() {
            first_inlines.push(InlineIR::Text(TextRunIR {
                text: " ".to_owned(),
                style: body_style.clone(),
            }));
        }
        if !raw_lines[0].is_empty() {
            first_inlines.push(InlineIR::Text(TextRunIR {
                text: raw_lines[0].to_owned(),
                style: body_style.clone(),
            }));
        }
        out.push(build_card_paragraph_ir(
            first_inlines,
            body_style.clone(),
            card.rtl,
        ));
        for line in &raw_lines[1..] {
            let inlines = if line.is_empty() {
                Vec::new()
            } else {
                vec![InlineIR::Text(TextRunIR {
                    text: (*line).to_owned(),
                    style: body_style.clone(),
                })]
            };
            out.push(build_card_paragraph_ir(
                inlines,
                body_style.clone(),
                card.rtl,
            ));
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn layout_card_contents(
    card: &MarginCard,
    one_based_idx: usize,
    card_width: f64,
    fs: f64,
    k: f64,
    label_font: &str,
    body_font: &str,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
) -> (f64, Vec<DrawCmd>) {
    let inset_x = 3.4 / k;
    let inset_top = 2.67 / k;
    let inset_bottom = 1.64 / k;
    let inner_w = (card_width - 2.0 * inset_x).max(4.0);

    let line_top_edge = 0.78 * fs;
    let line_h = 1.075 * fs;
    let par_spacing = 0.0;

    let paras = card_entry_paragraphs(card, one_based_idx, fs, label_font, body_font);
    let mut ops = Vec::new();
    let mut y = inset_top;

    for (p_idx, para) in paras.iter().enumerate() {
        if p_idx > 0 {
            y += par_spacing;
        }
        let lines = layout_paragraph_lines(para, inner_w, settings, pool, math_measurer, None);
        for line in lines {
            let baseline_y = y + line_top_edge;
            for (rel_x, item) in line.items {
                if let PlacedInline::Text(seg) = item {
                    let abs_x = inset_x + rel_x;
                    let w = seg.width_pt;
                    let st = seg.style.clone();
                    let rsz = seg.render_size_pt;
                    ops.push(DrawCmd::TextSegment {
                        x: abs_x,
                        baseline_y,
                        seg,
                    });
                    if st.underline && w > 0.1 {
                        let uy = baseline_y + rsz * 0.12;
                        ops.push(DrawCmd::StrokeLine {
                            x1: abs_x,
                            y1: uy,
                            x2: abs_x + w,
                            y2: uy,
                            stroke: BorderStroke {
                                width_pt: (rsz * 0.055).clamp(0.36, 1.5),
                                color: st.color,
                                dash: DashKind::Solid,
                                space_pt: 0.0,
                            },
                        });
                    }
                    if st.strike && w > 0.1 {
                        let sy = baseline_y - rsz * 0.26;
                        ops.push(DrawCmd::StrokeLine {
                            x1: abs_x,
                            y1: sy,
                            x2: abs_x + w,
                            y2: sy,
                            stroke: BorderStroke {
                                width_pt: (rsz * 0.052).clamp(0.36, 1.5),
                                color: st.color,
                                dash: DashKind::Solid,
                                space_pt: 0.0,
                            },
                        });
                    }
                }
            }
            y += line_h;
        }
    }

    let total_h = (y + inset_bottom).max(inset_top + line_h + inset_bottom);
    (total_h, ops)
}

fn append_overflow_pages(
    ir: &WordDocIR,
    pages: &mut Vec<LaidOutPage>,
    overflow_ids: &BTreeSet<usize>,
    label_font: &str,
    body_font: &str,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
) {
    let Some(last_sec) = ir.sections.last() else {
        return;
    };
    let orig_w = last_sec.page_width_pt;
    let orig_h = last_sec.page_height_pt;
    let ml = last_sec.margins.left_pt;
    let mr = last_sec.margins.right_pt;
    let mt = last_sec.margins.top_pt;
    let mb = last_sec.margins.bottom_pt;
    let content_w = (orig_w - ml - mr).max(72.0);
    let bottom_limit = (orig_h - mb).max(mt + 48.0);

    let extension = ir.margin_comments.page_width(orig_w, mr);
    let transform = if extension > 0.0 {
        print_transform_pt(orig_w, orig_h, extension)
    } else {
        None
    };
    let pane_left = (orig_w - mr) + 9.15;
    let pane_width = (orig_w + extension - pane_left).min(257.3);

    let make_page = || -> LaidOutPage {
        let mut bg_ops = Vec::new();
        if extension > 0.0 && pane_width > 0.0 {
            bg_ops.push(DrawCmd::FillRect {
                x: pane_left,
                y: 0.0,
                w: pane_width,
                h: orig_h,
                color: PANE_BG_COLOR,
            });
        }
        LaidOutPage {
            width_pt: orig_w,
            height_pt: orig_h,
            paper_fill: ir.paper_fill,
            bg_ops,
            ops: Vec::new(),
            fg_ops: Vec::new(),
            odd_right_margin_pt: mr,
            page_transform: transform.map(|(scale, offset_x_pt, offset_y_pt)| {
                PageScaleTransform {
                    scale,
                    offset_x_pt,
                    offset_y_pt,
                    orig_width_pt: orig_w,
                    orig_height_pt: orig_h,
                }
            }),
        }
    };

    let mut cur_page = make_page();
    let mut cur_y = mt;

    // Heading: "Comments" at 13pt bold in label font.
    let heading_style = make_review_run_style(label_font, 13.0, true, RgbColor::BLACK, false);
    let heading_para = build_card_paragraph_ir(
        vec![InlineIR::Text(TextRunIR {
            text: "Comments".to_owned(),
            style: heading_style.clone(),
        })],
        heading_style,
        false,
    );
    let heading_lines = layout_paragraph_lines(
        &heading_para,
        content_w,
        &ir.settings,
        pool,
        math_measurer,
        None,
    );
    for line in heading_lines {
        let baseline_y = cur_y + line.baseline_offset_pt;
        for (rel_x, item) in line.items {
            if let PlacedInline::Text(seg) = item {
                cur_page.ops.push(DrawCmd::TextSegment {
                    x: ml + rel_x,
                    baseline_y,
                    seg,
                });
            }
        }
        cur_y += line.height_pt;
    }
    cur_y += 5.0;

    let cards = ir.margin_comments.cards();
    for &cid in overflow_ids {
        let Some(card) = cards.get(cid.saturating_sub(1)) else {
            continue;
        };
        let paras = card_entry_paragraphs(card, cid, 8.5, label_font, body_font);
        for (p_idx, para) in paras.iter().enumerate() {
            if p_idx > 0 {
                cur_y += 5.0;
            }
            let lines =
                layout_paragraph_lines(para, content_w, &ir.settings, pool, math_measurer, None);
            for line in lines {
                if cur_y + line.height_pt > bottom_limit && cur_y > mt + 1.0 {
                    pages.push(cur_page);
                    cur_page = make_page();
                    cur_y = mt;
                }
                let baseline_y = cur_y + line.baseline_offset_pt;
                for (rel_x, item) in line.items {
                    if let PlacedInline::Text(seg) = item {
                        cur_page.ops.push(DrawCmd::TextSegment {
                            x: ml + rel_x,
                            baseline_y,
                            seg,
                        });
                    }
                }
                cur_y += line.height_pt;
            }
        }
        cur_y += 12.0;
    }

    pages.push(cur_page);
}

fn font_revision_line_ratios(
    font_id: FontId,
    pool: &FontPool,
    cache: &mut HashMap<FontId, (f64, f64, f64, f64)>,
) -> (f64, f64, f64, f64) {
    if let Some(&cached) = cache.get(&font_id) {
        return cached;
    }
    let loaded = pool.get(font_id);
    let upem = f64::from(loaded.upem.max(1));
    let mut u_pos = 0.140;
    let mut u_thick = 0.055;
    let mut s_pos = 0.235;
    let mut s_thick = 0.052;
    if let Ok(face) = ttf_parser::Face::parse(&loaded.bytes, loaded.face_index) {
        if let Some(um) = face.underline_metrics() {
            let t = (f64::from(um.thickness.max(1)) / upem).clamp(0.035, 0.14);
            let p = (-f64::from(um.position) / upem + 0.5 * t).clamp(0.06, 0.28);
            u_pos = p;
            u_thick = t;
        }
        if let Some(sm) = face.strikeout_metrics() {
            let t = (f64::from(sm.thickness.max(1)) / upem).clamp(0.035, 0.14);
            let p = (f64::from(sm.position) / upem - 0.5 * t).clamp(0.16, 0.36);
            s_pos = p;
            s_thick = t;
        }
    }
    let ratios = (u_pos, u_thick, s_pos, s_thick);
    cache.insert(font_id, ratios);
    ratios
}

fn refine_revision_decorations(
    cmds: &mut Vec<DrawCmd>,
    pool: &FontPool,
    cache: &mut HashMap<FontId, (f64, f64, f64, f64)>,
) {
    let mut deco_indices: Vec<usize> = Vec::new();
    let mut idx = 0usize;
    while idx < cmds.len() {
        match &mut cmds[idx] {
            DrawCmd::ClipRect { ops, .. } | DrawCmd::RotatedGroup { ops, .. } => {
                refine_revision_decorations(ops, pool, cache);
            }
            DrawCmd::TextSegment { baseline_y, seg, .. }
                if seg.style.underline
                    || seg.style.double_underline
                    || seg.style.strike
                    || seg.style.double_strike =>
            {
                let base_y = *baseline_y;
                let sz = seg.render_size_pt;
                let st_color = seg.style.color;
                let is_u = seg.style.underline && !seg.style.double_underline;
                let is_du = seg.style.double_underline;
                let is_s = seg.style.strike && !seg.style.double_strike;
                let is_ds = seg.style.double_strike;
                let (u_pos, u_thick, s_pos, s_thick) =
                    font_revision_line_ratios(seg.face.font_id, pool, cache);
                let mut du_seen = 0u8;
                let mut ds_seen = 0u8;
                let mut look = idx + 1;
                while look < cmds.len() && look <= idx + 4 {
                    if let DrawCmd::StrokeLine { y1, y2, stroke, .. } = &mut cmds[look]
                        && (*y1 - *y2).abs() < 0.01
                        && stroke.color == st_color
                    {
                        let mut matched = false;
                        if is_ds && *y1 < base_y {
                            let sep = (sz * 0.13).clamp(1.0, 2.2);
                            let sy = if ds_seen == 0 {
                                base_y - sz * s_pos + 0.45 * sep
                            } else {
                                base_y - sz * s_pos - 0.55 * sep
                            };
                            *y1 = sy;
                            *y2 = sy;
                            stroke.width_pt = (sz * s_thick * 0.85).clamp(0.36, 1.8);
                            ds_seen += 1;
                            matched = true;
                        } else if is_s && *y1 < base_y {
                            let sy = base_y - sz * s_pos;
                            *y1 = sy;
                            *y2 = sy;
                            stroke.width_pt = (sz * s_thick).clamp(0.36, 2.2);
                            matched = true;
                        } else if is_du && *y1 > base_y {
                            let sep = (sz * 0.13).clamp(1.1, 2.2);
                            let uy = if du_seen == 0 {
                                base_y + sz * u_pos - 0.25 * sep
                            } else {
                                base_y + sz * u_pos + 0.75 * sep
                            };
                            *y1 = uy;
                            *y2 = uy;
                            stroke.width_pt = (sz * u_thick * 0.52).clamp(0.32, 1.4);
                            du_seen += 1;
                            matched = true;
                        } else if is_u && *y1 > base_y {
                            let uy = base_y + sz * u_pos;
                            *y1 = uy;
                            *y2 = uy;
                            stroke.width_pt = (sz * u_thick).clamp(0.36, 2.5);
                            matched = true;
                        }
                        if matched {
                            deco_indices.push(look);
                        }
                        look += 1;
                    } else {
                        break;
                    }
                }
            }
            _ => {}
        }
        idx += 1;
    }

    if deco_indices.is_empty() {
        return;
    }

    // Convert refined text-decoration strokes to crisp filled rectangles and merge
    // horizontally adjacent segments on the same baseline (word + space + word) so
    // continuous revision underlines/strikethroughs match MS Word's FillRect geometry.
    let mut active_runs: Vec<(usize, f64, f64, f64, f64, RgbColor)> = Vec::new();
    let mut to_remove: Vec<bool> = vec![false; cmds.len()];
    for &di in &deco_indices {
        let DrawCmd::StrokeLine {
            x1,
            y1,
            x2,
            y2,
            stroke,
        } = cmds[di]
        else {
            continue;
        };
        if (y1 - y2).abs() >= 0.01 || stroke.width_pt <= 0.05 {
            continue;
        }
        let lx = x1.min(x2);
        let rx = x1.max(x2);
        let w = rx - lx;
        if w <= 0.05 {
            continue;
        }
        let h = stroke.width_pt;
        let top = y1 - h * 0.5;
        let color = stroke.color;

        if let Some(prev) = active_runs.iter_mut().rev().find(|p| {
            p.5 == color
                && (p.3 - top).abs() < 0.08
                && (p.4 - h).abs() < 0.08
                && lx <= p.2 + 0.75
                && rx >= p.1 - 0.75
        }) {
            prev.1 = prev.1.min(lx);
            prev.2 = prev.2.max(rx);
            let prev_idx = prev.0;
            let new_x = prev.1;
            let new_w = prev.2 - prev.1;
            if let DrawCmd::FillRect {
                x: px,
                w: pw,
                ..
            } = &mut cmds[prev_idx]
            {
                *px = new_x;
                *pw = new_w;
            }
            to_remove[di] = true;
        } else {
            cmds[di] = DrawCmd::FillRect {
                x: lx,
                y: top,
                w,
                h,
                color,
            };
            active_runs.push((di, lx, rx, top, h, color));
        }
    }

    if to_remove.iter().any(|&r| r) {
        let mut keep_idx = 0usize;
        cmds.retain(|_| {
            let keep = !to_remove[keep_idx];
            keep_idx += 1;
            keep
        });
    }
}

/// Merges vertically adjacent revision change bars on the same margin track when only
/// inter-paragraph spacing separates them (no intervening body text line), matching MS Word's
/// continuous change-bar rendering across consecutive revised paragraphs.
fn merge_adjacent_change_bars(ops: &mut Vec<DrawCmd>, valid_bar_xs: &[f64]) {
    if valid_bar_xs.is_empty() {
        return;
    }
    let is_bar = |cmd: &DrawCmd| -> Option<(f64, f64, f64)> {
        if let DrawCmd::FillRect { x, y, w, h, color } = cmd
            && *color == RgbColor::BLACK
            && (*w - 0.75).abs() < 0.005
            && *h > 1.5
            && valid_bar_xs.iter().any(|&bx| (*x - bx).abs() < 2.0)
        {
            Some((*x, *y, *y + *h))
        } else {
            None
        }
    };
    let mut bar_indices: Vec<(usize, f64, f64, f64)> = Vec::new();
    for (idx, cmd) in ops.iter().enumerate() {
        if let Some((x, y0, y1)) = is_bar(cmd) {
            bar_indices.push((idx, x, y0, y1));
        }
    }
    if bar_indices.len() < 2 {
        return;
    }

    // Collect vertical spans of all top-level text segments on the page to ensure we never
    // bridge across an unrevised intervening line of text.
    let mut text_bands: Vec<(f64, f64)> = Vec::new();
    fn collect_text_bands(cmds: &[DrawCmd], out: &mut Vec<(f64, f64)>) {
        for cmd in cmds {
            match cmd {
                DrawCmd::TextSegment { baseline_y, seg, .. } if !seg.text.trim().is_empty() => {
                    let top = *baseline_y - seg.render_size_pt * 0.75;
                    let bot = *baseline_y + seg.render_size_pt * 0.20;
                    out.push((top, bot));
                }
                DrawCmd::ClipRect { ops, .. } | DrawCmd::RotatedGroup { ops, .. } => {
                    collect_text_bands(ops, out);
                }
                _ => {}
            }
        }
    }
    collect_text_bands(ops, &mut text_bands);

    bar_indices.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.2.total_cmp(&b.2)));
    let mut merged_into: HashMap<usize, (f64, f64)> = HashMap::new();
    let mut drop_indices: HashSet<usize> = HashSet::new();

    let mut cur_idx = bar_indices[0].0;
    let mut cur_x = bar_indices[0].1;
    let mut cur_y0 = bar_indices[0].2;
    let mut cur_y1 = bar_indices[0].3;

    for &(idx, x, y0, y1) in bar_indices.iter().skip(1) {
        let same_track = (x - cur_x).abs() < 0.25;
        let gap = y0 - cur_y1;
        let can_bridge = same_track
            && gap <= 18.0
            && (gap <= 0.1
                || !text_bands
                    .iter()
                    .any(|&(tb0, tb1)| tb1 > cur_y1 + 0.5 && tb0 < y0 - 0.5));
        if can_bridge {
            cur_y1 = cur_y1.max(y1);
            merged_into.insert(cur_idx, (cur_y0, cur_y1));
            drop_indices.insert(idx);
        } else {
            cur_idx = idx;
            cur_x = x;
            cur_y0 = y0;
            cur_y1 = y1;
        }
    }

    if drop_indices.is_empty() {
        return;
    }
    for (idx, (y0, y1)) in merged_into {
        if let Some(DrawCmd::FillRect { y, h, .. }) = ops.get_mut(idx) {
            *y = y0;
            *h = (y1 - y0).max(0.5);
        }
    }
    let mut pos = 0usize;
    ops.retain(|_| {
        let keep = !drop_indices.contains(&pos);
        pos += 1;
        keep
    });
}

fn translate_card_ops(ops: &[DrawCmd], dx: f64, dy: f64) -> Vec<DrawCmd> {
    ops.iter()
        .map(|cmd| match cmd {
            DrawCmd::TextSegment { x, baseline_y, seg } => DrawCmd::TextSegment {
                x: *x + dx,
                baseline_y: *baseline_y + dy,
                seg: seg.clone(),
            },
            DrawCmd::StrokeLine {
                x1,
                y1,
                x2,
                y2,
                stroke,
            } => DrawCmd::StrokeLine {
                x1: *x1 + dx,
                y1: *y1 + dy,
                x2: *x2 + dx,
                y2: *y2 + dy,
                stroke: *stroke,
            },
            other => other.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CompileOptions;
    use crate::revisions::{CommentsMode, RevisionsMode};
    use crate::word_layout::extract::extract_docx_bytes_to_ir;
    use crate::word_layout::math_fallback::MathFallbackBank;
    use crate::word_layout::paginator::paginate_document;
    use crate::word_layout::shaper::shape_text_run;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    fn build_review_docx(body: &str, comments: &str) -> Vec<u8> {
        let document = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}<w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr></w:body></w:document>"#
        );
        let comments_xml = format!(
            r#"<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{comments}</w:comments>"#
        );
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, xml) in [
            ("word/document.xml", document.as_str()),
            ("word/comments.xml", comments_xml.as_str()),
        ] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(xml.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn sample_card(body: &str, reply_tag: &str) -> MarginCard {
        MarginCard {
            kind: "comment",
            comment_thread_number: Some(1),
            reply_tag: reply_tag.to_owned(),
            thread_len: 1,
            color: "D13438",
            border: "E6B4BF",
            fill: "F8DCDD",
            resolved: false,
            initial: "AZ".to_owned(),
            author: "Ada Zhang".to_owned(),
            date: "2026-11-12".to_owned(),
            rtl: false,
            body: body.to_owned(),
            rich_paragraphs: Vec::new(),
        }
    }

    #[test]
    fn card_entry_paragraphs_normalizes_tabs_and_cr_and_builds_reply_tag() {
        let card = sample_card("First\tline\r\nSecond\tline", "1R2");
        let paras = card_entry_paragraphs(&card, 1, 9.0, "Times New Roman", "Times New Roman");
        assert_eq!(paras.len(), 2);
        let first_text: String = paras[0]
            .inlines
            .iter()
            .filter_map(|inl| match inl {
                InlineIR::Text(tr) => Some(tr.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(first_text, "Commented [AZ1R2]: First line");
        let second_text: String = paras[1]
            .inlines
            .iter()
            .filter_map(|inl| match inl {
                InlineIR::Text(tr) => Some(tr.text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(second_text, "Second line");
    }

    #[test]
    fn layout_card_contents_uses_centered_baseline_and_line_advance() {
        let card = sample_card("Line one\nLine two", "1");
        let mut pool = FontPool::new(&[]);
        let mut math_bank = MathFallbackBank::new_native(15);
        let settings = WordLayoutSettings::default();
        let fs = 9.0;
        let k = 0.75;
        let (h, ops) = layout_card_contents(
            &card,
            1,
            180.0,
            fs,
            k,
            "Times New Roman",
            "Times New Roman",
            &settings,
            &mut pool,
            &mut math_bank,
        );
        let mut baselines: Vec<f64> = ops
            .iter()
            .filter_map(|cmd| match cmd {
                DrawCmd::TextSegment { baseline_y, .. } => Some(*baseline_y),
                _ => None,
            })
            .collect();
        baselines.dedup_by(|a, b| (*a - *b).abs() < 1e-4);
        assert_eq!(baselines.len(), 2);
        let expected_y0 = 2.67 / k + 0.78 * fs;
        assert!((baselines[0] - expected_y0).abs() < 1e-4);
        assert!(((baselines[1] - baselines[0]) - 1.075 * fs).abs() < 1e-4);
        let expected_h = 2.67 / k + 2.0 * (1.075 * fs) + 1.64 / k;
        assert!((h - expected_h).abs() < 1e-4);
    }

    #[test]
    fn refine_revision_decorations_applies_opentype_metrics_recursively() {
        let mut pool = FontPool::new(&[]);
        let mut style = make_review_run_style("Times New Roman", 12.0, false, RgbColor { r: 0xD1, g: 0x34, b: 0x38 }, false);
        style.underline = true;
        style.strike = true;
        let seg = shape_text_run(&mut pool, "Revised", &style, false)
            .into_iter()
            .next()
            .expect("shaped text segment");
        let stroke = BorderStroke {
            width_pt: 0.72,
            color: style.color,
            dash: DashKind::Solid,
            space_pt: 0.0,
        };
        let mut cmds = vec![
            DrawCmd::ClipRect {
                x: 72.0,
                y: 90.0,
                w: 200.0,
                h: 40.0,
                radius: 0.0,
                ops: vec![
                    DrawCmd::TextSegment {
                        x: 72.0,
                        baseline_y: 110.0,
                        seg: seg.clone(),
                    },
                    DrawCmd::StrokeLine {
                        x1: 72.0,
                        y1: 110.0 + 1.32,
                        x2: 120.0,
                        y2: 110.0 + 1.32,
                        stroke,
                    },
                    DrawCmd::StrokeLine {
                        x1: 72.0,
                        y1: 110.0 - 3.36,
                        x2: 120.0,
                        y2: 110.0 - 3.36,
                        stroke,
                    },
                ],
            },
        ];

        let mut cache = HashMap::new();
        let (u_pos, u_thick, s_pos, s_thick) =
            font_revision_line_ratios(seg.face.font_id, &pool, &mut cache);
        refine_revision_decorations(&mut cmds, &pool, &mut cache);

        match &cmds[0] {
            DrawCmd::ClipRect { ops, .. } => {
                match &ops[1] {
                    DrawCmd::FillRect { y, h, .. } => {
                        let exp_h = (12.0 * u_thick).clamp(0.36, 2.5);
                        assert!(((*y + *h * 0.5) - (110.0 + 12.0 * u_pos)).abs() < 1e-4);
                        assert!((*h - exp_h).abs() < 1e-4);
                    }
                    _ => panic!("expected underline FillRect"),
                }
                match &ops[2] {
                    DrawCmd::FillRect { y, h, .. } => {
                        let exp_h = (12.0 * s_thick).clamp(0.36, 2.2);
                        assert!(((*y + *h * 0.5) - (110.0 - 12.0 * s_pos)).abs() < 1e-4);
                        assert!((*h - exp_h).abs() < 1e-4);
                    }
                    _ => panic!("expected strike FillRect"),
                }
            }
            _ => panic!("expected ClipRect"),
        }
    }

    #[test]
    fn apply_review_margin_places_pane_cards_connectors_and_print_transform() {
        let body = r#"<w:p>
            <w:commentRangeStart w:id="1"/>
            <w:ins w:id="2" w:author="Ada Zhang"><w:r><w:t>Tracked phrase</w:t></w:r></w:ins>
            <w:commentRangeEnd w:id="1"/>
            <w:r><w:commentReference w:id="1"/></w:r>
        </w:p>"#;
        let comments = r#"<w:comment w:id="1" w:author="Ada Zhang" w:initials="AZ">
            <w:p><w:r><w:t>Review note body.</w:t></w:r></w:p>
        </w:comment>"#;
        let bytes = build_review_docx(body, comments);
        let opts = CompileOptions {
            revisions: RevisionsMode::Markup,
            comments: CommentsMode::Margin,
            ..Default::default()
        };
        let ir = extract_docx_bytes_to_ir(&bytes, &opts).unwrap();
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let paginated = paginate_document(&ir, &mut pool, &mut math_bank);

        assert_eq!(paginated.pages.len(), 1);
        let page = &paginated.pages[0];
        assert!(page.page_transform.is_some(), "margin comments must apply print scale transform");
        assert!(
            page.bg_ops.iter().any(|cmd| matches!(cmd, DrawCmd::FillRect { color, .. } if *color == PANE_BG_COLOR)),
            "review pane backdrop must be placed in bg_ops"
        );
        assert!(
            page.fg_ops.iter().any(|cmd| matches!(cmd, DrawCmd::RoundedRect { .. })),
            "comment card rounded rect must be emitted in fg_ops"
        );
        assert!(
            page.fg_ops.iter().any(|cmd| matches!(cmd, DrawCmd::StrokeLine { stroke, .. } if matches!(stroke.dash, DashKind::Custom { .. }))),
            "dotted anchor connector must be emitted in fg_ops"
        );
        assert!(
            page.ops.iter().all(|cmd| !matches!(cmd, DrawCmd::ReviewAnchor { .. })),
            "ReviewAnchor markers must be consumed"
        );
    }

    #[test]
    fn rich_comment_runs_render_bold_italic_color_and_hyperlink_underline_in_cards() {
        let body = r#"<w:p>
            <w:commentRangeStart w:id="1"/>
            <w:r><w:t>Target</w:t></w:r>
            <w:commentRangeEnd w:id="1"/>
            <w:r><w:commentReference w:id="1"/></w:r>
        </w:p>"#;
        let comments = r#"<w:comment w:id="1" w:author="Ada Zhang" w:initials="AZ">
            <w:p>
                <w:r><w:rPr><w:b/><w:color w:val="214E78"/></w:rPr><w:t>Check </w:t></w:r>
                <w:r><w:rPr><w:i/><w:strike/></w:rPr><w:t>old </w:t></w:r>
                <w:hyperlink><w:r><w:t>spec</w:t></w:r></w:hyperlink>
            </w:p>
        </w:comment>"#;
        let bytes = build_review_docx(body, comments);
        let opts = CompileOptions {
            revisions: RevisionsMode::Markup,
            comments: CommentsMode::Margin,
            ..Default::default()
        };
        let ir = extract_docx_bytes_to_ir(&bytes, &opts).unwrap();
        assert_eq!(ir.margin_comments.cards().len(), 1);
        let rich = &ir.margin_comments.cards()[0].rich_paragraphs;
        assert_eq!(rich.len(), 1);
        assert_eq!(rich[0].len(), 3);
        assert!(rich[0][0].bold && rich[0][0].color.as_deref() == Some("214E78"));
        assert!(rich[0][1].italic && rich[0][1].strike);
        assert!(rich[0][2].underline && rich[0][2].color.as_deref() == Some("0563C1"));

        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let paginated = paginate_document(&ir, &mut pool, &mut math_bank);
        let clip_ops = paginated.pages[0]
            .fg_ops
            .iter()
            .find_map(|cmd| match cmd {
                DrawCmd::ClipRect { ops, .. } => Some(ops),
                _ => None,
            })
            .expect("rendered comment card ClipRect");
        let stroke_count = clip_ops
            .iter()
            .filter(|cmd| matches!(cmd, DrawCmd::StrokeLine { .. }))
            .count();
        assert!(
            stroke_count >= 2,
            "expected both strike and hyperlink underline strokes inside card, got {stroke_count}"
        );
    }

    #[test]
    fn author_prescan_registers_format_change_author_and_empty_vanish_skips_change_bar() {
        let body = r#"<w:p>
            <w:r><w:rPr><w:b/><w:rPrChange w:id="1" w:author="First Author"><w:rPr/></w:rPrChange></w:rPr><w:t>Styled</w:t></w:r>
        </w:p>
        <w:p>
            <w:ins w:id="2" w:author="Second Author"><w:r><w:t>Added</w:t></w:r></w:ins>
        </w:p>
        <w:p>
            <w:pPr><w:rPr><w:vanish/><w:del w:id="3" w:author="Second Author"/></w:rPr></w:pPr>
        </w:p>"#;
        let bytes = build_review_docx(body, "");
        let opts = CompileOptions {
            revisions: RevisionsMode::Markup,
            comments: CommentsMode::Hide,
            ..Default::default()
        };
        let ir = extract_docx_bytes_to_ir(&bytes, &opts).unwrap();
        let blocks = &ir.sections[0].blocks;
        // Second Author must receive author index 1 (blue #0078D4), not index 0 (red).
        let BlockIR::Paragraph(p1) = &blocks[1] else {
            panic!("expected paragraph");
        };
        let ins_color = p1.inlines.iter().find_map(|i| match i {
            InlineIR::Text(t) if t.text.contains("Added") => Some(t.style.color),
            _ => None,
        });
        assert_eq!(ins_color, Some(RgbColor { r: 0x00, g: 0x78, b: 0xD4 }));
        let BlockIR::Paragraph(p2) = &blocks[2] else {
            panic!("expected vanished paragraph");
        };
        assert!(!p2.has_change_bar, "empty vanished paragraph must not emit change bar");
        assert!(p2.is_vanished, "empty vanished paragraph must remain collapsed");
    }

    #[test]
    fn merge_adjacent_change_bars_bridges_empty_gap_and_stops_at_unrevised_text() {
        let mut pool = FontPool::new(&[]);
        let style = make_review_run_style("Times New Roman", 11.0, false, RgbColor::BLACK, false);
        let seg = shape_text_run(&mut pool, "Unrevised body line", &style, false)
            .into_iter()
            .next()
            .expect("shaped segment");
        let bar_x = 36.0 - 0.375;
        let mut ops = vec![
            DrawCmd::FillRect {
                x: bar_x,
                y: 80.0,
                w: 0.75,
                h: 13.0,
                color: RgbColor::BLACK,
            },
            DrawCmd::FillRect {
                x: bar_x,
                y: 96.0,
                w: 0.75,
                h: 13.0,
                color: RgbColor::BLACK,
            },
            DrawCmd::TextSegment {
                x: 72.0,
                baseline_y: 120.0,
                seg,
            },
            DrawCmd::FillRect {
                x: bar_x,
                y: 125.0,
                w: 0.75,
                h: 13.0,
                color: RgbColor::BLACK,
            },
        ];

        merge_adjacent_change_bars(&mut ops, &[bar_x]);

        let bars: Vec<(f64, f64)> = ops
            .iter()
            .filter_map(|cmd| match cmd {
                DrawCmd::FillRect { x, y, w, h, .. }
                    if (*x - bar_x).abs() < 0.01 && (*w - 0.75).abs() < 0.005 =>
                {
                    Some((*y, *y + *h))
                }
                _ => None,
            })
            .collect();
        assert_eq!(bars.len(), 2, "only the gap without intervening text must merge");
        assert!((bars[0].0 - 80.0).abs() < 1e-4 && (bars[0].1 - 109.0).abs() < 1e-4);
        assert!((bars[1].0 - 125.0).abs() < 1e-4 && (bars[1].1 - 138.0).abs() < 1e-4);
    }
}
