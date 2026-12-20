//! Native Word All Markup review margin pane, comment/format balloon cards,
//! dotted anchor connectors, 300-DPI print-scale transform, and overflow appendix.
//!
//! Runs 100% natively on `WordDocIR` + `FontPool` + `linebreak` + `krilla` with
//! zero dependency on Typst.

use std::collections::{BTreeSet, HashSet};

use crate::metrics::get_font_metrics;
use crate::revisions::{MarginCard, insert_soft_breaks, print_transform_pt};

use super::font_pool::FontPool;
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

/// Applies the review margin pane, balloon cards, connectors, print scaling,
/// and optional overflow `Comments` appendix to `pages` when any valid review
/// anchor rendered in the document.
pub(crate) fn apply_review_margin(
    ir: &WordDocIR,
    pages: &mut Vec<LaidOutPage>,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
) {
    if !ir.margin_comments.enabled() || pages.is_empty() {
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
    let body_font = if ir.default_body_font.trim().is_empty() {
        "Times New Roman"
    } else {
        ir.default_body_font.as_str()
    };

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

            // Pick the largest font size from `[balloon_size, 7.5, 6.5, 5.5]` that fits all cards.
            let mut trial_sizes = Vec::with_capacity(4);
            trial_sizes.push(balloon_size);
            for cand in [7.5, 6.5, 5.5] {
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
                let ideal_y = (item.anchor.y - 10.5).max(top_edge);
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
        append_overflow_pages(ir, pages, &overflow_ids, label_font, pool, math_measurer);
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

fn make_review_run_style(
    family: &str,
    size_pt: f64,
    bold: bool,
    color: RgbColor,
    rtl: bool,
) -> ResolvedRunStyle {
    let fm = get_font_metrics(Some(family), bold, false);
    ResolvedRunStyle {
        requested_family: family.to_owned(),
        resolved_family: family.to_owned(),
        east_asia_family: None,
        size_pt,
        bold,
        italic: false,
        underline: false,
        double_underline: false,
        strike: false,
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
        link_url: None,
        has_revision: false,
        win_ascent_ratio: fm.win_ascent_ratio,
        win_descent_ratio: fm.win_descent_ratio,
        word_single_ratio: fm.word_single_ratio,
        typo_ascent_ratio: fm.ascent_ratio,
        typo_descent_ratio: fm.descent_ratio,
    }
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

    let soft_body = insert_soft_breaks(&card.body);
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

    let line_top_edge = 0.95 * fs;
    let line_h = 0.95 * fs;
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
                    ops.push(DrawCmd::TextSegment {
                        x: inset_x + rel_x,
                        baseline_y,
                        seg,
                    });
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

    // Heading: "Comments" at 13pt bold Segoe UI.
    let heading_style = make_review_run_style("Segoe UI", 13.0, true, RgbColor::BLACK, false);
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
        let paras = card_entry_paragraphs(card, cid, 8.5, label_font, "Segoe UI");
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

fn translate_card_ops(ops: &[DrawCmd], dx: f64, dy: f64) -> Vec<DrawCmd> {
    ops.iter()
        .map(|cmd| match cmd {
            DrawCmd::TextSegment { x, baseline_y, seg } => DrawCmd::TextSegment {
                x: *x + dx,
                baseline_y: *baseline_y + dy,
                seg: seg.clone(),
            },
            other => other.clone(),
        })
        .collect()
}
