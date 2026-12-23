//! Native streaming Microsoft Word paginator:
//! - Section & multi-column page geometry (`nextPage`, `continuous`, `oddPage`, `evenPage`)
//! - Word inter-paragraph spacing collapse, `doNotUseHTMLParagraphAutoSpacing`, and `contextualSpacing`
//! - `keepNext`, `keepLines`, `pageBreakBefore`, and 2-line `widowControl`
//! - Table grid layout with `gridSpan`, `vMerge` (`restart`/`continue`), `vAlign`, `trHeight`,
//!   cell shading/borders, and multi-page `tblHeader` repetition
//! - Two-phase running headers/footers (`default`, `first`, `even`) with live `PAGE` / `NUMPAGES`
//!   fields and automatic body margin expansion

use std::collections::HashMap;

use super::font_pool::FontPool;
use super::ir::*;
use super::linebreak::{
    FieldEvalContext, FloatExclusion, LaidOutLine, MathMeasurer, PageNumFormat, PlacedInline,
    layout_paragraph_lines, layout_paragraph_lines_from_token, layout_paragraph_lines_with_floats,
    layout_paragraph_lines_with_floats_from_token, paragraph_inline_token_offsets,
};
use super::shaper::ShapedSegment;

/// Flat vector/glyph/image drawing command in page coordinates (top-left origin, points).
#[derive(Debug, Clone)]
pub enum DrawCmd {
    FillRect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        color: RgbColor,
    },
    StrokeLine {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        stroke: BorderStroke,
    },
    TextSegment {
        x: f64,
        baseline_y: f64,
        seg: ShapedSegment,
    },
    /// Stretched vector outline of a single glyph (used for Arabic kashida elongation bars).
    StretchedGlyph {
        x: f64,
        baseline_y: f64,
        font_id: super::font_pool::FontId,
        glyph_id: u16,
        render_size_pt: f64,
        scale_x_per_unit: f64,
        x_shift_pt: f64,
        color: RgbColor,
    },
    Image {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        image_id: usize,
        crop: Option<ImageCropRect>,
        flip_h: bool,
        flip_v: bool,
        opacity: f32,
    },
    MathBox {
        x: f64,
        y: f64,
        math_id: usize,
    },
    RotatedGroup {
        pivot_x: f64,
        pivot_y: f64,
        angle_deg: f64,
        ops: Vec<DrawCmd>,
    },
    /// Filled and/or stroked rounded rectangle (used for review margin comment balloons).
    RoundedRect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        radius: f64,
        fill: Option<RgbColor>,
        stroke: Option<BorderStroke>,
    },
    /// Clipped drawing group bounded by a rounded rectangle.
    ClipRect {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        radius: f64,
        ops: Vec<DrawCmd>,
    },
    /// Zero-width review/comment anchor recorded during pagination and consumed by `review_margin`.
    ReviewAnchor {
        x: f64,
        y: f64,
        card_id: usize,
    },
}

/// Optional page-wide print-scale transform (used by Word's All Markup review margin).
#[derive(Debug, Clone, Copy)]
pub struct PageScaleTransform {
    pub scale: f64,
    pub offset_x_pt: f64,
    pub offset_y_pt: f64,
    pub orig_width_pt: f64,
    pub orig_height_pt: f64,
}

/// A finalized physical PDF page ready for `krilla` serialization.
#[derive(Debug, Clone)]
pub struct LaidOutPage {
    pub width_pt: f64,
    pub height_pt: f64,
    pub paper_fill: Option<RgbColor>,
    /// Background layer (`behindDoc="1"` drawings and textboxes, drawn before body text).
    pub bg_ops: Vec<DrawCmd>,
    /// Normal document flow layer (text, tables, inline images, headers/footers, footnotes).
    pub ops: Vec<DrawCmd>,
    /// Foreground layer (`behindDoc="0"` floating drawings/textboxes, drawn on top of flow text).
    pub fg_ops: Vec<DrawCmd>,
    /// Section right margin in points (used for review-pane gutter sizing).
    pub odd_right_margin_pt: f64,
    /// Optional 300-DPI Word review print transform scaling logical content + pane onto paper.
    pub page_transform: Option<PageScaleTransform>,
}

/// PDF `/Outlines` bookmark entry recorded during pagination.
#[derive(Debug, Clone)]
pub struct PlacedOutlineEntry {
    pub level: u8,
    pub title: String,
    pub page_index: usize,
    pub y_pt: f64,
}

/// Complete pagination output for a [`WordDocIR`].
#[derive(Debug, Clone)]
pub struct PaginatedDocument {
    pub pages: Vec<LaidOutPage>,
    pub outlines: Vec<PlacedOutlineEntry>,
}

#[derive(Clone)]
struct PreparedFootnote {
    items: Vec<CellFlowItem>,
    total_h: f64,
    first_space_before_pt: f64,
    last_space_after_pt: f64,
}

type FootnoteCache = std::collections::HashMap<(i64, i64), PreparedFootnote>;

#[derive(Clone)]
struct PlacedFootnoteEntry {
    fid: i64,
    items: Vec<CellFlowItem>,
    total_h: f64,
    first_space_before_pt: f64,
    last_space_after_pt: f64,
    is_continuation: bool,
}

#[derive(Clone)]
struct PageFootnotesState {
    ids: Vec<i64>,
    entries: Vec<PlacedFootnoteEntry>,
    overflow: Vec<PlacedFootnoteEntry>,
    flushed_pages: Vec<(usize, Vec<i64>, f64)>,
    reserved_h: f64,
    sep_height_pt: f64,
    sep_rule_offset_pt: f64,
    sep_bidi: bool,
    sep_indent_pt: f64,
    cont_notice_reserve_pt: f64,
    active_cols: Vec<(f64, f64)>,
    active_cols_sep: bool,
}

/// Balances footnote items across `num_cols >= 2` columns, returning `(max_col_height, col_assignments)`
/// where each entry in `col_assignments[c]` is `(entry_idx, item_idx, item_advance_h)`.
fn balance_footnote_items(
    entries: &[&PlacedFootnoteEntry],
    extra_pfs: &[&PreparedFootnote],
    num_cols: usize,
) -> (f64, Vec<Vec<(usize, usize, f64)>>) {
    let mut flat: Vec<(usize, usize, f64)> = Vec::new();
    for (ei, e) in entries.iter().enumerate() {
        let n = e.items.len();
        if n == 0 {
            continue;
        }
        let base_y = if e.is_continuation { e.items[0].y_pt } else { 0.0 };
        for (ii, it) in e.items.iter().enumerate() {
            let adv = if ii + 1 < n {
                (e.items[ii + 1].y_pt - it.y_pt).max(it.height_pt)
            } else {
                (e.total_h - (it.y_pt - base_y)).max(it.height_pt)
            };
            flat.push((ei, ii, adv));
        }
    }
    let base_e = entries.len();
    for (k, pf) in extra_pfs.iter().enumerate() {
        let n = pf.items.len();
        for (ii, it) in pf.items.iter().enumerate() {
            let adv = if ii + 1 < n {
                (pf.items[ii + 1].y_pt - it.y_pt).max(it.height_pt)
            } else {
                (pf.total_h - it.y_pt).max(it.height_pt)
            };
            flat.push((base_e + k, ii, adv));
        }
    }
    if flat.is_empty() {
        return (0.0, vec![Vec::new(); num_cols]);
    }
    let total_h: f64 = flat.iter().map(|x| x.2).sum();
    let max_item: f64 = flat.iter().map(|x| x.2).fold(0.0, f64::max);
    let fits = |limit: f64| -> bool {
        let mut col = 0usize;
        let mut y = 0.0f64;
        for &(_, _, h) in &flat {
            if y > 0.0 && y + h > limit + 0.05 {
                col += 1;
                if col >= num_cols {
                    return false;
                }
                y = 0.0;
            }
            if h > limit + 0.05 {
                return false;
            }
            y += h;
        }
        true
    };
    let mut lo = max_item;
    let mut hi = total_h;
    for _ in 0..24 {
        let mid = (lo + hi) * 0.5;
        if fits(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let limit = hi + 0.05;
    let mut cols: Vec<Vec<(usize, usize, f64)>> = vec![Vec::new(); num_cols];
    let mut col = 0usize;
    let mut y = 0.0f64;
    let mut max_h = 0.0f64;
    for item in flat {
        if y > 0.0 && y + item.2 > limit && col + 1 < num_cols {
            max_h = max_h.max(y);
            col += 1;
            y = 0.0;
        }
        y += item.2;
        cols[col].push(item);
    }
    max_h = max_h.max(y);
    (max_h, cols)
}

impl PageFootnotesState {
    fn new(
        sep_height_pt: f64,
        sep_rule_offset_pt: f64,
        sep_bidi: bool,
        sep_indent_pt: f64,
        cont_notice_reserve_pt: f64,
    ) -> Self {
        Self {
            ids: Vec::new(),
            entries: Vec::new(),
            overflow: Vec::new(),
            flushed_pages: Vec::new(),
            reserved_h: 0.0,
            sep_height_pt,
            sep_rule_offset_pt,
            sep_bidi,
            sep_indent_pt,
            cont_notice_reserve_pt,
            active_cols: Vec::new(),
            active_cols_sep: false,
        }
    }

    fn sync_page_layout(&mut self, bind: Option<&PageFurnitureBinding>) {
        if let Some(b) = bind {
            self.active_cols = b.fn_cols.clone();
            self.active_cols_sep = b.fn_cols_sep;
        } else {
            self.active_cols.clear();
            self.active_cols_sep = false;
        }
    }

    fn recompute_reserved_h(&mut self) {
        if self.entries.is_empty() {
            self.reserved_h = 0.0;
            return;
        }
        let body_h = if self.active_cols.len() >= 2 {
            let refs: Vec<&PlacedFootnoteEntry> = self.entries.iter().collect();
            balance_footnote_items(&refs, &[], self.active_cols.len()).0
        } else {
            let mut sum = 0.0f64;
            let mut prev_after = 0.0f64;
            for (ei, e) in self.entries.iter().enumerate() {
                if ei > 0 && !e.is_continuation {
                    sum += (e.first_space_before_pt - prev_after).max(0.0);
                }
                sum += e.total_h;
                prev_after = e.last_space_after_pt;
            }
            sum
        };
        self.reserved_h = self.sep_height_pt + self.cont_notice_reserve_pt + body_h;
    }

    fn measure_new_delta(&self, fids: &[i64], w_key: i64, cache: &FootnoteCache) -> f64 {
        if fids.is_empty() {
            return 0.0;
        }
        if self.active_cols.len() >= 2 {
            let mut new_pfs: Vec<&PreparedFootnote> = Vec::new();
            let mut seen_local: Vec<i64> = Vec::new();
            for &fid in fids {
                if self.ids.contains(&fid) || seen_local.contains(&fid) {
                    continue;
                }
                if let Some(pf) = cache.get(&(fid, w_key)) {
                    new_pfs.push(pf);
                    seen_local.push(fid);
                }
            }
            if new_pfs.is_empty() {
                return 0.0;
            }
            let refs: Vec<&PlacedFootnoteEntry> = self.entries.iter().collect();
            let new_body_h = balance_footnote_items(&refs, &new_pfs, self.active_cols.len()).0;
            let new_total = self.sep_height_pt + self.cont_notice_reserve_pt + new_body_h;
            return (new_total - self.reserved_h).max(0.0);
        }
        let mut delta = 0.0;
        let mut count_on_page = self.entries.len();
        let mut prev_after = self.entries.last().map_or(0.0, |e| e.last_space_after_pt);
        let mut seen_local: Vec<i64> = Vec::new();
        for &fid in fids {
            if self.ids.contains(&fid) || seen_local.contains(&fid) {
                continue;
            }
            if let Some(pf) = cache.get(&(fid, w_key)) {
                if count_on_page == 0 {
                    delta += self.sep_height_pt + self.cont_notice_reserve_pt;
                } else {
                    delta += (pf.first_space_before_pt - prev_after).max(0.0);
                }
                delta += pf.total_h;
                prev_after = pf.last_space_after_pt;
                count_on_page += 1;
                seen_local.push(fid);
            }
        }
        delta
    }

    /// Minimum height needed on the current page if multi-line footnotes in `fids` are allowed to
    /// split across the page boundary (keeping at least 1..=2 opening lines per Word's rules).
    fn measure_splittable_min_delta(
        &self,
        fids: &[i64],
        w_key: i64,
        cache: &FootnoteCache,
    ) -> Option<f64> {
        let mut new_pfs: Vec<&PreparedFootnote> = Vec::new();
        let mut seen_local: Vec<i64> = Vec::new();
        for &fid in fids {
            if self.ids.contains(&fid) || seen_local.contains(&fid) {
                continue;
            }
            if let Some(pf) = cache.get(&(fid, w_key)) {
                new_pfs.push(pf);
                seen_local.push(fid);
            }
        }
        if !new_pfs.iter().any(|pf| pf.items.len() >= 2) {
            return None;
        }
        let mut min_d = if self.entries.is_empty() {
            self.sep_height_pt + self.cont_notice_reserve_pt
        } else {
            0.0
        };
        let last_idx = new_pfs.len() - 1;
        for (i, pf) in new_pfs.iter().enumerate() {
            if i < last_idx || pf.items.len() < 2 {
                min_d += pf.total_h;
            } else {
                let keep = if pf.items.len() >= 4 && pf.items[0].widow_group.is_some() {
                    2
                } else {
                    1
                };
                let last_keep = &pf.items[keep - 1];
                min_d += (last_keep.y_pt + last_keep.height_pt).min(pf.total_h);
            }
        }
        Some(min_d)
    }

    fn commit_new(&mut self, fids: &[i64], w_key: i64, cache: &FootnoteCache) {
        self.commit_new_with_budget(fids, w_key, cache, f64::INFINITY);
    }

    fn commit_new_with_budget(
        &mut self,
        fids: &[i64],
        w_key: i64,
        cache: &FootnoteCache,
        max_extra_h: f64,
    ) {
        let mut used_extra = 0.0f64;
        for &fid in fids {
            if self.ids.contains(&fid) {
                continue;
            }
            let Some(pf) = cache.get(&(fid, w_key)) else {
                continue;
            };
            let sep_extra = if self.entries.is_empty() {
                self.sep_height_pt + self.cont_notice_reserve_pt
            } else {
                let prev_after = self.entries.last().map_or(0.0, |e| e.last_space_after_pt);
                (pf.first_space_before_pt - prev_after).max(0.0)
            };
            let avail_for_this = max_extra_h - used_extra - sep_extra;
            if pf.total_h <= avail_for_this + 0.25 || pf.items.len() < 2 {
                self.reserved_h += sep_extra + pf.total_h;
                used_extra += sep_extra + pf.total_h;
                self.ids.push(fid);
                self.entries.push(PlacedFootnoteEntry {
                    fid,
                    items: pf.items.clone(),
                    total_h: pf.total_h,
                    first_space_before_pt: pf.first_space_before_pt,
                    last_space_after_pt: pf.last_space_after_pt,
                    is_continuation: false,
                });
                continue;
            }

            // Split this multi-line footnote at the line boundary fitting `avail_for_this`,
            // honoring `<w:widowControl/>` (never leave a lone widow line on the continuation page).
            let mut fit_cnt = 0usize;
            for (k, it) in pf.items.iter().enumerate() {
                if it.y_pt + it.height_pt <= avail_for_this + 0.25 {
                    fit_cnt = k + 1;
                } else {
                    break;
                }
            }
            if fit_cnt == 0 {
                fit_cnt = 1;
            }
            if fit_cnt < pf.items.len() {
                let rem = pf.items.len() - fit_cnt;
                let has_wc = pf.items[fit_cnt - 1].widow_group.is_some();
                if has_wc && rem == 1 && fit_cnt >= 3 {
                    fit_cnt -= 1;
                } else if has_wc && fit_cnt == 1 && pf.items.len() >= 4 {
                    // Only 1 orphan line fits; still keep 1 line so the reference stays on-page.
                }
            }
            if fit_cnt >= pf.items.len() {
                self.reserved_h += sep_extra + pf.total_h;
                used_extra += sep_extra + pf.total_h;
                self.ids.push(fid);
                self.entries.push(PlacedFootnoteEntry {
                    fid,
                    items: pf.items.clone(),
                    total_h: pf.total_h,
                    first_space_before_pt: pf.first_space_before_pt,
                    last_space_after_pt: pf.last_space_after_pt,
                    is_continuation: false,
                });
            } else {
                let head_items = pf.items[..fit_cnt].to_vec();
                let last_head = &head_items[fit_cnt - 1];
                let head_h = (last_head.y_pt + last_head.height_pt).max(1.0);
                let tail_items = pf.items[fit_cnt..].to_vec();
                let tail_base_y = tail_items[0].y_pt;
                let last_tail = tail_items.last().unwrap();
                let tail_h = (pf.total_h - tail_base_y)
                    .max(last_tail.y_pt + last_tail.height_pt - tail_base_y)
                    .max(1.0);
                self.reserved_h += sep_extra + head_h;
                used_extra += sep_extra + head_h;
                self.ids.push(fid);
                self.entries.push(PlacedFootnoteEntry {
                    fid,
                    items: head_items,
                    total_h: head_h,
                    first_space_before_pt: pf.first_space_before_pt,
                    last_space_after_pt: 0.0,
                    is_continuation: false,
                });
                self.overflow.push(PlacedFootnoteEntry {
                    fid,
                    items: tail_items,
                    total_h: tail_h,
                    first_space_before_pt: 0.0,
                    last_space_after_pt: pf.last_space_after_pt,
                    is_continuation: true,
                });
            }
        }
        if self.active_cols.len() >= 2 && !self.entries.is_empty() {
            self.recompute_reserved_h();
        }
    }

    fn flush(
        &mut self,
        pages: &mut [LaidOutPage],
        bindings: &mut [PageFurnitureBinding],
        body_bottom_y: f64,
    ) {
        if self.entries.is_empty() || pages.is_empty() {
            self.ids.clear();
            self.entries.clear();
            self.reserved_h = 0.0;
        } else {
            let page = pages.last_mut().unwrap();
            let bind = bindings.last_mut().unwrap();
            let fn_cols = if bind.fn_cols.len() >= 2 {
                bind.fn_cols.clone()
            } else {
                Vec::new()
            };
            let fn_cols_sep = bind.fn_cols_sep;
            if fn_cols.len() >= 2 {
                let refs: Vec<&PlacedFootnoteEntry> = self.entries.iter().collect();
                let (bal_h, col_assign) = balance_footnote_items(&refs, &[], fn_cols.len());
                self.reserved_h = self.sep_height_pt + self.cont_notice_reserve_pt + bal_h;
                bind.ops_before_fn_len = Some(page.ops.len());
                bind.fn_reserved_on_page = self.reserved_h;
                let fn_x = fn_cols[0].0;
                let max_rule_w = fn_cols[0].1.max(36.0);
                let sep_top_y = (body_bottom_y - self.reserved_h).max(0.0);
                let rule_y = sep_top_y + self.sep_rule_offset_pt;
                let is_cont_page = self.entries.first().is_some_and(|e| e.is_continuation);
                let rule_w = if is_cont_page {
                    max_rule_w
                } else {
                    144.0_f64.min(max_rule_w)
                };
                let rx1 = if self.sep_bidi {
                    fn_x + (max_rule_w - rule_w).max(0.0)
                } else {
                    fn_x + self.sep_indent_pt.min((max_rule_w - rule_w).max(0.0))
                };
                page.ops.push(DrawCmd::StrokeLine {
                    x1: rx1,
                    y1: rule_y,
                    x2: rx1 + rule_w,
                    y2: rule_y,
                    stroke: BorderStroke {
                        width_pt: 0.6,
                        color: RgbColor::BLACK,
                        dash: DashKind::Solid,
                        space_pt: 0.0,
                    },
                });
                let area_top = sep_top_y + self.sep_height_pt;
                let mut used_cols = 0usize;
                for (ci, items_in_col) in col_assign.iter().enumerate() {
                    if items_in_col.is_empty() {
                        continue;
                    }
                    used_cols = ci + 1;
                    let col_x = fn_cols[ci].0;
                    let mut cy = area_top;
                    for &(ei, ii, adv) in items_in_col {
                        let it = &self.entries[ei].items[ii];
                        if it.has_revision {
                            page.ops.push(DrawCmd::FillRect {
                                x: bind.change_bar_x - 0.375,
                                y: cy,
                                w: 0.75,
                                h: it.height_pt,
                                color: RgbColor::BLACK,
                            });
                        }
                        let mut tr = translate_cmds(&it.ops, col_x, cy - it.y_pt);
                        page.ops.append(&mut tr);
                        cy += adv;
                    }
                }
                if fn_cols_sep && used_cols >= 2 && bal_h > 1.0 {
                    let sep_count = used_cols.saturating_sub(1).min(fn_cols.len().saturating_sub(1));
                    for ci in 0..sep_count {
                        let x_l = fn_cols[ci].0 + fn_cols[ci].1;
                        let x_r = fn_cols[ci + 1].0;
                        let sep_x = (x_l + x_r) * 0.5;
                        page.ops.push(DrawCmd::StrokeLine {
                            x1: sep_x,
                            y1: area_top,
                            x2: sep_x,
                            y2: area_top + bal_h,
                            stroke: BorderStroke {
                                width_pt: 0.5,
                                color: RgbColor::BLACK,
                                dash: DashKind::Solid,
                                space_pt: 0.0,
                            },
                        });
                    }
                }
                self.entries.clear();
                let page_idx = pages.len() - 1;
                self.flushed_pages.push((page_idx, std::mem::take(&mut self.ids), sep_top_y));
                self.reserved_h = 0.0;
            } else {
                bind.ops_before_fn_len = Some(page.ops.len());
                bind.fn_reserved_on_page = self.reserved_h;
                let fn_x = bind.margin_left_pt;
                let max_rule_w = (page.width_pt - fn_x - bind.margin_right_pt).max(36.0);
                let sep_top_y = (body_bottom_y - self.reserved_h).max(0.0);
                let rule_y = sep_top_y + self.sep_rule_offset_pt;
                let is_cont_page = self.entries.first().is_some_and(|e| e.is_continuation);
                let rule_w = if is_cont_page {
                    max_rule_w
                } else {
                    144.0_f64.min(max_rule_w)
                };
                let rx1 = if self.sep_bidi {
                    fn_x + (max_rule_w - rule_w).max(0.0)
                } else {
                    fn_x + self.sep_indent_pt.min((max_rule_w - rule_w).max(0.0))
                };
                page.ops.push(DrawCmd::StrokeLine {
                    x1: rx1,
                    y1: rule_y,
                    x2: rx1 + rule_w,
                    y2: rule_y,
                    stroke: BorderStroke {
                        width_pt: 0.6,
                        color: RgbColor::BLACK,
                        dash: DashKind::Solid,
                        space_pt: 0.0,
                    },
                });
                let mut fy = sep_top_y + self.sep_height_pt;
                let mut prev_after = 0.0f64;
                for (ei, entry) in self.entries.drain(..).enumerate() {
                    if ei > 0 && !entry.is_continuation {
                        fy += (entry.first_space_before_pt - prev_after).max(0.0);
                    }
                    let base_y = if entry.is_continuation {
                        entry.items.first().map_or(0.0, |it| it.y_pt)
                    } else {
                        0.0
                    };
                    for it in &entry.items {
                        if it.has_revision {
                            page.ops.push(DrawCmd::FillRect {
                                x: bind.change_bar_x - 0.375,
                                y: fy - base_y + it.y_pt,
                                w: 0.75,
                                h: it.height_pt,
                                color: RgbColor::BLACK,
                            });
                        }
                        let mut tr = translate_cmds(&it.ops, fn_x, fy - base_y);
                        page.ops.append(&mut tr);
                    }
                    fy += entry.total_h;
                    prev_after = entry.last_space_after_pt;
                }
                let page_idx = pages.len() - 1;
                self.flushed_pages.push((page_idx, std::mem::take(&mut self.ids), sep_top_y));
                self.reserved_h = 0.0;
            }
        }
        // Seed any split footnote tails onto the upcoming page.
        if !self.overflow.is_empty() {
            let mut ovf = std::mem::take(&mut self.overflow);
            self.reserved_h = self.sep_height_pt + self.cont_notice_reserve_pt;
            for e in ovf.drain(..) {
                self.reserved_h += e.total_h;
                if !self.ids.contains(&e.fid) {
                    self.ids.push(e.fid);
                }
                self.entries.push(e);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct AnchorPageOrigin {
    origin_x_pt: f64,
    even_mirrored: bool,
    origin_y_pt: f64,
    body_top_y_pt: f64,
    page_width_pt: f64,
    page_height_pt: f64,
    margin_top_pt: f64,
    margin_bottom_pt: f64,
}

impl AnchorPageOrigin {
    fn local_x(self, rel: AnchorRelH, align: Option<ParaAlign>, width: f64, dx: f64, band: f64) -> f64 {
        // The running story starts at its text margin. Side-margin anchors
        // refer to the physical bands outside that story on the current page.
        resolve_anchor_x(
            rel,
            dx,
            align,
            width,
            self.page_width_pt,
            self.origin_x_pt,
            (self.page_width_pt - self.origin_x_pt - band).max(0.0),
            self.origin_x_pt,
            band,
            self.even_mirrored,
        ) - self.origin_x_pt
    }

    fn aligned_y(self, rel: AnchorRelV, align: CellVAlign, height: f64, dy: f64, para_y: f64) -> f64 {
        // Page and margin bands use the same geometry in the body and both
        // running stories. Convert the page position back to story coordinates.
        if !matches!(rel, AnchorRelV::Paragraph | AnchorRelV::Line) {
            return resolve_anchor_y(
                rel,
                dy,
                Some(align),
                height,
                self.page_height_pt,
                self.margin_top_pt,
                self.margin_bottom_pt,
                self.body_top_y_pt,
                self.page_height_pt - self.margin_bottom_pt,
                para_y + self.origin_y_pt,
            ) - self.origin_y_pt;
        }
        let free = (self.page_height_pt - self.origin_y_pt).max(72.0) - height;
        para_y + dy + match align {
            CellVAlign::Center => free * 0.5,
            CellVAlign::Bottom => free,
            CellVAlign::Top => 0.0,
        }
    }
}

fn change_bar_x_for_binding(
    sec: &SectionIR,
    binding: Option<&PageFurnitureBinding>,
    mirror_margins: bool,
) -> f64 {
    let cur_ml = binding.map_or(sec.margins.left_pt, |b| b.margin_left_pt);
    let cur_mr = binding.map_or(sec.margins.right_pt, |b| b.margin_right_pt);
    let is_even = binding.is_some_and(|b| b.logical_page_number.is_multiple_of(2));
    let has_review_pane = binding.is_some_and(|b| b.has_review_pane);
    if mirror_margins && !is_even {
        // MS Word default "Outside border": on odd pages of mirrored spreads,
        // the outside margin is the right margin. When the right-hand review pane
        // is open, Word places the bar in the strip between body right and pane left
        // instead of inside the shaded comment strip.
        if has_review_pane {
            sec.page_width_pt - cur_mr + 3.0
        } else {
            sec.page_width_pt - cur_mr + (cur_mr * 0.5).clamp(8.0, 42.0)
        }
    } else {
        cur_ml - (cur_ml * 0.5).clamp(8.0, 42.0)
    }
}

#[derive(Clone)]
struct PageFurnitureBinding {
    sec_idx: usize,
    is_first_in_sec: bool,
    suppress_hf: bool,
    logical_page_number: usize,
    margin_left_pt: f64,
    margin_right_pt: f64,
    hf_margin_left_pt: f64,
    hf_margin_right_pt: f64,
    header_dist_pt: f64,
    footer_dist_pt: f64,
    v_align: SectionVAlign,
    body_top_y: f64,
    body_bottom_y: f64,
    content_bottom_y: f64,
    fn_reserved_on_page: f64,
    ops_before_fn_len: Option<usize>,
    has_continuous_continuation: bool,
    has_review_pane: bool,
    change_bar_x: f64,
    fn_cols: Vec<(f64, f64)>,
    fn_cols_sep: bool,
}

#[derive(Clone)]
struct BlockSpacingMeta {
    is_table: bool,
    style_id: Option<String>,
    num_id: Option<i64>,
    space_before_pt: f64,
    space_after_pt: f64,
    before_auto: bool,
    after_auto: bool,
    contextual_spacing: bool,
    direct_contextual_spacing: bool,
}

enum PreparedBlock<'a> {
    Paragraph {
        ir: &'a ParagraphIR,
        lines: Vec<LaidOutLine>,
        meta: BlockSpacingMeta,
        /// Pre-wrapped lines and minimum vertical drop-cap span when this paragraph immediately
        /// follows a `DropCapKind::Drop` paragraph (used for accurate balanced-column estimation).
        drop_cap_balance: Option<(Vec<LaidOutLine>, f64)>,
    },
    Table {
        ir: &'a TableIR,
        table: PreparedTable,
        meta: BlockSpacingMeta,
    },
}

#[derive(Clone, Copy)]
struct ColumnRegionState {
    top_y: f64,
    max_y: f64,
    max_y_with_after: f64,
    used_cols: usize,
    sec_page_idx: usize,
    balance_target: Option<(usize, f64)>,
}

impl ColumnRegionState {
    fn new(top_y: f64, balance_target: Option<(usize, f64)>) -> Self {
        Self {
            top_y,
            max_y: top_y,
            max_y_with_after: top_y,
            used_cols: 0,
            sec_page_idx: 0,
            balance_target,
        }
    }

    fn effective_col_bottom_y(&self, cur_col_idx: usize, num_cols: usize, body_bottom_y: f64) -> f64 {
        if let Some((bp, target_h)) = self.balance_target {
            if self.sec_page_idx == bp && cur_col_idx + 1 < num_cols {
                return (self.top_y + target_h).min(body_bottom_y);
            }
        }
        body_bottom_y
    }

    fn record_y(&mut self, cur_col_idx: usize, y: f64) {
        self.max_y = self.max_y.max(y);
        self.max_y_with_after = self.max_y_with_after.max(y);
        self.used_cols = self.used_cols.max(cur_col_idx + 1);
    }

    fn record_y_with_after(&mut self, cur_col_idx: usize, y: f64, after_pt: f64) {
        self.max_y = self.max_y.max(y);
        self.max_y_with_after = self.max_y_with_after.max(y + after_pt.max(0.0));
        self.used_cols = self.used_cols.max(cur_col_idx + 1);
    }

    fn emit_separators_if_needed(
        &self,
        page: &mut LaidOutPage,
        sec: &SectionIR,
        bind: &PageFurnitureBinding,
    ) {
        if !sec.cols_sep || sec.cols_num < 2 || self.max_y <= self.top_y + 1.0 {
            return;
        }
        let cur_cols = compute_section_columns(sec, bind.margin_left_pt, bind.margin_right_pt);
        if cur_cols.len() < 2 {
            return;
        }
        let sep_count = self
            .used_cols
            .saturating_sub(1)
            .min(cur_cols.len().saturating_sub(1));
        for ci in 0..sep_count {
            let x_l = cur_cols[ci].0 + cur_cols[ci].1;
            let x_r = cur_cols[ci + 1].0;
            let sep_x = (x_l + x_r) * 0.5;
            page.ops.push(DrawCmd::StrokeLine {
                x1: sep_x,
                y1: self.top_y,
                x2: sep_x,
                y2: self.max_y,
                stroke: BorderStroke {
                    width_pt: 0.5,
                    color: RgbColor::BLACK,
                    dash: DashKind::Solid,
                    space_pt: 0.0,
                },
            });
        }
    }
}

#[derive(Clone)]
struct PageFrameCheckpoint {
    page_count: usize,
    start_b_idx: usize,
    start_token: usize,
    cur_col_idx: usize,
    cur_y: f64,
    body_top_y: f64,
    body_bottom_y: f64,
    at_col_top: bool,
    is_first_page_of_sec: bool,
    page_started_by_auto_overflow: bool,
    suppress_next_para_gap: bool,
    prev_meta: Option<BlockSpacingMeta>,
    col_region: ColumnRegionState,
    fn_state: PageFootnotesState,
    live_balanced_page: Option<usize>,
    logical_page_counter: usize,
    ops_len: usize,
    bg_ops_len: usize,
    fg_ops_len: usize,
    outlines_len: usize,
    bind_content_bottom_y: f64,
    line_num_next: u32,
    line_num_last_page_idx: usize,
    line_num_last_sec_idx: usize,
    page_exclusions: Vec<FloatExclusion>,
    float_tbl_boxes_len: usize,
    anchor_boxes_len: usize,
}

#[derive(Clone)]
struct CellFlowItem {
    y_pt: f64,
    height_pt: f64,
    /// Paragraph `w:after` spacing attached to the final line of a breakable cell paragraph
    /// (MS Word keeps explicit list/inline-image `space_after` bound to the line when deciding
    /// whether a split table row fits at the bottom of a page, without shifting intra-page `y`).
    trailing_after_pt: f64,
    ops: Vec<DrawCmd>,
    /// Cell-top-anchored background commands (e.g. `behindDoc="1"` shapes inside vertically
    /// aligned cells) that must not shift with `<w:vAlign w:val="center|bottom"/>`.
    unaligned_bg_ops: Vec<DrawCmd>,
    /// Page-fragment-anchored (`relativeFrom="page"` with `layoutInCell="1"`) background and
    /// foreground commands inside split table cells: positioned relative to the cell slice top on
    /// the page where this item lands rather than subtracting the cumulative `base_y` offset.
    page_rel_bg_ops: Vec<DrawCmd>,
    page_rel_fg_ops: Vec<DrawCmd>,
    /// Minimum cell-slice inner height required on the landing page to accommodate wrapping
    /// `page_rel` anchors (e.g. signature boxes anchored to a multi-page cell's trailing fragment).
    page_rel_min_bottom_pt: f64,
    referenced_footnotes: Vec<i64>,
    /// `(para_idx, line_idx, total_lines)` when `widowControl` is enabled on a multi-line paragraph.
    widow_group: Option<(u32, usize, usize)>,
    /// Paragraph identifier when `<w:keepLines/>` protects a multi-line cell paragraph under Word 2013+.
    keep_lines_group: Option<u32>,
    /// Paragraph `<w:keepNext/>` binding to the following block inside a table cell under Word 2013+.
    keep_with_next: bool,
    has_revision: bool,
}

#[derive(Clone)]
struct PreparedTable {
    table_x_offset: f64,
    total_width_pt: f64,
    total_height_pt: f64,
    floating: Option<FloatingTablePrIR>,
    has_cell_frame_pr: bool,
    cell_frame_pr: Option<FramePrIR>,
    cell_spacing_pt: f64,
    tbl_borders: BoxBorders,
    outer_top_compound_bdr_pt: f64,
    outer_bottom_compound_bdr_pt: f64,
    inside_h: Option<BorderStroke>,
    rows: Vec<PreparedTableRow>,
}

#[derive(Clone)]
struct PreparedTableRow {
    is_header: bool,
    cant_split: bool,
    keep_with_next: bool,
    height_rule: RowHeightRule,
    height_pt: f64,
    /// Minimum vertical floor reserved for an opening row slice (including `atLeast` `trHeight`,
    /// cell margins, and horizontal borders under Word 2010+).
    min_height_floor_pt: f64,
    cell_spacing_pt: f64,
    has_change_bar: bool,
    has_row_level_change_bar: bool,
    cells: Vec<PreparedTableCell>,
    referenced_footnotes: Vec<i64>,
}

#[derive(Clone)]
struct PreparedTableCell {
    grid_col: usize,
    col_span: usize,
    x_offset_pt: f64,
    width_pt: f64,
    effective_height_pt: f64,
    v_merge: VMergeKind,
    v_merge_end_row: usize,
    bg_color: Option<RgbColor>,
    borders: BoxBorders,
    own_bottom_border_pt: f64,
    content_height_pt: f64,
    v_align: CellVAlign,
    text_direction: CellTextDirection,
    margins: CellMargins,
    collapsed_bdr_h_pt: f64,
    items: Vec<CellFlowItem>,
    rotated_ops: Vec<DrawCmd>,
}

/// Paginates an entire [`WordDocIR`] into positioned [`LaidOutPage`]s.
pub fn paginate_document(
    doc: &WordDocIR,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
) -> PaginatedDocument {
    if doc.sections.iter().any(|s| s.text_direction.is_vertical()) {
        let mut rotated_doc = doc.clone();
        let mut orig_dirs: Vec<(f64, f64, CellTextDirection)> =
            Vec::with_capacity(doc.sections.len());
        for sec in &mut rotated_doc.sections {
            orig_dirs.push((sec.page_width_pt, sec.page_height_pt, sec.text_direction));
            if sec.text_direction.is_vertical() {
                let ow = sec.page_width_pt;
                let oh = sec.page_height_pt;
                let m = sec.margins;
                sec.page_width_pt = oh;
                sec.page_height_pt = ow;
                sec.margins = match sec.text_direction {
                    CellTextDirection::TbRl => PageMargins {
                        top_pt: m.right_pt,
                        bottom_pt: m.left_pt,
                        left_pt: m.top_pt,
                        right_pt: m.bottom_pt,
                        ..m
                    },
                    CellTextDirection::BtLr => PageMargins {
                        top_pt: m.left_pt,
                        bottom_pt: m.right_pt,
                        left_pt: m.bottom_pt,
                        right_pt: m.top_pt,
                        ..m
                    },
                    _ => m,
                };
                sec.text_direction = CellTextDirection::LrTb;
            }
        }
        return paginate_document_inner(&rotated_doc, &orig_dirs, pool, math_measurer);
    }
    paginate_document_inner(doc, &[], pool, math_measurer)
}

fn paginate_document_inner(
    doc: &WordDocIR,
    orig_section_dirs: &[(f64, f64, CellTextDirection)],
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
) -> PaginatedDocument {
    if doc.sections.is_empty() {
        return PaginatedDocument {
            pages: vec![LaidOutPage {
                width_pt: 595.3,
                height_pt: 841.9,
                paper_fill: doc.paper_fill,
                bg_ops: Vec::new(),
                ops: Vec::new(),
                fg_ops: Vec::new(),
                odd_right_margin_pt: 72.0,
                page_transform: None,
            }],
            outlines: Vec::new(),
        };
    }

    // Pre-measure approximate header/footer heights per section so body vertical bounds respect tall headers/footers.
    let dummy_fields = FieldEvalContext {
        page_number: 1,
        total_pages: 1,
        section_pages: 1,
        page_num_format: PageNumFormat::Decimal,
    };
    let mut sec_hf_heights: Vec<([f64; 3], [f64; 3])> = Vec::with_capacity(doc.sections.len());
    for sec in &doc.sections {
        let cw = (sec.page_width_pt - sec.margins.left_pt - sec.margins.right_pt).max(72.0);
        let h_def = sec
            .headers_footers
            .default_header
            .as_ref()
            .map_or(0.0, |s| {
                measure_story_height(
                    &s.blocks,
                    cw,
                    &doc.settings,
                    pool,
                    math_measurer,
                    dummy_fields,
                    sec.margins.header_dist_pt,
                )
            });
        let h_fst = sec
            .headers_footers
            .first_header
            .as_ref()
            .map_or(0.0, |s| {
                measure_story_height(
                    &s.blocks,
                    cw,
                    &doc.settings,
                    pool,
                    math_measurer,
                    dummy_fields,
                    sec.margins.header_dist_pt,
                )
            });
        let h_evn = sec
            .headers_footers
            .even_header
            .as_ref()
            .map_or(0.0, |s| {
                measure_story_height(
                    &s.blocks,
                    cw,
                    &doc.settings,
                    pool,
                    math_measurer,
                    dummy_fields,
                    sec.margins.header_dist_pt,
                )
            });

        let f_def = sec
            .headers_footers
            .default_footer
            .as_ref()
            .map_or(0.0, |s| {
                measure_story_height(
                    &s.blocks,
                    cw,
                    &doc.settings,
                    pool,
                    math_measurer,
                    dummy_fields,
                    0.0,
                )
            });
        let f_fst = sec
            .headers_footers
            .first_footer
            .as_ref()
            .map_or(0.0, |s| {
                measure_story_height(
                    &s.blocks,
                    cw,
                    &doc.settings,
                    pool,
                    math_measurer,
                    dummy_fields,
                    0.0,
                )
            });
        let f_evn = sec
            .headers_footers
            .even_footer
            .as_ref()
            .map_or(0.0, |s| {
                measure_story_height(
                    &s.blocks,
                    cw,
                    &doc.settings,
                    pool,
                    math_measurer,
                    dummy_fields,
                    0.0,
                )
            });

        sec_hf_heights.push(([h_def, h_fst, h_evn], [f_def, f_fst, f_evn]));
    }

    let mut footnote_render_cache: FootnoteCache = std::collections::HashMap::new();
    let mut fn_state = PageFootnotesState::new(
        doc.footnote_sep_height_pt,
        doc.footnote_sep_rule_offset_pt,
        doc.footnote_sep_bidi,
        doc.footnote_sep_indent_pt,
        doc.footnote_cont_notice_reserve_pt,
    );

    let mut pages: Vec<LaidOutPage> = Vec::new();
    let mut bindings: Vec<PageFurnitureBinding> = Vec::new();
    let mut outlines: Vec<PlacedOutlineEntry> = Vec::new();
    let mut page_exclusions: Vec<FloatExclusion> = Vec::new();
    let mut exclusions_page_count: usize = 0;

    let mut logical_page_counter: usize = 1;
    let mut cur_col_idx: usize = 0;
    let mut prev_sec_cols_len: usize = 1;
    let mut prev_col_region_top_y: f64 = 0.0;
    let mut cur_y: f64 = 0.0;
    let mut body_top_y: f64 = 0.0;
    let mut body_bottom_y: f64 = 0.0;
    let mut at_col_top = true;
    let mut page_started_by_auto_overflow = false;
    let mut suppress_next_para_gap = false;
    let mut line_num_next: u32 = 1;
    let mut line_num_last_page_idx: usize = usize::MAX;
    let mut line_num_last_sec_idx: usize = usize::MAX;
    let mut prev_meta: Option<BlockSpacingMeta> = None;
    let mut carried_sec_after_pt: f64 = 0.0;

    let compute_page_bounds = |sec: &SectionIR,
                               sec_idx: usize,
                               is_first_in_sec: bool,
                               logical_num: usize|
     -> (f64, f64) {
        let (hdrs, ftrs) = &sec_hf_heights[sec_idx];
        let slot = select_hf_slot(
            sec.title_pg,
            is_first_in_sec,
            doc.settings.even_and_odd_headers,
            logical_num,
        );
        let hdr_h = hdrs[slot];
        let ftr_h = ftrs[slot];

        let top = if sec.margins.fixed_top {
            sec.margins.top_pt
        } else if hdr_h > 0.0 {
            sec.margins
                .top_pt
                .max((sec.margins.header_dist_pt + hdr_h).min(sec.page_height_pt * 0.42))
        } else {
            sec.margins.top_pt
        };

        let bot_frame_reserve = |s: Option<&StoryIR>| s.map_or(0.0, |st| st.bottom_frame_reserve_pt);
        let frame_bot_res = match slot {
            1 => bot_frame_reserve(sec.headers_footers.first_header.as_ref())
                .max(bot_frame_reserve(sec.headers_footers.first_footer.as_ref())),
            2 => bot_frame_reserve(sec.headers_footers.even_header.as_ref())
                .max(bot_frame_reserve(sec.headers_footers.even_footer.as_ref())),
            _ => bot_frame_reserve(sec.headers_footers.default_header.as_ref())
                .max(bot_frame_reserve(sec.headers_footers.default_footer.as_ref())),
        };
        let bot_margin = if sec.margins.fixed_bottom {
            sec.margins.bottom_pt.max(frame_bot_res)
        } else if ftr_h > 0.0 {
            sec.margins
                .bottom_pt
                .max((sec.margins.footer_dist_pt + ftr_h).min(sec.page_height_pt * 0.42))
                .max(frame_bot_res)
        } else {
            sec.margins.bottom_pt.max(frame_bot_res)
        };

        let bottom = (sec.page_height_pt - bot_margin).max(top + 48.0);
        (top, bottom)
    };

    let start_new_page = |pages: &mut Vec<LaidOutPage>,
                          bindings: &mut Vec<PageFurnitureBinding>,
                          sec: &SectionIR,
                          sec_idx: usize,
                          is_first_in_sec: bool,
                          logical_counter: &mut usize|
     -> (f64, f64) {
        let logical_num = *logical_counter;
        *logical_counter += 1;
        let sec_mirror_margins = doc.settings.mirror_margins
            || (doc.settings.even_and_odd_headers
                && sec.margins.gutter_pt > 0.0
                && (sec.margins.left_pt - sec.margins.gutter_pt - sec.margins.right_pt).abs()
                    <= 0.5);
        let has_review_pane =
            doc.margin_comments.page_width(sec.page_width_pt, sec.margins.right_pt) > 0.0;
        let (eff_ml, eff_mr) = effective_lr_margins(sec, sec_mirror_margins, logical_num);
        let (bt, bb) = compute_page_bounds(sec, sec_idx, is_first_in_sec, logical_num);
        let (fn_cols, fn_cols_sep) = {
            let full_w = (sec.page_width_pt - eff_ml - eff_mr).max(72.0);
            if let Some(explicit_n) = doc.settings.footnote_columns {
                if explicit_n <= 1 {
                    (vec![(eff_ml, full_w)], false)
                } else {
                    let gap = sec.cols_space_pt;
                    let cw = ((full_w - gap * (explicit_n - 1) as f64) / explicit_n as f64).max(24.0);
                    let cs = (0..explicit_n)
                        .map(|i| (eff_ml + i as f64 * (cw + gap), cw))
                        .collect();
                    (cs, sec.cols_sep)
                }
            } else if !doc.settings.footnote_layout_like_ww8 && sec.cols_num >= 2 {
                let cs = compute_section_columns(sec, eff_ml, eff_mr);
                if cs.len() >= 2 {
                    (cs, sec.cols_sep)
                } else {
                    (vec![(eff_ml, full_w)], false)
                }
            } else {
                (vec![(eff_ml, full_w)], false)
            }
        };
        pages.push(LaidOutPage {
            width_pt: sec.page_width_pt,
            height_pt: sec.page_height_pt,
            paper_fill: doc.paper_fill,
            bg_ops: Vec::new(),
            ops: Vec::new(),
            fg_ops: Vec::new(),
            odd_right_margin_pt: sec.margins.right_pt,
            page_transform: None,
        });
        let change_bar_x = if doc.settings.mirror_margins && !logical_num.is_multiple_of(2) {
            if has_review_pane {
                sec.page_width_pt - eff_mr + 3.0
            } else {
                sec.page_width_pt - eff_mr + (eff_mr * 0.5).clamp(8.0, 42.0)
            }
        } else {
            eff_ml - (eff_ml * 0.5).clamp(8.0, 42.0)
        };
        bindings.push(PageFurnitureBinding {
            sec_idx,
            is_first_in_sec,
            suppress_hf: false,
            logical_page_number: logical_num,
            margin_left_pt: eff_ml,
            margin_right_pt: eff_mr,
            hf_margin_left_pt: eff_ml,
            hf_margin_right_pt: eff_mr,
            header_dist_pt: sec.margins.header_dist_pt,
            footer_dist_pt: sec.margins.footer_dist_pt,
            v_align: sec.v_align,
            body_top_y: bt,
            body_bottom_y: bb,
            content_bottom_y: bt,
            fn_reserved_on_page: 0.0,
            ops_before_fn_len: None,
            has_continuous_continuation: false,
            has_review_pane,
            change_bar_x,
            fn_cols,
            fn_cols_sep,
        });
        (bt, bb)
    };

    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        let same_page_dims = !pages.is_empty()
            && (pages.last().unwrap().width_pt - sec.page_width_pt).abs() < 0.01
            && (pages.last().unwrap().height_pt - sec.page_height_pt).abs() < 0.01;
        let can_continue_next_col = sec_idx > 0
            && sec.break_kind == SectionBreakKind::NextColumn
            && same_page_dims
            && prev_sec_cols_len > 1
            && cur_col_idx + 1 < prev_sec_cols_len;
        let cont_restarts_new_fmt = sec_idx > 0
            && sec.break_kind == SectionBreakKind::Continuous
            && sec.page_num_start.is_some()
            && sec.page_num_format != doc.sections[sec_idx - 1].page_num_format
            && (doc.settings.even_and_odd_headers || doc.settings.mirror_margins);
        let can_continue_on_same_page = (sec_idx > 0
            && sec.break_kind == SectionBreakKind::Continuous
            && same_page_dims
            && !cont_restarts_new_fmt)
            || can_continue_next_col;

        let mut is_first_page_of_sec = false;
        if !can_continue_on_same_page {
            if !pages.is_empty() {
                fn_state.flush(&mut pages, &mut bindings, body_bottom_y);
                let flush_sec_idx = sec_idx.saturating_sub(1);
                let flush_sec = &doc.sections[flush_sec_idx];
                while !fn_state.entries.is_empty() {
                    let (_, bb) = start_new_page(
                        &mut pages,
                        &mut bindings,
                        flush_sec,
                        flush_sec_idx,
                        false,
                        &mut logical_page_counter,
                    );
                    fn_state.sync_page_layout(bindings.last());
                    fn_state.flush(&mut pages, &mut bindings, bb);
                }
            }
            if sec_idx > 0 {
                // Check physical page parity BEFORE applying `sec.page_num_start`:
                // 1) `OddPage`/`EvenPage` force a blank unheaded page if the next physical page
                //    would land on the wrong parity.
                // 2) Under `evenAndOddHeaders` or `mirrorMargins`, a `NextPage` section with an
                //    explicit positive `pgNumType/@start` whose parity differs from the next
                //    physical page likewise inserts a blank unheaded page (duplex recto/verso alignment).
                let next_phys_page = pages.len() + 1;
                let need_blank_page = match sec.break_kind {
                    SectionBreakKind::OddPage => next_phys_page.is_multiple_of(2),
                    SectionBreakKind::EvenPage => !next_phys_page.is_multiple_of(2),
                    SectionBreakKind::NextPage | SectionBreakKind::Continuous => {
                        if let Some(st) = sec.page_num_start.filter(|&v| v > 0) {
                            (doc.settings.even_and_odd_headers || doc.settings.mirror_margins)
                                && ((st as usize) % 2 != next_phys_page % 2)
                        } else {
                            false
                        }
                    }
                    _ => false,
                };
                if need_blank_page {
                    let _ = start_new_page(
                        &mut pages,
                        &mut bindings,
                        sec,
                        sec_idx,
                        false,
                        &mut logical_page_counter,
                    );
                    if let Some(b) = bindings.last_mut() {
                        b.suppress_hf = true;
                    }
                }
            }
            if let Some(start) = sec.page_num_start {
                logical_page_counter = start.max(0) as usize;
            }
            let (bt, bb) = start_new_page(
                &mut pages,
                &mut bindings,
                sec,
                sec_idx,
                true,
                &mut logical_page_counter,
            );
            fn_state.sync_page_layout(bindings.last());
            body_top_y = bt;
            body_bottom_y = bb;
            cur_y = body_top_y;
            cur_col_idx = 0;
            at_col_top = true;
            page_started_by_auto_overflow = false;
            prev_meta = None;
        } else {
            if let Some(start) = sec.page_num_start {
                let st = start.max(0) as usize;
                if let Some(last_bind) = bindings.last_mut() {
                    if st > 0 || last_bind.logical_page_number == 0 {
                        last_bind.logical_page_number = st;
                        logical_page_counter = st + 1;
                    }
                }
            }
            is_first_page_of_sec = true;
            if can_continue_next_col {
                cur_col_idx += 1;
                cur_y = prev_col_region_top_y.max(body_top_y);
            } else {
                cur_col_idx = 0;
            }
            if let Some(last_bind) = bindings.last_mut() {
                last_bind.has_continuous_continuation = true;
                let sec_mirror_margins = doc.settings.mirror_margins
                    || (doc.settings.even_and_odd_headers
                        && sec.margins.gutter_pt > 0.0
                        && (sec.margins.left_pt - sec.margins.gutter_pt - sec.margins.right_pt)
                            .abs()
                            <= 0.5);
                let mirror =
                    sec_mirror_margins && last_bind.logical_page_number % 2 == 0;
                let (sec_ml, sec_mr) = if mirror {
                    (sec.margins.right_pt, sec.margins.left_pt)
                } else {
                    (sec.margins.left_pt, sec.margins.right_pt)
                };
                // A mid-page Continuous section applies its own horizontal margins to the
                // section's columns while preserving the page's header/footer margins.
                last_bind.margin_left_pt = sec_ml;
                last_bind.margin_right_pt = sec_mr;
                let prev_sec = &doc.sections[last_bind.sec_idx];
                let prev_empty_hf = prev_sec.headers_footers.default_header.is_none()
                    && prev_sec.headers_footers.first_header.is_none()
                    && prev_sec.headers_footers.default_footer.is_none()
                    && prev_sec.headers_footers.first_footer.is_none();
                let new_has_hf = sec.headers_footers.default_header.is_some()
                    || sec.headers_footers.first_header.is_some()
                    || sec.headers_footers.default_footer.is_some()
                    || sec.headers_footers.first_footer.is_some();
                let page_empty_at_top = pages.last().is_some_and(|p| {
                    p.ops.is_empty() && p.bg_ops.is_empty() && p.fg_ops.is_empty()
                }) && (cur_y - body_top_y).abs() < 24.0;
                if prev_empty_hf && new_has_hf {
                    last_bind.sec_idx = sec_idx;
                    last_bind.hf_margin_left_pt = sec_ml;
                    last_bind.hf_margin_right_pt = sec_mr;
                } else if page_empty_at_top && sec.title_pg {
                    last_bind.sec_idx = sec_idx;
                    last_bind.is_first_in_sec = true;
                    is_first_page_of_sec = false;
                    last_bind.hf_margin_left_pt = sec_ml;
                    last_bind.hf_margin_right_pt = sec_mr;
                    let (bt, bb) = compute_page_bounds(
                        sec,
                        sec_idx,
                        true,
                        last_bind.logical_page_number,
                    );
                    last_bind.body_top_y = bt;
                    last_bind.body_bottom_y = bb;
                    body_top_y = bt;
                    body_bottom_y = bb;
                    if at_col_top || cur_y < bt {
                        cur_y = bt;
                    }
                }
            }
        }

        let cols = compute_section_columns(
            sec,
            bindings.last().map_or(sec.margins.left_pt, |b| b.margin_left_pt),
            bindings.last().map_or(sec.margins.right_pt, |b| b.margin_right_pt),
        );
        let primary_col_w = cols[0].1;
        let has_unequal_cols = cols.len() > 1
            && cols.iter().any(|&(_, w)| (w - primary_col_w).abs() > 0.5);
        let full_footnote_w = (sec.page_width_pt
            - bindings.last().map_or(sec.margins.left_pt, |b| b.margin_left_pt)
            - bindings.last().map_or(sec.margins.right_pt, |b| b.margin_right_pt))
        .max(72.0);
        let footnote_w = bindings
            .last()
            .filter(|b| b.fn_cols.len() >= 2)
            .and_then(|b| b.fn_cols.first().map(|c| c.1))
            .unwrap_or(full_footnote_w)
            .max(36.0);
        fn_state.sync_page_layout(bindings.last());

        // Pre-prepare blocks of this section for the opening column width.
        let prepared =
            prepare_blocks(&sec.blocks, primary_col_w, false, &doc.settings, pool, math_measurer, None);

        // ECMA-376 §17.6.10: balance multi-column sections followed by a `Continuous` section break
        // unless `<w:noColumnBalance/>` is active.
        let carried_after = std::mem::take(&mut carried_sec_after_pt);
        let mut sec_carried_after = if !can_continue_on_same_page && sec_idx > 0 {
            carried_after
        } else {
            0.0
        };
        if can_continue_on_same_page && carried_after > 0.0 && cur_y > body_top_y + 1.0 {
            let prev_sec = &doc.sections[sec_idx - 1];
            let prev_ended_empty = matches!(
                prev_sec.blocks.last(),
                Some(BlockIR::Paragraph(p))
                    if p.inlines.is_empty()
                        && p.list_marker.is_none()
                        && p.anchored_images.is_empty()
                        && p.anchored_textboxes.is_empty()
            );
            let entering_multicol_after_empty =
                sec.cols_num >= 2 && prev_sec.cols_num != sec.cols_num && prev_ended_empty;
            if cols.len() >= 2 {
                // `carried_after` belongs to the outgoing section and shifts the shared top edge
                // of all columns in the new multi-column section; the opening paragraph's
                // `space_before` then collapses against the outgoing carrier's own `space_after`.
                if cur_y + carried_after <= body_bottom_y {
                    cur_y += carried_after;
                }
                if !entering_multicol_after_empty {
                    sec_carried_after = if prev_sec.ended_with_empty_sect_carrier
                        && prev_sec.cols_num != sec.cols_num
                    {
                        prev_sec.trailing_carrier_after_pt.min(carried_after)
                    } else {
                        carried_after
                    };
                }
            } else {
                let first_before = if entering_multicol_after_empty {
                    0.0
                } else {
                    match sec.blocks.first() {
                        Some(BlockIR::Paragraph(p))
                            if !p.page_break_before
                                && (!p.before_auto || cur_y > body_top_y + 1.0) =>
                        {
                            p.space_before_pt
                        }
                        _ => 0.0,
                    }
                };
                let extra_after = (carried_after - first_before).max(0.0);
                if cur_y + extra_after <= body_bottom_y {
                    cur_y += extra_after;
                }
            }
        }
        let cont_mid_page_carried_after = if can_continue_on_same_page
            && cols.len() >= 2
            && cur_y > body_top_y + 1.0
        {
            sec_carried_after
        } else {
            0.0
        };
        let next_is_continuous = doc
            .sections
            .get(sec_idx + 1)
            .is_some_and(|ns| ns.break_kind == SectionBreakKind::Continuous);
        let region_open_y = if can_continue_on_same_page {
            cur_y
        } else {
            body_top_y
        };
        let own_cols = compute_section_columns(sec, sec.margins.left_pt, sec.margins.right_pt);
        let own_col_w = own_cols[0].1;
        let prepared_own = if can_continue_on_same_page
            && cols.len() >= 2
            && next_is_continuous
            && !doc.settings.no_column_balance
            && !has_unequal_cols
            && (own_col_w - primary_col_w).abs() > 0.5
        {
            Some(prepare_blocks(
                &sec.blocks,
                own_col_w,
                false,
                &doc.settings,
                pool,
                math_measurer,
                None,
            ))
        } else {
            None
        };
        let (next_pg_top_y, next_pg_bot_y) = if can_continue_on_same_page {
            compute_page_bounds(sec, sec_idx, false, logical_page_counter + 1)
        } else {
            (body_top_y, body_bottom_y)
        };
        let prev_sec_trailing_num_id = if sec_idx > 0 {
            let ps = &doc.sections[sec_idx - 1];
            ps.trailing_carrier_num_id.or_else(|| {
                ps.blocks.iter().rev().find_map(|b| match b {
                    BlockIR::Paragraph(p) if !p.is_vanished => Some(p.num_id),
                    BlockIR::Table(_) => Some(None),
                    _ => None,
                }).flatten()
            })
        } else {
            None
        };
        let opening_same_list_auto = !doc.settings.dont_use_html_autospacing
            && prev_sec_trailing_num_id.is_some()
            && prepared.first().is_some_and(|b| match b {
                PreparedBlock::Paragraph { meta, .. } => {
                    meta.before_auto && meta.num_id == prev_sec_trailing_num_id
                }
                _ => false,
            });
        let opening_is_before_auto = prepared
            .first()
            .is_some_and(|b| matches!(b, PreparedBlock::Paragraph { meta, .. } if meta.before_auto));
        let balance_target = if cols.len() >= 2
            && next_is_continuous
            && !doc.settings.no_column_balance
            && !has_unequal_cols
        {
            let bal_carried_after = if can_continue_on_same_page && opening_is_before_auto {
                sec_carried_after.max(carried_after)
            } else {
                sec_carried_after
            };
            compute_balanced_tail_target(
                &prepared,
                prepared_own.as_deref(),
                cols.len(),
                cur_y,
                region_open_y,
                body_top_y,
                body_bottom_y,
                next_pg_top_y,
                next_pg_bot_y,
                can_continue_on_same_page && cur_y > body_top_y + 1.0 && !opening_same_list_auto,
                bal_carried_after,
                &doc.settings,
            )
        } else {
            None
        };
        let mut col_region = ColumnRegionState::new(region_open_y, balance_target);
        if can_continue_on_same_page {
            at_col_top = true;
            prev_meta = None;
        }
        // Pre-warm any footnotes referenced in this section so borrow of `pool` / `math_measurer` stays clean.
        if !doc.footnotes.is_empty() {
            let w_key = (footnote_w * 10.0).round() as i64;
            for block in &prepared {
                match block {
                    PreparedBlock::Paragraph { lines, .. } => {
                        for l in lines {
                            for &fid in &l.referenced_footnotes {
                                if let Some(fn_blocks) = doc.footnotes.get(&fid) {
                                    footnote_render_cache.entry((fid, w_key)).or_insert_with(|| {
                                        prepare_footnote_items(
                                            fn_blocks,
                                            footnote_w,
                                            &doc.settings,
                                            pool,
                                            math_measurer,
                                        )
                                    });
                                }
                            }
                        }
                    }
                    PreparedBlock::Table { table, .. } => {
                        for r in &table.rows {
                            for &fid in &r.referenced_footnotes {
                                if let Some(fn_blocks) = doc.footnotes.get(&fid) {
                                    footnote_render_cache.entry((fid, w_key)).or_insert_with(|| {
                                        prepare_footnote_items(
                                            fn_blocks,
                                            footnote_w,
                                            &doc.settings,
                                            pool,
                                            math_measurer,
                                        )
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        let fn_w_key = (footnote_w * 10.0).round() as i64;
        let can_live_balance = cols.len() >= 2
            && next_is_continuous
            && !doc.settings.no_column_balance;
        // For unequal-width multi-column sections followed by a `Continuous` break,
        // pre-prepare blocks at each secondary column's exact width so live tail balancing
        // accounts for real per-column line wrapping.
        let unequal_col_prepared: Vec<Vec<PreparedBlock<'_>>> =
            if can_live_balance && has_unequal_cols {
                cols.iter()
                    .skip(1)
                    .map(|&(_, cw)| {
                        prepare_blocks(
                            &sec.blocks,
                            cw,
                            false,
                            &doc.settings,
                            pool,
                            math_measurer,
                            None,
                        )
                    })
                    .collect()
            } else {
                Vec::new()
            };
        let is_pure_empty_para_block = |blk: &PreparedBlock<'_>| -> bool {
            match blk {
                PreparedBlock::Paragraph { ir, lines, .. } => {
                    ir.inlines
                        .iter()
                        .all(|inl| matches!(inl, InlineIR::ReviewAnchor(_)))
                        && ir.list_marker.is_none()
                        && ir.anchored_images.is_empty()
                        && ir.anchored_textboxes.is_empty()
                        && ir.bg_color.is_none()
                        && ir.borders == BoxBorders::default()
                        && ir.endnote_separator.is_none()
                        && !ir.page_break_before
                        && !ir.has_change_bar
                        && !lines
                            .iter()
                            .any(|l| l.ends_with_page_break || l.ends_with_column_break)
                }
                PreparedBlock::Table { .. } => false,
            }
        };
        let next_sec_is_page_break = doc
            .sections
            .get(sec_idx + 1)
            .is_some_and(|ns| ns.break_kind != SectionBreakKind::Continuous);
        let next_sec_is_empty_final_continuous = doc
            .sections
            .get(sec_idx + 1)
            .is_some_and(|ns| {
                sec_idx + 2 == doc.sections.len()
                    && ns.break_kind == SectionBreakKind::Continuous
                    && ns.blocks.iter().all(|b| match b {
                        BlockIR::Paragraph(p) => {
                            p.inlines
                                .iter()
                                .all(|inl| matches!(inl, InlineIR::ReviewAnchor(_)))
                                && p.list_marker.is_none()
                                && p.anchored_images.is_empty()
                                && p.anchored_textboxes.is_empty()
                                && p.bg_color.is_none()
                                && p.borders == BoxBorders::default()
                                && p.endnote_separator.is_none()
                                && !p.page_break_before
                        }
                        BlockIR::Table(_) => false,
                    })
            });
        let mut live_balanced_page: Option<usize> = None;
        let mut prev_body_frame: Option<(usize, FramePrIR, f64)> = None;
        let sec_has_page_wrap_frames = prepared.iter().any(|blk| match blk {
            PreparedBlock::Paragraph { ir, lines, .. } => {
                let has_frame = ir.frame_pr.is_some_and(|f| {
                    let has_visible = f.width_pt.is_some_and(|w| w > 1.0)
                        || !lines.iter().all(line_is_visually_empty)
                        || ir.borders != BoxBorders::default()
                        || ir.bg_color.is_some()
                        || !ir.anchored_images.is_empty()
                        || !ir.anchored_textboxes.is_empty();
                    has_visible
                        && f.drop_cap == DropCapKind::None
                        && !f.wrap_none
                        && matches!(f.v_anchor, AnchorRelV::Page | AnchorRelV::Margin)
                        && (f.x_pt.is_some()
                            || f.x_align.is_some()
                            || f.y_pt.is_some()
                            || f.y_align.is_some())
                });
                let has_retro_anchor = ir.anchored_images.iter().any(|a| {
                    !a.behind_doc
                        && a.wrap_mode != WrapMode::None
                        && (a.dist_top_pt > 0.5
                            || a.offset_y_pt < -0.5
                            || matches!(
                                a.rel_v,
                                AnchorRelV::Page | AnchorRelV::Margin | AnchorRelV::TopMargin
                            ))
                }) || ir.anchored_textboxes.iter().any(|t| {
                    !t.behind_doc
                        && t.wrap_mode != WrapMode::None
                        && (t.dist_top_pt > 0.5
                            || t.offset_y_pt < -0.5
                            || matches!(
                                t.rel_v,
                                AnchorRelV::Page | AnchorRelV::Margin | AnchorRelV::TopMargin
                            ))
                });
                has_frame || has_retro_anchor
            }
            PreparedBlock::Table { .. } => false,
        });
        let mut page_cp: Option<PageFrameCheckpoint> = None;
        let mut page_preseeded_frames: Vec<(usize, FloatExclusion)> = Vec::new();
        let mut page_frame_retry_done: Vec<usize> = Vec::new();
        let mut page_retro_defer_to_next_page: Vec<usize> = Vec::new();
        let mut page_fixed_anchor_y: HashMap<usize, (f64, f64)> = HashMap::new();
        let mut page_float_table_boxes: Vec<(usize, f64, f64, f64, f64, bool)> = Vec::new();
        let mut page_anchor_boxes: Vec<(usize, f64, f64, f64, f64, bool)> = Vec::new();
        let mut pending_resume_token: usize = 0;

        let mut next_b_idx = if cont_restarts_new_fmt
            && matches!(
                prepared.first(),
                Some(PreparedBlock::Paragraph { ir, lines, .. })
                    if lines.len() == 1
                        && lines[0].ends_with_page_break
                        && line_is_visually_empty(&lines[0])
                        && ir.anchored_images.is_empty()
                        && ir.anchored_textboxes.is_empty()
                        && ir.bg_color.is_none()
                        && ir.borders == BoxBorders::default()
            )
        {
            1
        } else {
            0
        };
        while next_b_idx < prepared.len() {
            let b_idx = next_b_idx;
            next_b_idx += 1;
            let block = &prepared[b_idx];
            if pages.len() != exclusions_page_count {
                page_exclusions.clear();
                exclusions_page_count = pages.len();
            }
            if sec_has_page_wrap_frames {
                let need_new_cp = page_cp
                    .as_ref()
                    .is_none_or(|cp| cp.page_count != pages.len());
                if need_new_cp {
                    // If a preseeded frame caused the page to overflow BEFORE reaching the
                    // trigger block itself, roll back that preseed so it moves to the next page.
                    if let (Some(cp), Some(&(trig_b, _))) =
                        (page_cp.clone(), page_preseeded_frames.last())
                    {
                        if pages.len() > cp.page_count && b_idx <= trig_b {
                            if let Some((popped_b, _)) = page_preseeded_frames.pop() {
                                page_fixed_anchor_y.remove(&popped_b);
                                let is_page_anchored_wrap = matches!(
                                    prepared.get(popped_b),
                                    Some(PreparedBlock::Paragraph { ir, .. })
                                        if ir.anchored_images.iter().any(|a| {
                                            !a.behind_doc
                                                && a.wrap_mode != WrapMode::None
                                                && a.rel_v == AnchorRelV::Page
                                        }) || ir.anchored_textboxes.iter().any(|t| {
                                            !t.behind_doc
                                                && t.wrap_mode != WrapMode::None
                                                && t.rel_v == AnchorRelV::Page
                                        })
                                );
                                if is_page_anchored_wrap
                                    && !page_retro_defer_to_next_page.contains(&popped_b)
                                {
                                    page_retro_defer_to_next_page.push(popped_b);
                                }
                            }
                            pages.truncate(cp.page_count);
                            bindings.truncate(cp.page_count);
                            if let Some(pg) = pages.last_mut() {
                                pg.ops.truncate(cp.ops_len);
                                pg.bg_ops.truncate(cp.bg_ops_len);
                                pg.fg_ops.truncate(cp.fg_ops_len);
                            }
                            if let Some(bind) = bindings.last_mut() {
                                bind.content_bottom_y = cp.bind_content_bottom_y;
                            }
                            outlines.truncate(cp.outlines_len);
                            cur_col_idx = cp.cur_col_idx;
                            cur_y = cp.cur_y;
                            body_top_y = cp.body_top_y;
                            body_bottom_y = cp.body_bottom_y;
                            at_col_top = cp.at_col_top;
                            is_first_page_of_sec = cp.is_first_page_of_sec;
                            page_started_by_auto_overflow = cp.page_started_by_auto_overflow;
                            suppress_next_para_gap = cp.suppress_next_para_gap;
                            prev_meta = cp.prev_meta.clone();
                            col_region = cp.col_region;
                            fn_state = cp.fn_state.clone();
                            live_balanced_page = cp.live_balanced_page;
                            logical_page_counter = cp.logical_page_counter;
                            line_num_next = cp.line_num_next;
                            line_num_last_page_idx = cp.line_num_last_page_idx;
                            line_num_last_sec_idx = cp.line_num_last_sec_idx;
                            prev_body_frame = None;
                            page_exclusions = cp.page_exclusions.clone();
                            page_exclusions
                                .extend(page_preseeded_frames.iter().map(|(_, e)| *e));
                            page_float_table_boxes.truncate(cp.float_tbl_boxes_len);
                            page_anchor_boxes.truncate(cp.anchor_boxes_len);
                            exclusions_page_count = pages.len();
                            pending_resume_token = cp.start_token;
                            next_b_idx = cp.start_b_idx;
                            continue;
                        }
                    }
                    page_preseeded_frames.clear();
                    page_frame_retry_done.clear();
                    page_retro_defer_to_next_page.clear();
                    page_fixed_anchor_y.clear();
                    if let (Some(pg), Some(bind)) = (pages.last(), bindings.last()) {
                        page_cp = Some(PageFrameCheckpoint {
                            page_count: pages.len(),
                            start_b_idx: b_idx,
                            start_token: 0,
                            cur_col_idx,
                            cur_y,
                            body_top_y,
                            body_bottom_y,
                            at_col_top,
                            is_first_page_of_sec,
                            page_started_by_auto_overflow,
                            suppress_next_para_gap,
                            prev_meta: prev_meta.clone(),
                            col_region,
                            fn_state: fn_state.clone(),
                            live_balanced_page,
                            logical_page_counter,
                            ops_len: pg.ops.len(),
                            bg_ops_len: pg.bg_ops.len(),
                            fg_ops_len: pg.fg_ops.len(),
                            outlines_len: outlines.len(),
                            bind_content_bottom_y: bind.content_bottom_y,
                            line_num_next,
                            line_num_last_page_idx,
                            line_num_last_sec_idx,
                            page_exclusions: page_exclusions.clone(),
                            float_tbl_boxes_len: page_float_table_boxes.len(),
                            anchor_boxes_len: page_anchor_boxes.len(),
                        });
                    }
                }
            }
            let recompute_live_balance = |col_region: &mut ColumnRegionState,
                                          live_balanced_page: &mut Option<usize>,
                                          start_b: usize,
                                          start_sub: usize,
                                          cur_body_top_y: f64,
                                          cur_body_bottom_y: f64,
                                          fn_reserved_h: f64,
                                          cur_sec_carried_after: f64| {
                if !can_live_balance || *live_balanced_page == Some(col_region.sec_page_idx) {
                    return;
                }
                let col_slices: Vec<&[PreparedBlock<'_>]> = if has_unequal_cols {
                    let mut v = Vec::with_capacity(cols.len());
                    v.push(prepared.as_slice());
                    for extra in &unequal_col_prepared {
                        v.push(extra.as_slice());
                    }
                    v
                } else {
                    let live_blocks = if col_region.sec_page_idx >= 1 {
                        prepared_own.as_deref().unwrap_or(&prepared)
                    } else {
                        &prepared
                    };
                    vec![live_blocks; cols.len()]
                };
                let avail_h = (cur_body_bottom_y - col_region.top_y - fn_reserved_h).max(24.0);
                *live_balanced_page = Some(col_region.sec_page_idx);
                let live_carried_after =
                    if start_b == 0 && can_continue_on_same_page && opening_is_before_auto {
                        cur_sec_carried_after.max(carried_after)
                    } else {
                        cur_sec_carried_after
                    };
                if let Some(live_h) = compute_live_balance_height(
                    &col_slices,
                    start_b,
                    start_sub,
                    avail_h,
                    can_continue_on_same_page
                        && col_region.top_y > cur_body_top_y + 1.0
                        && !opening_same_list_auto,
                    live_carried_after,
                    &doc.settings,
                ) {
                    col_region.balance_target = Some((col_region.sec_page_idx, live_h));
                } else if col_region
                    .balance_target
                    .is_some_and(|(bp, _)| bp == col_region.sec_page_idx)
                {
                    col_region.balance_target = None;
                }
            };
            // Live tail balancing: when starting at column 0 top of a page inside a multi-column
            // section followed by a `Continuous` break, measure the exact remaining blocks directly
            // at the real `b_idx` so prior floats/reflows never drift the dry-run page index.
            if can_live_balance && cur_col_idx == 0 && at_col_top {
                recompute_live_balance(
                    &mut col_region,
                    &mut live_balanced_page,
                    b_idx,
                    0,
                    body_top_y,
                    body_bottom_y,
                    fn_state.reserved_h,
                    sec_carried_after,
                );
            }
            // Advance helper moving to the next column or opening a fresh page in `sec`.
            let advance_column_or_page = |pages: &mut Vec<LaidOutPage>,
                                          bindings: &mut Vec<PageFurnitureBinding>,
                                          fn_st: &mut PageFootnotesState,
                                          col_reg: &mut ColumnRegionState,
                                          cur_col: &mut usize,
                                          cur_y_ref: &mut f64,
                                          bt_ref: &mut f64,
                                          bb_ref: &mut f64,
                                          at_top_ref: &mut bool,
                                          prev_meta_ref: &mut Option<BlockSpacingMeta>,
                                          first_flag: &mut bool,
                                          log_cnt: &mut usize| {
                if !*at_top_ref {
                    col_reg.record_y(*cur_col, *cur_y_ref);
                }
                if *cur_col + 1 < cols.len() {
                    *cur_col += 1;
                    *cur_y_ref = col_reg.top_y;
                    *at_top_ref = true;
                    *prev_meta_ref = None;
                } else {
                    if let (Some(pg), Some(bind)) = (pages.last_mut(), bindings.last_mut()) {
                        bind.content_bottom_y = bind.content_bottom_y.max(col_reg.max_y);
                        col_reg.emit_separators_if_needed(pg, sec, bind);
                    }
                    fn_st.flush(pages, bindings, *bb_ref);
                    let is_first = *first_flag;
                    *first_flag = false;
                    let (bt, bb) = start_new_page(pages, bindings, sec, sec_idx, is_first, log_cnt);
                    fn_st.sync_page_layout(bindings.last());
                    *bt_ref = bt;
                    *bb_ref = bb;
                    *cur_col = 0;
                    *cur_y_ref = bt;
                    *at_top_ref = true;
                    *prev_meta_ref = None;
                    col_reg.sec_page_idx += 1;
                    col_reg.top_y = bt;
                    col_reg.max_y = bt;
                    col_reg.max_y_with_after = bt;
                    col_reg.used_cols = 0;
                }
            };

            match block {
                PreparedBlock::Paragraph { ir, lines, meta, .. } => {
                    let resume_tok_from_cp = std::mem::take(&mut pending_resume_token);
                    let prev_para_borders: Option<&BoxBorders> = if b_idx > 0 && !at_col_top {
                        match &prepared[b_idx - 1] {
                            PreparedBlock::Paragraph { ir: prev_ir, .. } => Some(&prev_ir.borders),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    let next_para_borders: Option<&BoxBorders> = prepared.get(b_idx + 1).and_then(|nb| {
                        match nb {
                            PreparedBlock::Paragraph { ir: next_ir, .. } => Some(&next_ir.borders),
                            _ => None,
                        }
                    });
                    let mut pbdr_top_ext = para_border_top_extent(prev_para_borders, &ir.borders);
                    let pbdr_bot_ext = para_border_bottom_extent(&ir.borders, next_para_borders);
                    let joins_next_bdr = next_para_borders.is_some_and(|nb| *nb == ir.borders && *nb != BoxBorders::default());
                    let mut joins_prev_bdr = prev_para_borders.is_some_and(|pb| *pb == ir.borders && *pb != BoxBorders::default());

                    let already_at_fresh_empty_page = at_col_top
                        && cur_col_idx == 0
                        && (cur_y - body_top_y).abs() < 0.5
                        && pages.last().is_some_and(|p| {
                            p.ops.is_empty() && p.bg_ops.is_empty() && p.fg_ops.is_empty()
                        });
                    let is_empty_page_break_para = lines.len() == 1
                        && lines[0].ends_with_page_break
                        && line_is_visually_empty(&lines[0])
                        && ir.anchored_images.is_empty()
                        && ir.anchored_textboxes.is_empty()
                        && ir.bg_color.is_none()
                        && ir.borders == BoxBorders::default()
                        && !ir.page_break_before;
                    let empty_break_has_line_height = is_empty_page_break_para
                        && cols.len() == 1
                        && (sec.line_numbering.is_none() || ir.suppress_line_numbers)
                        && (ir.p_mark_style.size_pt >= 16.0
                            || ir.has_last_rendered_page_break
                            || ir.has_change_bar
                            || (b_idx > 0
                                && match &prepared[b_idx - 1] {
                                    PreparedBlock::Paragraph {
                                        ir: prev_p,
                                        lines: prev_lines,
                                        ..
                                    } => {
                                        let has_float_or_img = !prev_p.anchored_images.is_empty()
                                            || !prev_p.anchored_textboxes.is_empty()
                                            || prev_p.inlines.iter().any(|inl| {
                                                matches!(
                                                    inl,
                                                    InlineIR::InlineImage(_)
                                                        | InlineIR::InlineComposite(_)
                                                )
                                            });
                                        let prev_has_text = prev_lines.iter().any(|l| {
                                            l.items.iter().any(|(_, it)| {
                                                matches!(
                                                    it,
                                                    PlacedInline::Text(s)
                                                        if s.text
                                                            .chars()
                                                            .any(|c| !c.is_whitespace())
                                                )
                                            })
                                        });
                                        let prev_is_far_east = doc.settings.use_fe_layout
                                            && sec.doc_grid_line_pitch_pt.is_none()
                                            && prev_lines.iter().any(|l| {
                                                l.items.iter().any(|(_, it)| {
                                                    matches!(
                                                        it,
                                                        PlacedInline::Text(s)
                                                            if s.text.chars().any(|c| {
                                                                let u = c as u32;
                                                                (0x3000..=0x9FFF).contains(&u)
                                                                    || (0xAC00..=0xD7AF).contains(&u)
                                                                    || (0xF900..=0xFAFF).contains(&u)
                                                                    || (0xFF00..=0xFFEF).contains(&u)
                                                            })
                                                    )
                                                })
                                            });
                                        let prev_only_float_or_img = has_float_or_img
                                            && (!prev_has_text
                                                || !matches!(
                                                    ir.line_spacing,
                                                    LineSpacingRule::Auto(m) if m >= 1.45
                                                ));
                                        !prev_only_float_or_img
                                            && prev_has_text
                                            && (ir.has_change_bar
                                                || ir.has_direct_spacing_expansion
                                                || doc.settings.compatibility_mode <= 12
                                                || (doc.settings.compatibility_mode <= 14
                                                    && doc.settings.use_fe_layout)
                                                || (!ir.bidi
                                                    && !prev_is_far_east
                                                    && matches!(
                                                        prev_p.line_spacing,
                                                        LineSpacingRule::Exact(_)
                                                    )))
                                    }
                                    PreparedBlock::Table { .. } => false,
                                }));
                    let suppress_empty_break_mark =
                        is_empty_page_break_para && !empty_break_has_line_height;
                    let pbb_prev_after = if ir.page_break_before
                        && !already_at_fresh_empty_page
                        && !(sec_idx == 0 && b_idx == 0 && at_col_top)
                        && doc.settings.compatibility_mode <= 14
                    {
                        prev_meta
                            .as_ref()
                            .filter(|pm| !pm.is_table)
                            .map_or(0.0, |pm| pm.space_after_pt.max(0.0))
                    } else {
                        0.0
                    };
                    if resume_tok_from_cp == 0
                        && ir.page_break_before
                        && !already_at_fresh_empty_page
                        && !(sec_idx == 0 && b_idx == 0 && at_col_top)
                    {
                        // Force a physical page break (even in multi-column mode).
                        if !at_col_top {
                            col_region.record_y(cur_col_idx, cur_y);
                        }
                        if let (Some(pg), Some(bind)) = (pages.last_mut(), bindings.last_mut()) {
                            bind.content_bottom_y = bind.content_bottom_y.max(col_region.max_y);
                            col_region.emit_separators_if_needed(pg, sec, bind);
                        }
                        fn_state.flush(&mut pages, &mut bindings, body_bottom_y);
                        while !fn_state.entries.is_empty() {
                            let (_, bb) = start_new_page(
                                &mut pages,
                                &mut bindings,
                                sec,
                                sec_idx,
                                false,
                                &mut logical_page_counter,
                            );
                            fn_state.sync_page_layout(bindings.last());
                            fn_state.flush(&mut pages, &mut bindings, bb);
                        }
                        let is_first = is_first_page_of_sec;
                        is_first_page_of_sec = false;
                        let (bt, bb) = start_new_page(
                            &mut pages,
                            &mut bindings,
                            sec,
                            sec_idx,
                            is_first,
                            &mut logical_page_counter,
                        );
                        fn_state.sync_page_layout(bindings.last());
                        body_top_y = bt;
                        body_bottom_y = bb;
                        cur_col_idx = 0;
                        cur_y = bt;
                        at_col_top = true;
                        page_started_by_auto_overflow = false;
                        prev_meta = None;
                        col_region.sec_page_idx += 1;
                        col_region.top_y = bt;
                        col_region.max_y = bt;
                        col_region.max_y_with_after = bt;
                        col_region.used_cols = 0;
                        if pages.len() != exclusions_page_count {
                            page_exclusions.clear();
                            exclusions_page_count = pages.len();
                        }
                        joins_prev_bdr = false;
                        pbdr_top_ext = para_border_top_extent(None, &ir.borders);
                    }

                    let preserve_top_before = b_idx == 0
                        || (ir.page_break_before && doc.settings.compatibility_mode <= 14);
                    let mid_page_cont_start = b_idx == 0
                        && can_continue_on_same_page
                        && at_col_top
                        && cur_y > body_top_y + 1.0
                        && !opening_same_list_auto;
                    let mid_page_cont_col_top = at_col_top
                        && cur_col_idx > 0
                        && can_continue_on_same_page
                        && !next_is_continuous
                        && col_region.sec_page_idx == 0
                        && cur_y > body_top_y + 1.0
                        && !meta.before_auto
                        && !meta.contextual_spacing
                        && meta.space_before_pt > cont_mid_page_carried_after;
                    let mut gap = if resume_tok_from_cp > 0 {
                        0.0
                    } else if suppress_next_para_gap {
                        suppress_next_para_gap = false;
                        0.0
                    } else if mid_page_cont_start && meta.before_auto {
                        if cols.len() >= 2 {
                            let auto_carried = carried_after.max(sec_carried_after);
                            sec_carried_after = 0.0;
                            (meta.space_before_pt.max(0.0) - auto_carried).max(0.0)
                        } else {
                            meta.space_before_pt.max(0.0)
                        }
                    } else if mid_page_cont_col_top {
                        (meta.space_before_pt.max(0.0) - cont_mid_page_carried_after).max(0.0)
                    } else {
                        compute_inter_block_gap(
                            prev_meta.as_ref(),
                            meta,
                            &doc.settings,
                            at_col_top,
                            preserve_top_before,
                        )
                    };
                    // ECMA-376 / MS-DOCX: at the opening of a subsequent page-breaking section
                    // (`sec_idx > 0 && b_idx == 0`) or a legacy `<w:pageBreakBefore/>`, the
                    // opening paragraph's `space_before` collapses against the outgoing block's
                    // trailing `space_after`.
                    let block_sec_carried_after = if b_idx == 0 && sec_idx > 0 {
                        if at_col_top && sec_carried_after > 0.0 {
                            let carried = sec_carried_after;
                            gap = (gap - carried).max(0.0);
                            sec_carried_after = 0.0;
                            carried
                        } else if can_continue_on_same_page && carried_after > 0.0 {
                            carried_after
                        } else {
                            0.0
                        }
                    } else {
                        if pbb_prev_after > 0.0 {
                            gap = (gap - pbb_prev_after).max(0.0);
                        }
                        0.0
                    };

                    // ECMA-376 §17.3.1.11: `<w:framePr w:dropCap="drop|margin" w:lines="N"/>`
                    // renders a dropped initial letter overlapping the opening `N` lines of the
                    // following paragraph without advancing the vertical flow cursor.
                    if let Some(fp) = ir.frame_pr.filter(|f| f.drop_cap != DropCapKind::None) {
                        if let Some(cap_line) = lines.first() {
                            let (body_lh, body_base) = prepared
                                .get(b_idx + 1)
                                .and_then(|nb| match nb {
                                    PreparedBlock::Paragraph { lines: nl, .. } => {
                                        nl.first().map(|l| (l.height_pt, l.baseline_offset_pt))
                                    }
                                    _ => None,
                                })
                                .unwrap_or((14.0, 11.0));
                            let n_lines = f64::from(fp.drop_cap_lines.max(1));
                            let drop_span_h = n_lines * body_lh;
                            let at_fresh_top_dc = at_col_top && (cur_y - body_top_y).abs() < 1.0;
                            let eff_bottom_y = col_region.effective_col_bottom_y(
                                cur_col_idx,
                                cols.len(),
                                body_bottom_y - fn_state.reserved_h,
                            );
                            let full_col_h = (body_bottom_y - body_top_y).max(48.0);
                            if !at_fresh_top_dc
                                && cur_y + gap + drop_span_h > eff_bottom_y + 0.5
                                && drop_span_h <= full_col_h
                            {
                                if at_col_top && col_region.top_y > body_top_y + 1.0 {
                                    cur_col_idx = cols.len().saturating_sub(1);
                                }
                                advance_column_or_page(
                                    &mut pages,
                                    &mut bindings,
                                    &mut fn_state,
                                    &mut col_region,
                                    &mut cur_col_idx,
                                    &mut cur_y,
                                    &mut body_top_y,
                                    &mut body_bottom_y,
                                    &mut at_col_top,
                                    &mut prev_meta,
                                    &mut is_first_page_of_sec,
                                    &mut logical_page_counter,
                                );
                                if pages.len() != exclusions_page_count {
                                    page_exclusions.clear();
                                    exclusions_page_count = pages.len();
                                }
                                gap = 0.0;
                            }
                            cur_y += gap;
                            let bind_ml = bindings.last().unwrap().margin_left_pt;
                            let bind_mr = bindings.last().unwrap().margin_right_pt;
                            let cur_cols = compute_section_columns(sec, bind_ml, bind_mr);
                            let (col_x, _col_w) = cur_cols[cur_col_idx.min(cur_cols.len() - 1)];
                            let mut cap_w = fp.width_pt.unwrap_or(0.0);
                            for (ix, it) in &cap_line.items {
                                let iw = match it {
                                    super::linebreak::PlacedInline::Text(s) => s.width_pt,
                                    super::linebreak::PlacedInline::KashidaBar(k) => k.width_pt,
                                    super::linebreak::PlacedInline::Image(im) => im.width_pt,
                                    super::linebreak::PlacedInline::Composite(c) => c.width_pt,
                                    super::linebreak::PlacedInline::Ruby(rb) => rb.width_pt,
                                    super::linebreak::PlacedInline::CombinedText(cb) => cb.width_pt,
                                    super::linebreak::PlacedInline::Math(m) => m.width_pt,
                                    super::linebreak::PlacedInline::ReviewAnchor(_) => 0.0,
                                };
                                cap_w = cap_w.max(*ix + iw);
                            }
                            let cap_w = cap_w.max(8.0);
                            let cap_origin_x = match fp.drop_cap {
                                DropCapKind::Margin => (col_x - cap_w - fp.h_space_pt).max(2.0),
                                _ => col_x,
                            };
                            let target_baseline_y =
                                cur_y + (n_lines - 1.0) * body_lh + body_base;
                            let cap_draw_y = target_baseline_y - cap_line.baseline_offset_pt;
                            emit_line_draw_cmds(
                                &mut pages.last_mut().unwrap().ops,
                                cap_line,
                                cap_origin_x,
                                cap_draw_y,
                                &doc.settings,
                                pool,
                                math_measurer,
                                None,
                            );
                            if fp.drop_cap == DropCapKind::Drop {
                                // MS Word leaves a small natural right margin (~2.5pt) after a drop
                                // cap when `hSpace` is omitted (`0`), matching glyph sidebearing.
                                let pad_r = if fp.h_space_pt > 0.0 {
                                    fp.h_space_pt
                                } else {
                                    2.0
                                };
                                page_exclusions.push(FloatExclusion {
                                    x_left_pt: col_x,
                                    x_right_pt: col_x + cap_w + pad_r,
                                    y_top_pt: cur_y - 0.5,
                                    y_bottom_pt: cur_y + (n_lines - 0.15).max(0.5) * body_lh,
                                    wrap_mode: WrapMode::Square(WrapSide::Right),
                                });
                            }
                            suppress_next_para_gap = true;
                            prev_meta = None;
                            at_col_top = false;
                            is_first_page_of_sec = false;
                            page_started_by_auto_overflow = false;
                            continue;
                        }
                    }

                    // ECMA-376 §17.3.1.11: positioned `<w:framePr>` paragraphs in the document
                    // body (anchored to `page`, `margin`, or `text`/`paragraph` with explicit
                    // coordinates/alignment and wrapping) render at their target frame box
                    // without advancing the surrounding text flow.
                    if let Some(fp) = ir.frame_pr.filter(|f| {
                        f.drop_cap == DropCapKind::None
                            && (matches!(f.v_anchor, AnchorRelV::Page | AnchorRelV::Margin)
                                || (!f.wrap_none
                                    && (f.width_pt.is_some_and(|w| w > 1.0)
                                        || f.x_pt.is_some()
                                        || f.x_align.is_some())))
                            && (f.x_pt.is_some()
                                || f.x_align.is_some()
                                || f.y_pt.is_some()
                                || f.y_align.is_some())
                    }) {
                        let bind_ml = bindings.last().unwrap().margin_left_pt;
                        let bind_mr = bindings.last().unwrap().margin_right_pt;
                        let cur_cols = compute_section_columns(sec, bind_ml, bind_mr);
                        let (col_x, col_w) = cur_cols[cur_col_idx.min(cur_cols.len() - 1)];
                        let is_vertical_spine = fp.width_pt.is_some_and(|w| w > 0.5 && w <= 24.0)
                            && fp.height_pt.is_some_and(|h| h >= 72.0);
                        let bdr_pad_l = ir
                            .borders
                            .left
                            .map_or(0.0, |b| b.space_pt + b.width_pt);
                        let bdr_pad_r = ir
                            .borders
                            .right
                            .map_or(0.0, |b| b.space_pt + b.width_pt);
                        let bdr_pad_t = ir
                            .borders
                            .top
                            .map_or(0.0, |b| b.space_pt + b.width_pt);
                        let box_w = fp.width_pt.filter(|&w| w > 1.0).unwrap_or(col_w);
                        let layout_w = if is_vertical_spine {
                            fp.height_pt.unwrap_or(144.0).max(24.0)
                        } else {
                            (box_w - bdr_pad_l - bdr_pad_r).max(12.0)
                        };
                        let frame_lines = if (layout_w - primary_col_w).abs() > 0.5 {
                            layout_paragraph_lines(
                                ir,
                                layout_w,
                                &doc.settings,
                                pool,
                                math_measurer,
                                None,
                            )
                        } else {
                            lines.clone()
                        };
                        let fx = if let Some(x_pt) = fp.x_pt {
                            match fp.h_anchor {
                                AnchorRelH::Page => x_pt,
                                AnchorRelH::Margin => bind_ml + x_pt,
                                _ => col_x + x_pt,
                            }
                        } else if let Some(xa) = fp.x_align {
                            let (ref_x, ref_w) = match fp.h_anchor {
                                AnchorRelH::Page => (0.0, sec.page_width_pt),
                                AnchorRelH::Margin => (bind_ml, (sec.page_width_pt - bind_ml - bind_mr).max(1.0)),
                                _ => (col_x, col_w),
                            };
                            match xa {
                                ParaAlign::Right => ref_x + (ref_w - box_w).max(0.0),
                                ParaAlign::Center => ref_x + ((ref_w - box_w) * 0.5).max(0.0),
                                _ => ref_x,
                            }
                        } else {
                            col_x
                        };
                        let frame_anchor_y = if matches!(fp.v_anchor, AnchorRelV::Paragraph | AnchorRelV::Line) {
                            cur_y
                                + compute_inter_block_gap(
                                    prev_meta.as_ref(),
                                    meta,
                                    &doc.settings,
                                    at_col_top,
                                    false,
                                )
                        } else {
                            cur_y
                        };
                        let fy = if let Some(ya) = fp.y_align {
                            let (v_orig, v_span) = match fp.v_anchor {
                                AnchorRelV::Page => (0.0, sec.page_height_pt),
                                _ => (
                                    sec.margins.top_pt,
                                    (sec.page_height_pt - sec.margins.top_pt - sec.margins.bottom_pt)
                                        .max(0.0),
                                ),
                            };
                            let lines_h: f64 = frame_lines.iter().map(|l| l.height_pt).sum();
                            let eff_h = fp
                                .height_pt
                                .filter(|&h| h > 0.5)
                                .unwrap_or_else(|| lines_h.max(14.4));
                            match ya {
                                CellVAlign::Top => v_orig,
                                CellVAlign::Center => v_orig + ((v_span - eff_h) * 0.5).max(0.0),
                                CellVAlign::Bottom => (v_orig + v_span - eff_h).max(v_orig),
                            }
                        } else if let Some(y_pt) = fp.y_pt {
                            match fp.v_anchor {
                                AnchorRelV::Page => y_pt,
                                AnchorRelV::Margin => sec.margins.top_pt + y_pt,
                                _ => frame_anchor_y + y_pt,
                            }
                        } else {
                            frame_anchor_y
                        };
                        if is_vertical_spine {
                            let mut rot_ops = Vec::new();
                            let mut ly = 0.0f64;
                            for fl in &frame_lines {
                                emit_line_draw_cmds(
                                    &mut rot_ops,
                                    fl,
                                    0.0,
                                    ly,
                                    &doc.settings,
                                    pool,
                                    math_measurer,
                                    None,
                                );
                                ly += fl.height_pt;
                            }
                            pages.last_mut().unwrap().fg_ops.push(DrawCmd::RotatedGroup {
                                pivot_x: fx + box_w,
                                pivot_y: fy,
                                angle_deg: 90.0,
                                ops: rot_ops,
                            });
                        } else {
                            let continuing_same_frame = prev_body_frame
                                .as_ref()
                                .is_some_and(|&(pg_n, prev_fp, _)| pg_n == pages.len() && prev_fp == fp);

                            let frame_has_visible = fp.width_pt.is_some_and(|w| w > 1.0)
                                || !frame_lines.iter().all(line_is_visually_empty)
                                || ir.borders != BoxBorders::default()
                                || ir.bg_color.is_some()
                                || !ir.anchored_images.is_empty()
                                || !ir.anchored_textboxes.is_empty();
                            // Two-pass page-anchored wrapping frame resolution: when a `vAnchor="page|margin"`
                            // wrapping frame appears mid-page and overlaps already-placed text on the current
                            // page (such as an earlier column or lines above `fy`), re-layout the current page
                            // from its checkpoint with this frame's full exclusion band pre-seeded.
                            if sec_has_page_wrap_frames
                                && frame_has_visible
                                && !continuing_same_frame
                                && !fp.wrap_none
                                && matches!(fp.v_anchor, AnchorRelV::Page | AnchorRelV::Margin)
                                && !page_frame_retry_done.contains(&b_idx)
                                && page_preseeded_frames.len() < 3
                            {
                                let mut grp_ly = fy + bdr_pad_t + ir.space_before_pt;
                                for fl in &frame_lines {
                                    grp_ly += fl.height_pt;
                                }
                                grp_ly += ir.space_after_pt;
                                let mut k = b_idx + 1;
                                while let Some(PreparedBlock::Paragraph {
                                    ir: kir,
                                    lines: klines,
                                    ..
                                }) = prepared.get(k)
                                {
                                    if kir.frame_pr != Some(fp) {
                                        break;
                                    }
                                    grp_ly += kir.space_before_pt;
                                    let k_fl = if (layout_w - primary_col_w).abs() > 0.5 {
                                        layout_paragraph_lines(
                                            kir,
                                            layout_w,
                                            &doc.settings,
                                            pool,
                                            math_measurer,
                                            None,
                                        )
                                    } else {
                                        klines.clone()
                                    };
                                    for fl in &k_fl {
                                        grp_ly += fl.height_pt;
                                    }
                                    grp_ly += kir.space_after_pt;
                                    k += 1;
                                }
                                let ex_l = fx - fp.h_space_pt;
                                let ex_r = fx + box_w + fp.h_space_pt;
                                let ex_t = fy - fp.v_space_pt;
                                let grp_h = fp
                                    .height_pt
                                    .filter(|&h| h > 1.0)
                                    .unwrap_or(0.0)
                                    .max(grp_ly - fy)
                                    .max(12.0);
                                let ex_b = fy + grp_h + fp.v_space_pt;
                                let overlaps_placed = ex_t < cur_y - 1.0
                                    || (cur_col_idx > 0 && ex_l < col_x - 2.0);
                                if overlaps_placed {
                                    if let Some(cp) = page_cp.clone() {
                                        if cp.page_count == pages.len() {
                                            let left_gap = ex_l - col_x;
                                            let right_gap = (col_x + col_w) - ex_r;
                                            let wrap_mode = if (cur_cols.len() > 1
                                                && box_w >= col_w * 0.85)
                                                || (left_gap < 36.0 && right_gap < 36.0)
                                            {
                                                WrapMode::TopAndBottom
                                            } else {
                                                WrapMode::Square(WrapSide::BothSides)
                                            };
                                            let frame_ex = FloatExclusion {
                                                x_left_pt: ex_l,
                                                x_right_pt: ex_r,
                                                y_top_pt: ex_t,
                                                y_bottom_pt: ex_b,
                                                wrap_mode,
                                            };
                                            page_preseeded_frames.push((b_idx, frame_ex));
                                            page_frame_retry_done.push(b_idx);
                                            if let Some(pg) = pages.last_mut() {
                                                pg.ops.truncate(cp.ops_len);
                                                pg.bg_ops.truncate(cp.bg_ops_len);
                                                pg.fg_ops.truncate(cp.fg_ops_len);
                                            }
                                            if let Some(bind) = bindings.last_mut() {
                                                bind.content_bottom_y = cp.bind_content_bottom_y;
                                            }
                                            outlines.truncate(cp.outlines_len);
                                            cur_col_idx = cp.cur_col_idx;
                                            cur_y = cp.cur_y;
                                            body_top_y = cp.body_top_y;
                                            body_bottom_y = cp.body_bottom_y;
                                            at_col_top = cp.at_col_top;
                                            is_first_page_of_sec = cp.is_first_page_of_sec;
                                            page_started_by_auto_overflow =
                                                cp.page_started_by_auto_overflow;
                                            suppress_next_para_gap = cp.suppress_next_para_gap;
                                            prev_meta = cp.prev_meta.clone();
                                            col_region = cp.col_region;
                                            fn_state = cp.fn_state.clone();
                                            live_balanced_page = cp.live_balanced_page;
                                            logical_page_counter = cp.logical_page_counter;
                                            line_num_next = cp.line_num_next;
                                            line_num_last_page_idx = cp.line_num_last_page_idx;
                                            line_num_last_sec_idx = cp.line_num_last_sec_idx;
                                            prev_body_frame = None;
                                            page_exclusions = cp.page_exclusions.clone();
                                            page_exclusions.extend(
                                                page_preseeded_frames.iter().map(|(_, e)| *e),
                                            );
                                            page_float_table_boxes.truncate(cp.float_tbl_boxes_len);
                                            page_anchor_boxes.truncate(cp.anchor_boxes_len);
                                            exclusions_page_count = pages.len();
                                            pending_resume_token = cp.start_token;
                                            next_b_idx = cp.start_b_idx;
                                            continue;
                                        }
                                    }
                                }
                            }

                            let mut ly = if continuing_same_frame {
                                prev_body_frame.unwrap().2 + ir.space_before_pt
                            } else {
                                fy + bdr_pad_t + ir.space_before_pt
                            };
                            let content_lines_h: f64 = frame_lines.iter().map(|l| l.height_pt).sum();
                            let para_span_h = content_lines_h.max(12.0);
                            let page_ops = &mut pages.last_mut().unwrap().fg_ops;
                            if let Some(bg) = ir.bg_color {
                                page_ops.push(DrawCmd::FillRect {
                                    x: fx,
                                    y: ly - bdr_pad_t,
                                    w: box_w,
                                    h: para_span_h + bdr_pad_t,
                                    color: bg,
                                });
                            }
                            if ir.borders != BoxBorders::default() {
                                emit_paragraph_box_decorations(
                                    page_ops,
                                    ir,
                                    fx,
                                    box_w,
                                    ly - bdr_pad_t,
                                    para_span_h + bdr_pad_t,
                                    !continuing_same_frame,
                                    true,
                                );
                            }
                            for fl in &frame_lines {
                                emit_line_draw_cmds(
                                    page_ops,
                                    fl,
                                    fx + bdr_pad_l,
                                    ly,
                                    &doc.settings,
                                    pool,
                                    math_measurer,
                                    None,
                                );
                                ly += fl.height_pt;
                            }
                            ly += ir.space_after_pt;
                            prev_body_frame = Some((pages.len(), fp, ly));
                            if !fp.wrap_none {
                                if pages.len() != exclusions_page_count {
                                    page_exclusions.clear();
                                    exclusions_page_count = pages.len();
                                }
                                let ex_l = fx - fp.h_space_pt;
                                let ex_r = fx + box_w + fp.h_space_pt;
                                let ex_t = fy - fp.v_space_pt;
                                let box_h = fp
                                    .height_pt
                                    .filter(|&h| h > 1.0)
                                    .unwrap_or(0.0)
                                    .max(ly - fy)
                                    .max(12.0);
                                let ex_b = fy + box_h + fp.v_space_pt;
                                let already_preseeded = page_preseeded_frames
                                    .iter()
                                    .any(|&(tb, _)| tb == b_idx);
                                if continuing_same_frame {
                                    if let Some(last_ex) = page_exclusions.last_mut() {
                                        if (last_ex.x_left_pt - ex_l).abs() < 0.5
                                            && (last_ex.y_top_pt - ex_t).abs() < 0.5
                                        {
                                            last_ex.y_bottom_pt = last_ex.y_bottom_pt.max(ex_b);
                                        }
                                    }
                                } else if !already_preseeded
                                    && ex_r > col_x + 2.0
                                    && ex_l < col_x + col_w - 2.0
                                {
                                    let left_gap = ex_l - col_x;
                                    let right_gap = (col_x + col_w) - ex_r;
                                    let wrap_mode = if (cur_cols.len() > 1
                                        && box_w >= col_w * 0.85)
                                        || (left_gap < 36.0 && right_gap < 36.0)
                                    {
                                        WrapMode::TopAndBottom
                                    } else {
                                        WrapMode::Square(WrapSide::BothSides)
                                    };
                                    page_exclusions.push(FloatExclusion {
                                        x_left_pt: ex_l,
                                        x_right_pt: ex_r,
                                        y_top_pt: ex_t,
                                        y_bottom_pt: ex_b,
                                        wrap_mode,
                                    });
                                }
                            }
                        }
                        page_started_by_auto_overflow = false;
                        continue;
                    }
                    prev_body_frame = None;

                    // Check `keep_lines` / `keep_next` / `widow_control` before placing the first line.
                    // Block overflow checks only at the true top of a fresh column/page (not mid-page Continuous start).
                    // Suppress trailing empty spacer/section-carrier paragraphs in two exact Word cases:
                    // (a) final empty paragraph(s) of a Continuous end-of-document tail;
                    // (b) 1..=3 trailing empty paragraphs immediately after a table before a page-breaking
                    //     section break (`nextPage`/`oddPage`/`evenPage`).
                    let rem_blocks = prepared.len().saturating_sub(b_idx);
                    let prev_nonempty_block = prepared[..b_idx]
                        .iter()
                        .rev()
                        .find(|blk| !is_pure_empty_para_block(blk));
                    let prev_nonempty_is_table =
                        prev_nonempty_block.is_some_and(|blk| matches!(blk, PreparedBlock::Table { .. }));
                    let prev_nonempty_is_floating_table = matches!(
                        prev_nonempty_block,
                        Some(PreparedBlock::Table { table, .. }) if table.floating.is_some()
                    );
                    let is_final_cont_empty = can_continue_on_same_page
                        && sec_idx + 1 == doc.sections.len()
                        && b_idx + 1 == prepared.len()
                        && is_pure_empty_para_block(&prepared[b_idx]);
                    let is_pre_empty_final_cont = next_sec_is_empty_final_continuous
                        && rem_blocks <= 3
                        && prepared[b_idx..].iter().all(&is_pure_empty_para_block)
                        && !at_col_top
                        && cur_col_idx + 1 >= cols.len();
                    let next_sec_is_cont_after_table = doc
                        .sections
                        .get(sec_idx + 1)
                        .is_some_and(|ns| {
                            ns.break_kind == SectionBreakKind::Continuous
                                && ns.cols_num <= 1
                                && matches!(ns.blocks.first(), Some(BlockIR::Table(_)))
                        });
                    let is_post_table_sec_break_empty =
                        (next_sec_is_page_break || next_sec_is_cont_after_table)
                            && prev_nonempty_is_table
                            && rem_blocks <= 3
                            && prepared[b_idx..].iter().all(&is_pure_empty_para_block)
                            && !at_col_top
                            && cur_col_idx + 1 >= cols.len();
                    let next_is_bare_page_break = matches!(
                        prepared.get(b_idx + 1),
                        Some(PreparedBlock::Paragraph { ir: nir, lines: nlines, .. })
                            if nlines.len() == 1
                                && nlines[0].ends_with_page_break
                                && line_is_visually_empty(&nlines[0])
                                && nir.anchored_images.is_empty()
                                && nir.anchored_textboxes.is_empty()
                                && nir.bg_color.is_none()
                                && nir.borders == BoxBorders::default()
                    );
                    let is_post_table_page_break_empty = next_is_bare_page_break
                        && prev_nonempty_is_table
                        && is_pure_empty_para_block(&prepared[b_idx])
                        && !at_col_top
                        && cur_col_idx + 1 >= cols.len();
                    let is_doc_end_compact_table_tail = sec_idx + 1 == doc.sections.len()
                        && b_idx + 1 == prepared.len()
                        && prev_nonempty_is_table
                        && !at_col_top
                        && cur_col_idx + 1 >= cols.len()
                        && ((ir.is_compact_table_tail_candidate
                            && (ir.p_mark_style.size_pt <= 8.05 || sec.margins.bottom_pt > 1.0))
                            || (prev_nonempty_is_floating_table
                                && is_pure_empty_para_block(&prepared[b_idx])));
                    let is_empty_cont_sec_before_page_break = can_continue_on_same_page
                        && next_sec_is_page_break
                        && prepared.iter().all(&is_pure_empty_para_block)
                        && (!at_col_top || cur_y > body_top_y + 1.0);
                    let is_balanced_col_break_empty = col_region.balance_target.is_some()
                        && cols.len() >= 3
                        && cur_col_idx + 1 < cols.len()
                        && b_idx + 1 < prepared.len()
                        && !at_col_top
                        && is_pure_empty_para_block(&prepared[b_idx]);
                    let is_trailing_empty_para = is_final_cont_empty
                        || is_pre_empty_final_cont
                        || is_post_table_sec_break_empty
                        || is_post_table_page_break_empty
                        || is_doc_end_compact_table_tail
                        || is_empty_cont_sec_before_page_break
                        || is_balanced_col_break_empty;
                    let at_fresh_col_top_pre =
                        resume_tok_from_cp > 0 || (at_col_top && (cur_y - body_top_y).abs() < 1.0);
                    if !at_fresh_col_top_pre {
                        let page_fn_bottom_y = body_bottom_y - fn_state.reserved_h;
                        let eff_bottom_y = col_region.effective_col_bottom_y(
                            cur_col_idx,
                            cols.len(),
                            page_fn_bottom_y,
                        );
                        let starts_with_bare_break = lines.first().is_some_and(|l| {
                            (l.ends_with_column_break
                                || (l.ends_with_page_break && !empty_break_has_line_height))
                                && line_is_visually_empty(l)
                        });
                        let para_h = if suppress_empty_break_mark || starts_with_bare_break {
                            0.0
                        } else {
                            pbdr_top_ext + lines_visual_span(lines) + pbdr_bot_ext
                        };
                        let full_col_h = (body_bottom_y - body_top_y).max(48.0);
                        let rem_h = eff_bottom_y - (cur_y + gap);
                        let rem_page_h = page_fn_bottom_y - (cur_y + gap);
                        // Under MS Word `widowControl` (ECMA-376 §17.3.1.44), a 2- or 3-line paragraph
                        // cannot be split without creating either an orphan (1+2) or a widow (2+1), so
                        // all 3 lines must remain together when moving across a page boundary —
                        // including any footnotes referenced by those opening lines.
                        let open_line_cnt = if suppress_empty_break_mark || starts_with_bare_break {
                            0
                        } else if lines.first().is_some_and(|l| l.ends_with_column_break || l.ends_with_page_break) {
                            1
                        } else if ir.widow_control && (lines.len() == 2 || lines.len() == 3) {
                            lines.len()
                        } else if ir.widow_control && lines.len() >= 4 {
                            2
                        } else {
                            1.min(lines.len())
                        };
                        let fn_extra_for_lines = |cnt: usize| -> f64 {
                            if cnt == 0 || doc.footnotes.is_empty() {
                                return 0.0;
                            }
                            let mut fids: Vec<i64> = Vec::new();
                            for ln in &lines[..cnt.min(lines.len())] {
                                for &fid in &ln.referenced_footnotes {
                                    if !fids.contains(&fid) {
                                        fids.push(fid);
                                    }
                                }
                            }
                            if fids.is_empty() {
                                return 0.0;
                            }
                            fn_state
                                .measure_splittable_min_delta(&fids, fn_w_key, &footnote_render_cache)
                                .unwrap_or_else(|| {
                                    fn_state.measure_new_delta(&fids, fn_w_key, &footnote_render_cache)
                                })
                        };
                        let opening_fn_extra = if ir.widow_control
                            && lines.len() >= 2
                            && !ir.keep_next
                            && !ir.keep_lines
                        {
                            fn_extra_for_lines(open_line_cnt)
                        } else {
                            0.0
                        };
                        let para_fn_extra = if ir.keep_lines {
                            fn_extra_for_lines(lines.len())
                        } else {
                            opening_fn_extra
                        };
                        // Preserve the full line slot height (including proportional leading and
                        // `space_after`) of a styled empty document-final paragraph above an
                        // active footnote area so final-page overflow matches MS Word.
                        let trailing_empty_fn_slot_extra = if sec_idx + 1 == doc.sections.len()
                            && b_idx + 1 == prepared.len()
                            && !doc.footnotes.is_empty()
                            && !fn_state.entries.is_empty()
                            && ir.has_explicit_ppr
                            && ir.inlines.is_empty()
                            && ir.anchored_images.is_empty()
                            && ir.anchored_textboxes.is_empty()
                            && ir.space_after_pt >= 6.0
                            && lines.len() == 1
                            && !lines[0].ends_with_page_break
                            && !lines[0].ends_with_column_break
                            && (lines[0].height_pt - ir.p_mark_style.size_pt) > 3.0
                        {
                            (lines[0].height_pt - lines[0].visual_height_pt).max(0.0)
                                + ir.space_after_pt
                        } else {
                            0.0
                        };
                        let min_opening_text_h = if suppress_empty_break_mark || starts_with_bare_break {
                            0.0
                        } else if lines.first().is_some_and(|l| l.ends_with_column_break || l.ends_with_page_break) {
                            pbdr_top_ext + lines[0].visual_height_pt
                        } else if ir.widow_control && (lines.len() == 2 || lines.len() == 3) {
                            pbdr_top_ext + lines_visual_span(lines) + pbdr_bot_ext
                        } else if ir.widow_control && lines.len() >= 4 {
                            pbdr_top_ext + lines[0].height_pt + lines[1].visual_height_pt
                        } else {
                            pbdr_top_ext
                                + lines.first().map_or(0.0, |l| l.visual_height_pt)
                                + trailing_empty_fn_slot_extra
                        };
                        let min_opening_h = min_opening_text_h + opening_fn_extra;
                        let min_opening_overflows = min_opening_text_h > rem_h + 0.05
                            || (opening_fn_extra > 0.0 && min_opening_h > rem_page_h + 0.05);
                        if is_trailing_empty_para && min_opening_overflows {
                            if let Some(pg) = pages.last_mut() {
                                let anchor_x = cols[cur_col_idx.min(cols.len() - 1)].0;
                                let anchor_y = cur_y.min(body_bottom_y);
                                for inl in &ir.inlines {
                                    if let InlineIR::ReviewAnchor(card_id) = inl {
                                        pg.ops.push(DrawCmd::ReviewAnchor {
                                            x: anchor_x,
                                            y: anchor_y,
                                            card_id: *card_id,
                                        });
                                    }
                                }
                            }
                            prev_meta = Some(meta.clone());
                            continue;
                        }

                        let para_h_with_fn = para_h + para_fn_extra;
                        let need_keep_lines = !starts_with_bare_break
                            && ir.keep_lines
                            && (para_h > rem_h + 0.05
                                || (para_fn_extra > 0.0 && para_h_with_fn > rem_page_h + 0.05))
                            && para_h_with_fn <= full_col_h;
                        let need_widow_open = !starts_with_bare_break
                            && min_opening_overflows
                            && min_opening_h <= full_col_h;
                        let para_has_page_break = lines.iter().any(|l| l.ends_with_page_break);
                        let need_keep_next = !starts_with_bare_break
                            && ir.keep_next
                            && !para_has_page_break
                            && keep_next_chain_requires_break(
                                &prepared,
                                b_idx,
                                rem_h,
                                full_col_h,
                                &doc.settings,
                                fn_state.reserved_h > 0.0,
                            );

                        let need_retro_page_defer = page_retro_defer_to_next_page.contains(&b_idx);
                        if need_keep_lines || need_widow_open || need_keep_next || need_retro_page_defer {
                            let prev_pages_len = pages.len();
                            if at_col_top && col_region.top_y > body_top_y + 1.0 {
                                cur_col_idx = cols.len().saturating_sub(1);
                            }
                            advance_column_or_page(
                                &mut pages,
                                &mut bindings,
                                &mut fn_state,
                                &mut col_region,
                                &mut cur_col_idx,
                                &mut cur_y,
                                &mut body_top_y,
                                &mut body_bottom_y,
                                &mut at_col_top,
                                &mut prev_meta,
                                &mut is_first_page_of_sec,
                                &mut logical_page_counter,
                            );
                            if pages.len() > prev_pages_len {
                                page_started_by_auto_overflow = true;
                                if sec_has_page_wrap_frames {
                                    let aborted_preseed = page_preseeded_frames
                                        .last()
                                        .is_some_and(|&(trig_b, _)| b_idx < trig_b);
                                    if aborted_preseed {
                                        next_b_idx = b_idx;
                                        continue;
                                    }
                                    page_preseeded_frames.clear();
                                    page_frame_retry_done.clear();
                                    page_retro_defer_to_next_page.clear();
                                    page_fixed_anchor_y.clear();
                                    if let (Some(pg), Some(bind)) = (pages.last(), bindings.last()) {
                                        page_cp = Some(PageFrameCheckpoint {
                                            page_count: pages.len(),
                                            start_b_idx: b_idx,
                                            start_token: 0,
                                            cur_col_idx,
                                            cur_y,
                                            body_top_y,
                                            body_bottom_y,
                                            at_col_top,
                                            is_first_page_of_sec,
                                            page_started_by_auto_overflow,
                                            suppress_next_para_gap,
                                            prev_meta: prev_meta.clone(),
                                            col_region,
                                            fn_state: fn_state.clone(),
                                            live_balanced_page,
                                            logical_page_counter,
                                            ops_len: pg.ops.len(),
                                            bg_ops_len: pg.bg_ops.len(),
                                            fg_ops_len: pg.fg_ops.len(),
                                            outlines_len: outlines.len(),
                                            bind_content_bottom_y: bind.content_bottom_y,
                                            line_num_next,
                                            line_num_last_page_idx,
                                            line_num_last_sec_idx,
                                            page_exclusions: Vec::new(),
                                            float_tbl_boxes_len: page_float_table_boxes.len(),
                                            anchor_boxes_len: page_anchor_boxes.len(),
                                        });
                                    }
                                }
                                if can_live_balance && cur_col_idx == 0 && at_col_top {
                                    recompute_live_balance(
                                        &mut col_region,
                                        &mut live_balanced_page,
                                        b_idx,
                                        0,
                                        body_top_y,
                                        body_bottom_y,
                                        fn_state.reserved_h,
                                        sec_carried_after,
                                    );
                                }
                            }
                            if pages.len() != exclusions_page_count {
                                page_exclusions.clear();
                                exclusions_page_count = pages.len();
                            }
                            // If the opening paragraph of a new section (`b_idx == 0`) overflowed
                            // onto a fresh page, MS Word preserves its `space_before` at page top.
                            // Inside a mid-page continuous multi-column section, the opening block
                            // of a subsequent column on the same page also collapses its explicit
                            // `space_before` against the outgoing section's `space_after`.
                            gap = if b_idx == 0 && pages.len() > prev_pages_len {
                                (compute_inter_block_gap(None, meta, &doc.settings, true, true)
                                    - block_sec_carried_after)
                                    .max(0.0)
                            } else if pages.len() == prev_pages_len
                                && cur_col_idx > 0
                                && can_continue_on_same_page
                                && !next_is_continuous
                                && col_region.sec_page_idx == 0
                                && cur_y > body_top_y + 1.0
                                && !meta.before_auto
                                && !meta.contextual_spacing
                                && meta.space_before_pt > cont_mid_page_carried_after
                            {
                                (meta.space_before_pt.max(0.0) - cont_mid_page_carried_after).max(0.0)
                            } else {
                                0.0
                            };
                            joins_prev_bdr = false;
                            pbdr_top_ext = para_border_top_extent(None, &ir.borders);
                        }
                    }

                    // A paragraph opening with a bare `<w:br w:type="column"/>` immediately transitions
                    // to the next column without adding its `space_before` onto the preceding column.
                    let starts_with_bare_col_break = !ir.page_break_before
                        && lines.first().is_some_and(|l| {
                            l.ends_with_column_break && line_is_visually_empty(l)
                        });
                    if starts_with_bare_col_break {
                        gap = 0.0;
                    }
                    let prev_after_used = if at_col_top {
                        0.0
                    } else {
                        prev_meta
                            .as_ref()
                            .map_or(0.0, |pm| {
                                let suppressed_ctx = !pm.is_table
                                    && !meta.is_table
                                    && pm.style_id.is_some()
                                    && pm.style_id == meta.style_id
                                    && pm.contextual_spacing;
                                let suppressed_list = !pm.is_table
                                    && !meta.is_table
                                    && meta.num_id.is_some()
                                    && meta.num_id == pm.num_id
                                    && pm.after_auto;
                                if suppressed_ctx || suppressed_list {
                                    0.0
                                } else {
                                    pm.space_after_pt
                                }
                            })
                            .min(gap)
                    };
                    let pre_gap_content_y = cur_y;
                    let mut para_box_top_y = cur_y + prev_after_used;
                    cur_y += gap;

                    // If a non-background paragraph-anchored float with wrapping does not fit on the
                    // remainder of the current page (and fits on a fresh page), either advance
                    // before anchoring (for short/empty carriers or floats anchored at the top) or,
                    // for multi-line paragraphs whose opening lines fit before `offset_y_pt`, defer
                    // the overflowing float to the continuation page so text wraps naturally.
                    let at_fresh_col_top_flt =
                        resume_tok_from_cp > 0 || (at_col_top && (cur_y - body_top_y).abs() < 1.0);
                    let mut deferred_ovf_imgs: Vec<usize> = Vec::new();
                    let mut deferred_ovf_tbs: Vec<usize> = Vec::new();
                    if !at_fresh_col_top_flt
                        && (!ir.anchored_images.is_empty() || !ir.anchored_textboxes.is_empty())
                    {
                        let eff_bottom_y = col_region.effective_col_bottom_y(
                            cur_col_idx,
                            cols.len(),
                            body_bottom_y - fn_state.reserved_h,
                        );
                        let full_col_h = (body_bottom_y - body_top_y).max(48.0);
                        let can_split_para_before_float = !ir.keep_lines
                            && !ir.inlines.is_empty()
                            && lines.len() >= 3
                            && {
                                let open_h = if ir.widow_control {
                                    lines[0].height_pt + lines[1].visual_height_pt
                                } else {
                                    lines[0].visual_height_pt
                                };
                                cur_y + pbdr_top_ext + open_h <= eff_bottom_y + 0.05
                            };
                        let mut ovf_img_idxs: Vec<usize> = Vec::new();
                        let mut ovf_tb_idxs: Vec<usize> = Vec::new();
                        let mut all_ovf_deferrable = can_split_para_before_float;
                        for (idx, anc) in ir.anchored_images.iter().enumerate() {
                            if anc.after_page_break {
                                continue;
                            }
                            let base_y = if anc.rel_v == AnchorRelV::Paragraph {
                                para_box_top_y
                            } else {
                                cur_y
                            };
                            let fits_clamped_below_para = anc.behind_doc
                                && anc.offset_y_pt > 0.0
                                && base_y + anc.height_pt <= eff_bottom_y + 1.0;
                            let collides_existing_tb = anc.wrap_mode == WrapMode::TopAndBottom
                                && matches!(anc.rel_v, AnchorRelV::Paragraph | AnchorRelV::Line)
                                && anc.offset_y_pt >= 0.0
                                && anc.height_pt <= (sec.page_height_pt - body_top_y).max(full_col_h)
                                && page_exclusions.iter().any(|ex| {
                                    ex.wrap_mode == WrapMode::TopAndBottom
                                        && base_y + anc.offset_y_pt < ex.y_bottom_pt - 1.0
                                        && base_y + anc.offset_y_pt + anc.height_pt
                                            > ex.y_top_pt + 1.0
                                        && ex.y_bottom_pt + anc.height_pt > eff_bottom_y + 1.0
                                });
                            let is_ovf = !fits_clamped_below_para
                                && anc.wrap_mode != WrapMode::None
                                && matches!(anc.rel_v, AnchorRelV::Paragraph | AnchorRelV::Line)
                                && anc.offset_y_pt <= full_col_h * 0.45
                                && (collides_existing_tb
                                    || (anc.height_pt <= full_col_h
                                        && (base_y + anc.offset_y_pt + anc.height_pt
                                            > eff_bottom_y + 1.0)));
                            if is_ovf {
                                ovf_img_idxs.push(idx);
                                if anc.offset_y_pt <= 18.0 {
                                    all_ovf_deferrable = false;
                                }
                            }
                        }
                        for (idx, tb) in ir.anchored_textboxes.iter().enumerate() {
                            if tb.after_page_break {
                                continue;
                            }
                            let base_y = if tb.rel_v == AnchorRelV::Paragraph {
                                para_box_top_y
                            } else {
                                cur_y
                            };
                            let is_ovf = tb.wrap_mode != WrapMode::None
                                && matches!(tb.rel_v, AnchorRelV::Paragraph | AnchorRelV::Line)
                                && tb.offset_y_pt <= full_col_h * 0.45
                                && tb.height_pt <= full_col_h
                                && (base_y + tb.offset_y_pt + tb.height_pt > eff_bottom_y + 1.0);
                            if is_ovf {
                                ovf_tb_idxs.push(idx);
                                if tb.offset_y_pt <= 18.0 {
                                    all_ovf_deferrable = false;
                                }
                            }
                        }
                        let has_any_ovf = !ovf_img_idxs.is_empty() || !ovf_tb_idxs.is_empty();
                        if has_any_ovf && all_ovf_deferrable {
                            deferred_ovf_imgs = ovf_img_idxs;
                            deferred_ovf_tbs = ovf_tb_idxs;
                        } else if has_any_ovf {
                            let prev_pages_len = pages.len();
                            if at_col_top && col_region.top_y > body_top_y + 1.0 {
                                cur_col_idx = cols.len().saturating_sub(1);
                            }
                            advance_column_or_page(
                                &mut pages,
                                &mut bindings,
                                &mut fn_state,
                                &mut col_region,
                                &mut cur_col_idx,
                                &mut cur_y,
                                &mut body_top_y,
                                &mut body_bottom_y,
                                &mut at_col_top,
                                &mut prev_meta,
                                &mut is_first_page_of_sec,
                                &mut logical_page_counter,
                            );
                            if pages.len() > prev_pages_len {
                                page_started_by_auto_overflow = true;
                            }
                            if pages.len() != exclusions_page_count {
                                page_exclusions.clear();
                                exclusions_page_count = pages.len();
                            }
                            para_box_top_y = cur_y;
                            joins_prev_bdr = false;
                            pbdr_top_ext = para_border_top_extent(None, &ir.borders);
                        }
                    }

                    // Mid-paragraph anchor deferral: when a paragraph splits across pages and
                    // an anchor (`<w:drawing>` / `<w:pict>`) resides in a run whose tokens fall
                    // onto the continuation page, defer that anchor onto the continuation page
                    // rather than drawing it onto the outgoing page.
                    if resume_tok_from_cp == 0
                        && !ir.inlines.is_empty()
                        && lines.len() >= 2
                        && (!ir.anchored_images.is_empty() || !ir.anchored_textboxes.is_empty())
                    {
                        let has_mid_para_anchor = ir.anchored_images.iter().enumerate().any(|(i, a)| {
                            !a.after_page_break
                                && a.anchor_inline_idx > 0
                                && !deferred_ovf_imgs.contains(&i)
                        }) || ir.anchored_textboxes.iter().enumerate().any(|(i, t)| {
                            !t.after_page_break
                                && t.anchor_inline_idx > 0
                                && !deferred_ovf_tbs.contains(&i)
                        });
                        if has_mid_para_anchor {
                            let eff_bot_mid = col_region.effective_col_bottom_y(
                                cur_col_idx,
                                cols.len(),
                                body_bottom_y - fn_state.reserved_h,
                            );
                            let mut sim_col = cur_col_idx;
                            let mut sim_y_mid = cur_y + pbdr_top_ext;
                            let mut sim_at_top = at_col_top;
                            let mut last_tok_on_page = 0usize;
                            let mut splits_page = false;
                            for ln in lines.iter() {
                                if !sim_at_top
                                    && sim_y_mid + ln.visual_height_pt > eff_bot_mid + 0.05
                                {
                                    if sim_col + 1 < cols.len() {
                                        sim_col += 1;
                                        sim_y_mid = col_region.top_y;
                                    } else {
                                        splits_page = true;
                                        break;
                                    }
                                }
                                sim_y_mid += ln.height_pt;
                                sim_at_top = false;
                                last_tok_on_page = ln.token_end;
                            }
                            if splits_page && last_tok_on_page > 0 {
                                let tok_offsets = paragraph_inline_token_offsets(
                                    ir,
                                    primary_col_w,
                                    &doc.settings,
                                    pool,
                                    math_measurer,
                                    None,
                                );
                                for (i, a) in ir.anchored_images.iter().enumerate() {
                                    if !a.after_page_break
                                        && a.anchor_inline_idx > 0
                                        && !deferred_ovf_imgs.contains(&i)
                                    {
                                        let atok = tok_offsets
                                            .get(a.anchor_inline_idx)
                                            .copied()
                                            .unwrap_or(0);
                                        if atok >= last_tok_on_page {
                                            deferred_ovf_imgs.push(i);
                                        }
                                    }
                                }
                                for (i, t) in ir.anchored_textboxes.iter().enumerate() {
                                    if !t.after_page_break
                                        && t.anchor_inline_idx > 0
                                        && !deferred_ovf_tbs.contains(&i)
                                    {
                                        let atok = tok_offsets
                                            .get(t.anchor_inline_idx)
                                            .copied()
                                            .unwrap_or(0);
                                        if atok >= last_tok_on_page {
                                            deferred_ovf_tbs.push(i);
                                        }
                                    }
                                }
                            }
                        }
                    }

                    cur_y += pbdr_top_ext;
                    let para_start_y = cur_y;

                    // Place anchored drawings & textboxes attached to this paragraph in Z-order
                    // (`behindDoc` -> `bg_ops`, foreground -> `fg_ops`) and register text-wrap exclusions.
                    // Anchors appearing after an inline `<w:br w:type="page"/>` are deferred until
                    // the post-break page is created.
                    let pre_anchor_exclusions_len = page_exclusions.len();
                    let has_post_break_anchors = ir.anchored_images.iter().any(|a| a.after_page_break)
                        || ir.anchored_textboxes.iter().any(|t| t.after_page_break);
                    let mut post_break_anchors_placed = !has_post_break_anchors;
                    let mut deferred_ovf_placed =
                        deferred_ovf_imgs.is_empty() && deferred_ovf_tbs.is_empty();
                    if resume_tok_from_cp == 0
                        && (ir.anchored_images.iter().any(|a| !a.after_page_break)
                            || ir.anchored_textboxes.iter().any(|t| !t.after_page_break))
                    {
                        let bind_ml = bindings.last().unwrap().margin_left_pt;
                        let bind_mr = bindings.last().unwrap().margin_right_pt;
                        let cur_cols = compute_section_columns(sec, bind_ml, bind_mr);
                        let (col_x, col_w) = cur_cols[cur_col_idx.min(cur_cols.len() - 1)];
                        let filter = if deferred_ovf_placed {
                            AnchorFilter::ByBreak(false)
                        } else {
                            AnchorFilter::ExcludeOverflow {
                                imgs: &deferred_ovf_imgs,
                                tbs: &deferred_ovf_tbs,
                            }
                        };
                        let (eff_anchor_box_top_y, eff_anchor_start_y, skip_dup_exclusions) =
                            if let Some(&(fx_box, fx_start)) = page_fixed_anchor_y.get(&b_idx) {
                                (fx_box, fx_start, true)
                            } else {
                                (para_box_top_y, para_start_y, false)
                            };
                        let mut dummy_exclusions = Vec::new();
                        let ex_target: &mut Vec<FloatExclusion> = if skip_dup_exclusions {
                            &mut dummy_exclusions
                        } else {
                            &mut page_exclusions
                        };
                        let is_even_mirrored = doc.settings.mirror_margins
                            && bindings
                                .last()
                                .is_some_and(|b| b.logical_page_number.is_multiple_of(2));
                        let cur_page_num = pages.len();
                        place_paragraph_anchors(
                            ir,
                            filter,
                            sec,
                            bind_ml,
                            bind_mr,
                            col_x,
                            col_w,
                            is_even_mirrored,
                            body_top_y,
                            body_bottom_y,
                            eff_anchor_box_top_y,
                            eff_anchor_start_y,
                            cur_page_num,
                            pages.last_mut().unwrap(),
                            ex_target,
                            &mut page_anchor_boxes,
                            &doc.settings,
                            pool,
                            math_measurer,
                        );
                        if skip_dup_exclusions {
                            for ex in dummy_exclusions {
                                let already_seeded = page_preseeded_frames.iter().any(|&(tb, se)| {
                                    tb == b_idx
                                        && (se.x_left_pt - ex.x_left_pt).abs() < 0.5
                                        && (se.x_right_pt - ex.x_right_pt).abs() < 0.5
                                        && (se.y_top_pt - ex.y_top_pt).abs() < 0.5
                                        && (se.y_bottom_pt - ex.y_bottom_pt).abs() < 0.5
                                });
                                if !already_seeded {
                                    page_exclusions.push(ex);
                                }
                            }
                        }
                        // Two-pass retroactive float wrap: when a foreground wrapping anchor's
                        // top clearance (`distT` or negative `offset_y`) intrudes upward into the
                        // preceding paragraph on the same page (or a prior column in a multi-column
                        // page), re-layout the page from its checkpoint with that exclusion
                        // pre-seeded while pinning the anchor's vertical origin, matching MS Word.
                        let has_fg_retro_anchor = ir.anchored_images.iter().any(|a| {
                            !a.behind_doc
                                && a.wrap_mode != WrapMode::None
                                && (a.dist_top_pt > 0.5
                                    || a.offset_y_pt < -0.5
                                    || matches!(
                                        a.rel_v,
                                        AnchorRelV::Page | AnchorRelV::Margin | AnchorRelV::TopMargin
                                    ))
                        }) || ir.anchored_textboxes.iter().any(|t| {
                            !t.behind_doc
                                && t.wrap_mode != WrapMode::None
                                && (t.dist_top_pt > 0.5
                                    || t.offset_y_pt < -0.5
                                    || matches!(
                                        t.rel_v,
                                        AnchorRelV::Page | AnchorRelV::Margin | AnchorRelV::TopMargin
                                    ))
                        });
                        if !skip_dup_exclusions
                            && has_fg_retro_anchor
                            && sec_has_page_wrap_frames
                            && !at_col_top
                            && !page_frame_retry_done.contains(&b_idx)
                            && page_preseeded_frames.len() < 3
                            && page_exclusions.len() > pre_anchor_exclusions_len
                            && prev_meta.as_ref().is_none_or(|pm| !pm.is_table)
                        {
                            let retro_ex: Vec<FloatExclusion> = page_exclusions
                                [pre_anchor_exclusions_len..]
                                .iter()
                                .copied()
                                .filter(|ex| {
                                    ex.wrap_mode != WrapMode::None
                                        && ex.x_right_pt > col_x + 2.0
                                        && ex.x_left_pt < col_x + col_w - 2.0
                                        && ex.y_bottom_pt > body_top_y + 1.0
                                        && (ex.y_top_pt < pre_gap_content_y - 0.5
                                            || (cur_col_idx > 0 && ex.x_left_pt < col_x - 2.0))
                                })
                                .collect();
                            if !retro_ex.is_empty() {
                                if let Some(cp) = page_cp.clone() {
                                    if cp.page_count == pages.len() {
                                        for ex in retro_ex {
                                            page_preseeded_frames.push((b_idx, ex));
                                        }
                                        page_frame_retry_done.push(b_idx);
                                        page_fixed_anchor_y
                                            .insert(b_idx, (para_box_top_y, para_start_y));
                                        if let Some(pg) = pages.last_mut() {
                                            pg.ops.truncate(cp.ops_len);
                                            pg.bg_ops.truncate(cp.bg_ops_len);
                                            pg.fg_ops.truncate(cp.fg_ops_len);
                                        }
                                        if let Some(bind) = bindings.last_mut() {
                                            bind.content_bottom_y = cp.bind_content_bottom_y;
                                        }
                                        outlines.truncate(cp.outlines_len);
                                        cur_col_idx = cp.cur_col_idx;
                                        cur_y = cp.cur_y;
                                        body_top_y = cp.body_top_y;
                                        body_bottom_y = cp.body_bottom_y;
                                        at_col_top = cp.at_col_top;
                                        is_first_page_of_sec = cp.is_first_page_of_sec;
                                        page_started_by_auto_overflow =
                                            cp.page_started_by_auto_overflow;
                                        suppress_next_para_gap = cp.suppress_next_para_gap;
                                        prev_meta = cp.prev_meta.clone();
                                        col_region = cp.col_region;
                                        fn_state = cp.fn_state.clone();
                                        live_balanced_page = cp.live_balanced_page;
                                        logical_page_counter = cp.logical_page_counter;
                                        line_num_next = cp.line_num_next;
                                        line_num_last_page_idx = cp.line_num_last_page_idx;
                                        line_num_last_sec_idx = cp.line_num_last_sec_idx;
                                        prev_body_frame = None;
                                        page_exclusions = cp.page_exclusions.clone();
                                        page_exclusions.extend(
                                            page_preseeded_frames.iter().map(|(_, e)| *e),
                                        );
                                        page_float_table_boxes.truncate(cp.float_tbl_boxes_len);
                                        page_anchor_boxes.truncate(cp.anchor_boxes_len);
                                        exclusions_page_count = pages.len();
                                        pending_resume_token = cp.start_token;
                                        next_b_idx = cp.start_b_idx;
                                        continue;
                                    }
                                }
                            }
                        }
                    }

                    // Reflow paragraph lines when active page float exclusions intersect this column,
                    // when the active column width differs from `primary_col_w` (unequal columns or
                    // continuous section inheriting a prior page's margins), OR when `<w:mirrorIndents/>`
                    // alters paragraph indents on an even page.
                    // An empty anchor-carrier paragraph does not push its own blank line below
                    // side-wrapped floats (`Square`/`Tight`/`Through`) it anchors, whereas
                    // `TopAndBottom` floats still push the carrier paragraph below their band.
                    let filtered_exclusions_for_para: Option<Vec<FloatExclusion>> = if ir
                        .inlines
                        .is_empty()
                        && ir.list_marker.is_none()
                        && page_exclusions.len() > pre_anchor_exclusions_len
                    {
                        let mut v = page_exclusions[..pre_anchor_exclusions_len].to_vec();
                        for ex in &page_exclusions[pre_anchor_exclusions_len..] {
                            // Hairline decorative rules (`<= 2pt x 2pt` extent, e.g. Google Docs
                            // `<hr>` anchors) with `wrapTopAndBottom` must not push their own
                            // empty carrier paragraph downward into an extra offset loop.
                            let is_hairline_rule = (ex.x_right_pt - ex.x_left_pt) <= 2.0
                                && (ex.y_bottom_pt - ex.y_top_pt) <= 2.0;
                            if ex.wrap_mode == WrapMode::TopAndBottom && !is_hairline_rule {
                                v.push(*ex);
                            }
                        }
                        Some(v)
                    } else {
                        None
                    };
                    let active_exclusions_for_para: &[FloatExclusion] =
                        filtered_exclusions_for_para
                            .as_deref()
                            .unwrap_or(&page_exclusions);
                    let mut active_even_page =
                        bindings.last().is_some_and(|b| b.logical_page_number.is_multiple_of(2));
                    let mut mirrored_ir_storage =
                        mirrored_paragraph_for_page(ir, active_even_page, &doc.settings);
                    let (mut active_col_w, mut active_has_floats, mut wrapped_lines_storage): (
                        f64,
                        bool,
                        Option<Vec<LaidOutLine>>,
                    ) = {
                        let eff_ir = mirrored_ir_storage.as_ref().unwrap_or(ir);
                        let bind_ml = bindings.last().unwrap().margin_left_pt;
                        let bind_mr = bindings.last().unwrap().margin_right_pt;
                        let cur_cols = compute_section_columns(sec, bind_ml, bind_mr);
                        let (col_x, col_w) = cur_cols[cur_col_idx.min(cur_cols.len() - 1)];
                        let has_float_hit = !active_exclusions_for_para.is_empty()
                            && active_exclusions_for_para.iter().any(|ex| {
                                ex.wrap_mode != WrapMode::None
                                    && ex.y_bottom_pt > cur_y + 0.5
                                    && ex.x_right_pt > col_x - 36.0
                                    && ex.x_left_pt < col_x + col_w + 36.0
                            });
                        let width_differs = (col_w - primary_col_w).abs() > 0.5
                            || mirrored_ir_storage.is_some();
                        if has_float_hit {
                            let eff_bottom_y = col_region.effective_col_bottom_y(
                                cur_col_idx,
                                cols.len(),
                                body_bottom_y - fn_state.reserved_h,
                            );
                            let mut wlines = layout_paragraph_lines_with_floats_from_token(
                                eff_ir,
                                col_x,
                                col_w,
                                cur_y,
                                eff_bottom_y,
                                resume_tok_from_cp,
                                active_exclusions_for_para,
                                &doc.settings,
                                pool,
                                math_measurer,
                                None,
                            );
                            let own_before = (gap - prev_after_used).max(0.0);
                            if resume_tok_from_cp == 0
                                && own_before > 0.05
                                && eff_ir.inlines.is_empty()
                                && page_exclusions.len() > pre_anchor_exclusions_len
                                && wlines.first().is_some_and(|l| l.y_skip_before_pt > 0.5)
                            {
                                let jumped_y = cur_y + wlines[0].y_skip_before_pt;
                                let hit_own_tb = page_exclusions[pre_anchor_exclusions_len..]
                                    .iter()
                                    .any(|ex| {
                                        ex.wrap_mode == WrapMode::TopAndBottom
                                            && (jumped_y - ex.y_bottom_pt).abs() <= 1.0
                                    });
                                if hit_own_tb {
                                    wlines[0].y_skip_before_pt += own_before;
                                }
                            }
                            (col_w, true, Some(wlines))
                        } else if width_differs || resume_tok_from_cp > 0 {
                            (
                                col_w,
                                false,
                                Some(layout_paragraph_lines_from_token(
                                    eff_ir,
                                    col_w,
                                    resume_tok_from_cp,
                                    &doc.settings,
                                    pool,
                                    math_measurer,
                                    None,
                                )),
                            )
                        } else {
                            (primary_col_w, false, None)
                        }
                    };

                    // Record PDF outline bookmark at the first line of heading paragraphs.
                    let mut recorded_outline = resume_tok_from_cp > 0;
                    let mut lines_on_this_col = 0usize;
                    let mut seg_top_y = cur_y;
                    let mut active_start_token = resume_tok_from_cp;
                    let suppressed_after = prepared.get(b_idx + 1).is_some_and(|nb| match nb {
                        PreparedBlock::Paragraph { meta: nm, .. } => {
                            let same_ctx_style = meta.contextual_spacing
                                && meta.style_id.is_some()
                                && nm.style_id == meta.style_id;
                            let same_list_auto = !doc.settings.dont_use_html_autospacing
                                && meta.after_auto
                                && nm.before_auto
                                && meta.num_id.is_some()
                                && nm.num_id == meta.num_id;
                            same_ctx_style || same_list_auto
                        }
                        _ => false,
                    });
                    let para_eff_after = if suppressed_after {
                        0.0
                    } else {
                        meta.space_after_pt
                    };

                    let mut l_idx = 0usize;
                    loop {
                        let (total_lines, line, next_line_opt, prev_tok_end_if_overflow, para_any_line_rev) = {
                            let active_lines: &[LaidOutLine] = wrapped_lines_storage
                                .as_deref()
                                .unwrap_or(lines.as_slice());
                            let total = active_lines.len();
                            if l_idx >= total {
                                break;
                            }
                            let cur_l = active_lines[l_idx].clone();
                            let next_l = if l_idx + 1 < total {
                                Some(active_lines[l_idx + 1].clone())
                            } else {
                                None
                            };
                            let prev_tok = if l_idx > 0 {
                                active_lines[l_idx - 1].token_end
                            } else {
                                active_start_token
                            };
                            let any_rev = active_lines.iter().any(|l| l.has_revision);
                            (total, cur_l, next_l, prev_tok, any_rev)
                        };
                        let delta_fn_h = fn_state.measure_new_delta(
                            &line.referenced_footnotes,
                            fn_w_key,
                            &footnote_render_cache,
                        );
                        let page_fn_bottom_y = body_bottom_y - fn_state.reserved_h;
                        let eff_bottom_y = col_region.effective_col_bottom_y(
                            cur_col_idx,
                            cols.len(),
                            page_fn_bottom_y,
                        );
                        let line_y_with_skip = cur_y + line.y_skip_before_pt;

                        // Widow check: if 2 lines remain (`l_idx + 2 == total_lines`), both fit on a fresh
                        // column, at least 1 line was already placed here, and `line[l_idx]` fits while
                        // `line[l_idx + 1]` would overflow onto the next page alone, move both together.
                        let next_delta_fn_h = if let Some(ref nl) = next_line_opt {
                            let mut combined = line.referenced_footnotes.clone();
                            combined.extend_from_slice(&nl.referenced_footnotes);
                            let full_d =
                                fn_state.measure_new_delta(&combined, fn_w_key, &footnote_render_cache);
                            if full_d > 0.0 {
                                fn_state
                                    .measure_splittable_min_delta(
                                        &combined,
                                        fn_w_key,
                                        &footnote_render_cache,
                                    )
                                    .unwrap_or(full_d)
                            } else {
                                0.0
                            }
                        } else {
                            delta_fn_h
                        };
                        let cur_fits_col_and_fn = line_y_with_skip + line.visual_height_pt <= eff_bottom_y + 0.05
                            && (delta_fn_h <= 0.0
                                || line_y_with_skip + line.visual_height_pt + delta_fn_h
                                    <= page_fn_bottom_y + 0.05);
                        let widow_push = ir.widow_control
                            && total_lines >= 4
                            && lines_on_this_col >= 1
                            && l_idx + 2 == total_lines
                            && cur_fits_col_and_fn
                            && next_line_opt.as_ref().is_some_and(|nl| {
                                let nl_y = line_y_with_skip + line.height_pt + nl.y_skip_before_pt;
                                // Above an existing footnote band, fixed FE lines and numbered
                                // outline paragraphs must leave their trailing gap. Check it
                                // during lookahead so the last two lines move together.
                                let tail_after = if fn_state.reserved_h > 0.0
                                    && !ir.after_auto
                                    && !ir.contextual_spacing
                                    && !ir.bidi
                                    && ((doc.settings.use_fe_layout
                                        && matches!(ir.line_spacing, LineSpacingRule::Exact(_)))
                                        || (ir.list_marker.is_some() && ir.outline_level.is_some()))
                                {
                                    ir.space_after_pt
                                } else {
                                    0.0
                                };
                                nl_y + nl.visual_height_pt + tail_after > eff_bottom_y + 0.05
                                    || (next_delta_fn_h > 0.0
                                        && nl_y + nl.visual_height_pt + next_delta_fn_h
                                            > page_fn_bottom_y + 0.05)
                            });

                        let kn_tail_n = if ir.widow_control { 2 } else { 1 };
                        let keep_next_tail_push = doc.settings.compatibility_mode >= 15
                            && ir.keep_next
                            && !ir.keep_lines
                            && b_idx + 1 < prepared.len()
                            && total_lines >= kn_tail_n * 2
                            && lines_on_this_col >= kn_tail_n
                            && l_idx + kn_tail_n == total_lines
                            && cur_fits_col_and_fn
                            && {
                                let active_lines: &[LaidOutLine] = wrapped_lines_storage
                                    .as_deref()
                                    .unwrap_or(lines.as_slice());
                                if active_lines.iter().any(|l| l.ends_with_page_break) {
                                    false
                                } else {
                                    let tail_sum_h: f64 = active_lines[l_idx..]
                                        .iter()
                                        .map(|tl| tl.height_pt + tl.y_skip_before_pt)
                                        .sum();
                                    let next_meta = match &prepared[b_idx + 1] {
                                        PreparedBlock::Paragraph { meta: nm, .. }
                                        | PreparedBlock::Table { meta: nm, .. } => nm,
                                    };
                                    let next_gap = compute_inter_block_gap(
                                        Some(meta),
                                        next_meta,
                                        &doc.settings,
                                        false,
                                        false,
                                    );
                                    let tail_and_gap = tail_sum_h + pbdr_bot_ext + next_gap;
                                    let rem_after_tail = eff_bottom_y - (cur_y + tail_and_gap);
                                    let full_col_h = (body_bottom_y - body_top_y).max(48.0);
                                    let next_budget = (full_col_h - tail_and_gap).max(0.0);
                                    keep_next_chain_requires_break(
                                        &prepared,
                                        b_idx + 1,
                                        rem_after_tail,
                                        next_budget,
                                        &doc.settings,
                                        fn_state.reserved_h > 0.0,
                                    )
                                }
                            };

                        let at_fresh_col_top = at_col_top && (cur_y - body_top_y).abs() < 1.0;
                        let is_empty_anchor_carrier_at_page_top = at_col_top
                            && lines_on_this_col == 0
                            && line_is_visually_empty(&line)
                            && (!ir.anchored_images.is_empty() || !ir.anchored_textboxes.is_empty())
                            && pages.last().is_some_and(|p| p.ops.is_empty());
                        let is_bare_col_brk =
                            line.ends_with_column_break && line_is_visually_empty(&line);
                        let eff_line_vis_h = if is_bare_col_brk
                            || (line.ends_with_page_break
                                && line_is_visually_empty(&line)
                                && !empty_break_has_line_height)
                        {
                            0.0
                        } else if fn_state.reserved_h > 0.0
                            && ir.bidi
                            && total_lines == 1
                            && !ir.after_auto
                            && !ir.contextual_spacing
                            && ir.space_after_pt > 0.0
                            && matches!(ir.line_spacing, LineSpacingRule::Auto(m) if m > 1.0)
                            && line_is_visually_empty(&line)
                        {
                            // A standalone RTL spacer has no ink to clip. Its paragraph
                            // mark and following space must both clear the separator.
                            line.height_pt + ir.space_after_pt
                        } else if (fn_state.reserved_h > 0.0 || delta_fn_h > 0.0)
                            && matches!(ir.line_spacing, LineSpacingRule::Auto(m) if m >= 1.45)
                        {
                            // Above a footnote separator on the same page, Word 2013+ (`compat >= 15`)
                            // reserves the full proportional line advance, whereas Word <= 2010
                            // (`compat <= 14`) reserves up to ~1.55x proportional advance into the
                            // separator clearance.
                            if doc.settings.compatibility_mode <= 14 {
                                let extra = (line.height_pt - line.visual_height_pt).max(0.0);
                                line.visual_height_pt + extra.min(line.visual_height_pt * 0.55)
                            } else {
                                line.height_pt
                            }
                        } else {
                            line.visual_height_pt
                        };
                        let eff_line_vis_h = if doc.settings.suppress_bottom_spacing
                            && ir.endnote_separator.is_none()
                            && line.bot_extra_lead_pt > 0.05
                            && eff_line_vis_h > 1.0
                        {
                            (eff_line_vis_h - line.bot_extra_lead_pt).max(1.0)
                        } else {
                            eff_line_vis_h
                        };
                        let min_splittable_fn_h = if delta_fn_h > 0.0 {
                            fn_state.measure_splittable_min_delta(
                                &line.referenced_footnotes,
                                fn_w_key,
                                &footnote_render_cache,
                            )
                        } else {
                            None
                        };
                        let fn_split_fits = min_splittable_fn_h.is_some_and(|min_h| {
                            line_y_with_skip + line.height_pt + min_h <= page_fn_bottom_y + 0.05
                        });
                        let col_overflow = line_y_with_skip + eff_line_vis_h > eff_bottom_y + 0.05;
                        let page_fn_overflow = delta_fn_h > 0.0
                            && (line_y_with_skip + eff_line_vis_h + delta_fn_h
                                > page_fn_bottom_y + 0.05)
                            && !fn_split_fits;
                        let overflows = !is_bare_col_brk
                            && !is_empty_anchor_carrier_at_page_top
                            && (!at_fresh_col_top || line.y_skip_before_pt > 0.5)
                            && (col_overflow || page_fn_overflow);

                        if overflows || widow_push || keep_next_tail_push {
                            if overflows && is_trailing_empty_para && lines_on_this_col == 0 {
                                break;
                            }
                            // Flush paragraph shading/borders for the lines placed on the outgoing column.
                            if lines_on_this_col > 0 && (ir.bg_color.is_some() || ir.borders != BoxBorders::default()) {
                                let eff_ir = mirrored_ir_storage.as_ref().unwrap_or(ir);
                                let cur_cols = compute_section_columns(
                                    sec,
                                    bindings.last().unwrap().margin_left_pt,
                                    bindings.last().unwrap().margin_right_pt,
                                );
                                let (col_x, col_w) = cur_cols[cur_col_idx.min(cur_cols.len() - 1)];
                                emit_paragraph_box_decorations(
                                    &mut pages.last_mut().unwrap().ops,
                                    eff_ir,
                                    col_x,
                                    col_w,
                                    seg_top_y,
                                    cur_y - seg_top_y,
                                    seg_top_y == para_start_y && !joins_prev_bdr,
                                    false,
                                );
                                if seg_top_y == para_start_y && joins_prev_bdr {
                                    emit_paragraph_between_border(
                                        &mut pages.last_mut().unwrap().ops,
                                        eff_ir,
                                        col_x,
                                        col_w,
                                        seg_top_y,
                                    );
                                }
                            }

                            let prev_token_end = prev_tok_end_if_overflow;
                            let prev_pages_len = pages.len();
                            if overflows
                                && at_col_top
                                && lines_on_this_col == 0
                                && col_region.top_y > body_top_y + 1.0
                            {
                                cur_col_idx = cols.len().saturating_sub(1);
                            }

                            advance_column_or_page(
                                &mut pages,
                                &mut bindings,
                                &mut fn_state,
                                &mut col_region,
                                &mut cur_col_idx,
                                &mut cur_y,
                                &mut body_top_y,
                                &mut body_bottom_y,
                                &mut at_col_top,
                                &mut prev_meta,
                                &mut is_first_page_of_sec,
                                &mut logical_page_counter,
                            );
                            if pages.len() > prev_pages_len {
                                page_started_by_auto_overflow = true;
                                if sec_has_page_wrap_frames {
                                    let aborted_preseed = page_preseeded_frames
                                        .last()
                                        .is_some_and(|&(trig_b, _)| b_idx < trig_b);
                                    if aborted_preseed {
                                        break;
                                    }
                                    page_preseeded_frames.clear();
                                    page_frame_retry_done.clear();
                                    page_retro_defer_to_next_page.clear();
                                    page_fixed_anchor_y.clear();
                                    if let (Some(pg), Some(bind)) = (pages.last(), bindings.last()) {
                                        page_cp = Some(PageFrameCheckpoint {
                                            page_count: pages.len(),
                                            start_b_idx: b_idx,
                                            start_token: prev_token_end,
                                            cur_col_idx,
                                            cur_y,
                                            body_top_y,
                                            body_bottom_y,
                                            at_col_top,
                                            is_first_page_of_sec,
                                            page_started_by_auto_overflow,
                                            suppress_next_para_gap,
                                            prev_meta: prev_meta.clone(),
                                            col_region,
                                            fn_state: fn_state.clone(),
                                            live_balanced_page,
                                            logical_page_counter,
                                            ops_len: pg.ops.len(),
                                            bg_ops_len: pg.bg_ops.len(),
                                            fg_ops_len: pg.fg_ops.len(),
                                            outlines_len: outlines.len(),
                                            bind_content_bottom_y: bind.content_bottom_y,
                                            line_num_next,
                                            line_num_last_page_idx,
                                            line_num_last_sec_idx,
                                            page_exclusions: Vec::new(),
                                            float_tbl_boxes_len: page_float_table_boxes.len(),
                                            anchor_boxes_len: page_anchor_boxes.len(),
                                        });
                                    }
                                }
                                if can_live_balance && cur_col_idx == 0 && at_col_top {
                                    let sub_for_live = if prev_token_end == 0 {
                                        0
                                    } else {
                                        let live_src = if col_region.sec_page_idx >= 1 && !has_unequal_cols {
                                            prepared_own.as_deref().unwrap_or(&prepared)
                                        } else {
                                            &prepared
                                        };
                                        match &live_src[b_idx] {
                                            PreparedBlock::Paragraph { lines: ls, .. } => ls
                                                .iter()
                                                .position(|ol| ol.token_end > prev_token_end)
                                                .unwrap_or(ls.len()),
                                            _ => 0,
                                        }
                                    };
                                    recompute_live_balance(
                                        &mut col_region,
                                        &mut live_balanced_page,
                                        b_idx,
                                        sub_for_live,
                                        body_top_y,
                                        body_bottom_y,
                                        fn_state.reserved_h,
                                        sec_carried_after,
                                    );
                                }
                            }
                            if pages.len() != exclusions_page_count {
                                page_exclusions.clear();
                                exclusions_page_count = pages.len();
                            }
                            lines_on_this_col = 0;
                            seg_top_y = cur_y;

                            // If the new column has a different width, mirror-indent parity changed,
                            // prior float wrap, or active float exclusions, reflow the remaining tokens cleanly.
                            let bind_ml = bindings.last().unwrap().margin_left_pt;
                            let bind_mr = bindings.last().unwrap().margin_right_pt;
                            let new_cols = compute_section_columns(sec, bind_ml, bind_mr);
                            let (new_col_x, new_col_w) = new_cols[cur_col_idx.min(new_cols.len() - 1)];
                            if !deferred_ovf_placed && pages.len() > prev_pages_len {
                                let is_even_mirrored = doc.settings.mirror_margins
                                    && bindings
                                        .last()
                                        .is_some_and(|b| b.logical_page_number.is_multiple_of(2));
                                let cur_page_num = pages.len();
                                place_paragraph_anchors(
                                    ir,
                                    AnchorFilter::OnlyOverflow {
                                        imgs: &deferred_ovf_imgs,
                                        tbs: &deferred_ovf_tbs,
                                    },
                                    sec,
                                    bind_ml,
                                    bind_mr,
                                    new_col_x,
                                    new_col_w,
                                    is_even_mirrored,
                                    body_top_y,
                                    body_bottom_y,
                                    cur_y,
                                    cur_y,
                                    cur_page_num,
                                    pages.last_mut().unwrap(),
                                    &mut page_exclusions,
                                    &mut page_anchor_boxes,
                                    &doc.settings,
                                    pool,
                                    math_measurer,
                                );
                                deferred_ovf_placed = true;
                            }
                            let new_even_page =
                                bindings.last().is_some_and(|b| b.logical_page_number.is_multiple_of(2));
                            let mirror_changed = new_even_page != active_even_page && ir.mirror_indents;
                            if mirror_changed {
                                active_even_page = new_even_page;
                                mirrored_ir_storage =
                                    mirrored_paragraph_for_page(ir, active_even_page, &doc.settings);
                            }
                            let eff_ir = mirrored_ir_storage.as_ref().unwrap_or(ir);
                            let new_has_float_hit = !page_exclusions.is_empty()
                                && page_exclusions.iter().any(|ex| {
                                    ex.wrap_mode != WrapMode::None
                                        && ex.y_bottom_pt > cur_y + 0.5
                                        && ex.x_right_pt > new_col_x - 36.0
                                        && ex.x_left_pt < new_col_x + new_col_w + 36.0
                                });
                            let need_reflow_here = (new_col_w - active_col_w).abs() > 0.5
                                || mirror_changed
                                || active_has_floats
                                || new_has_float_hit;
                            if need_reflow_here {
                                let new_eff_bot = col_region.effective_col_bottom_y(
                                    cur_col_idx,
                                    cols.len(),
                                    body_bottom_y - fn_state.reserved_h,
                                );
                                let reflowed = if new_has_float_hit {
                                    layout_paragraph_lines_with_floats_from_token(
                                        eff_ir,
                                        new_col_x,
                                        new_col_w,
                                        cur_y,
                                        new_eff_bot,
                                        prev_token_end,
                                        &page_exclusions,
                                        &doc.settings,
                                        pool,
                                        math_measurer,
                                        None,
                                    )
                                } else {
                                    layout_paragraph_lines_from_token(
                                        eff_ir,
                                        new_col_w,
                                        prev_token_end,
                                        &doc.settings,
                                        pool,
                                        math_measurer,
                                        None,
                                    )
                                };
                                active_col_w = new_col_w;
                                active_has_floats = new_has_float_hit;
                                active_start_token = prev_token_end;
                                wrapped_lines_storage = Some(reflowed);
                                l_idx = 0;
                                continue;
                            }
                        } else if line.y_skip_before_pt > 0.0 {
                            let extra_lead = if line.items.is_empty() || line.y_skip_from_clear_break {
                                0.0
                            } else {
                                (line.height_pt - line.visual_height_pt).max(0.0)
                            };
                            cur_y = line_y_with_skip + extra_lead;
                            if lines_on_this_col == 0 {
                                seg_top_y = cur_y;
                            }
                        }

                        let mut para_tail_reserve = 0.0f64;
                        if !line.referenced_footnotes.is_empty() {
                            let active_lines: &[LaidOutLine] = wrapped_lines_storage
                                .as_deref()
                                .unwrap_or(lines.as_slice());
                            let rem_lines = active_lines.len().saturating_sub(l_idx + 1);
                            if (1..=2).contains(&rem_lines) {
                                let rem_h: f64 = active_lines[l_idx + 1..]
                                    .iter()
                                    .map(|rl| rl.height_pt + rl.y_skip_before_pt)
                                    .sum();
                                let full_need = fn_state.measure_new_delta(
                                    &line.referenced_footnotes,
                                    fn_w_key,
                                    &footnote_render_cache,
                                );
                                let min_need = fn_state
                                    .measure_splittable_min_delta(
                                        &line.referenced_footnotes,
                                        fn_w_key,
                                        &footnote_render_cache,
                                    )
                                    .unwrap_or(full_need);
                                let avail_after_tail = body_bottom_y
                                    - fn_state.reserved_h
                                    - (cur_y + line.height_pt + rem_h);
                                if avail_after_tail >= min_need - 0.05 {
                                    para_tail_reserve = rem_h;
                                }
                            }
                        }
                        let commit_avail_fn = (body_bottom_y
                            - fn_state.reserved_h
                            - (cur_y + line.height_pt + para_tail_reserve))
                            .max(0.0);
                        let should_split_fn = !line.referenced_footnotes.is_empty()
                            && fn_state
                                .measure_splittable_min_delta(
                                    &line.referenced_footnotes,
                                    fn_w_key,
                                    &footnote_render_cache,
                                )
                                .is_some_and(|min_h| commit_avail_fn >= min_h - 0.05);
                        if should_split_fn {
                            fn_state.commit_new_with_budget(
                                &line.referenced_footnotes,
                                fn_w_key,
                                &footnote_render_cache,
                                commit_avail_fn,
                            );
                        } else {
                            fn_state.commit_new(
                                &line.referenced_footnotes,
                                fn_w_key,
                                &footnote_render_cache,
                            );
                        }

                        if !recorded_outline {
                            if let Some(lvl) = ir.outline_level {
                                let title = extract_paragraph_plain_text(ir);
                                if !title.is_empty() {
                                    outlines.push(PlacedOutlineEntry {
                                        level: lvl,
                                        title,
                                        page_index: pages.len() - 1,
                                        y_pt: (cur_y - 8.0).max(0.0),
                                    });
                                }
                            }
                            recorded_outline = true;
                        }

                        let cur_cols = compute_section_columns(
                            sec,
                            bindings.last().unwrap().margin_left_pt,
                            bindings.last().unwrap().margin_right_pt,
                        );
                        let (col_x, col_w) = cur_cols[cur_col_idx.min(cur_cols.len() - 1)];

                        let empty_page_before_line = cur_col_idx == 0
                            && pages.last().is_some_and(|p| p.ops.is_empty());

                        // Absorb a leading `<w:br w:type="page"/>` inside a non-empty paragraph
                        // (`total_lines > 1`) when the paragraph landed on an otherwise empty page
                        // reached via automatic pagination overflow (even if blank spacer lines
                        // overflowed ahead of it), while keeping standalone blank-page breaks intact.
                        if line.ends_with_page_break
                            && line_is_visually_empty(&line)
                            && total_lines > 1
                            && empty_page_before_line
                            && page_started_by_auto_overflow
                            && at_col_top
                            && (cur_y - body_top_y).abs() < 1.0
                        {
                            cur_y = body_top_y;
                            at_col_top = true;
                            page_started_by_auto_overflow = false;
                            l_idx += 1;
                            continue;
                        }

                        if ir.is_endnote_body
                            && ir.endnote_separator.is_none()
                            && at_col_top
                            && page_started_by_auto_overflow
                            && (cur_y - body_top_y).abs() < 1.0
                        {
                            if let Some((half_slot, _sep_bidi)) = doc.endnote_cont_sep_pt {
                                let ry = cur_y + half_slot;
                                pages.last_mut().unwrap().ops.push(DrawCmd::StrokeLine {
                                    x1: col_x,
                                    y1: ry,
                                    x2: col_x + col_w,
                                    y2: ry,
                                    stroke: BorderStroke {
                                        width_pt: 0.5,
                                        color: RgbColor::BLACK,
                                        dash: DashKind::Solid,
                                        space_pt: 0.0,
                                    },
                                });
                                cur_y += half_slot * 2.0;
                                at_col_top = false;
                                page_started_by_auto_overflow = false;
                            }
                        }

                        let suppress_top_trim = if doc.settings.suppress_top_spacing
                            && at_col_top
                            && (cur_y - body_top_y).abs() < 1.0
                            && !is_bare_col_brk
                            && ir.endnote_separator.is_none()
                            && line.top_extra_lead_pt > 0.05
                        {
                            line.top_extra_lead_pt
                        } else {
                            0.0
                        };

                        if let Some((half_slot, sep_bidi)) = ir.endnote_separator {
                            let rule_w = 144.0_f64.min(col_w);
                            let rx1 = if sep_bidi {
                                col_x + col_w - rule_w
                            } else {
                                col_x
                            };
                            let ry = cur_y + half_slot;
                            pages.last_mut().unwrap().ops.push(DrawCmd::StrokeLine {
                                x1: rx1,
                                y1: ry,
                                x2: rx1 + rule_w,
                                y2: ry,
                                stroke: BorderStroke {
                                    width_pt: 0.5,
                                    color: RgbColor::BLACK,
                                    dash: DashKind::Solid,
                                    space_pt: 0.0,
                                },
                            });
                        } else {
                            // Emit paragraph background slice BEFORE line glyphs so shading stays behind text.
                            let eff_ir_line = mirrored_ir_storage.as_ref().unwrap_or(ir);
                            if eff_ir_line.has_change_bar
                                && (eff_ir_line.has_para_level_change_bar
                                    || line.has_revision
                                    || !para_any_line_rev)
                                && !(line.ends_with_page_break
                                    && line_is_visually_empty(&line)
                                    && suppress_empty_break_mark)
                            {
                                let bar_x = change_bar_x_for_binding(
                                    sec,
                                    bindings.last(),
                                    doc.settings.mirror_margins,
                                );
                                // In MS Word, the revision bar on the final line of a revised
                                // paragraph extends across its effective post-paragraph spacing
                                // (`space_after`) up to the active column bottom.
                                let after_ext = if l_idx + 1 == total_lines
                                    && !line.ends_with_page_break
                                    && !line.ends_with_column_break
                                    && para_eff_after > 0.0
                                {
                                    para_eff_after.min(
                                        (eff_bottom_y - (cur_y + line.height_pt)).max(0.0),
                                    )
                                } else {
                                    0.0
                                };
                                pages.last_mut().unwrap().ops.push(DrawCmd::FillRect {
                                    x: bar_x - 0.375,
                                    y: cur_y,
                                    w: 0.75,
                                    h: line.height_pt + after_ext,
                                    color: RgbColor::BLACK,
                                });
                            }
                            if let Some(bg) = eff_ir_line.bg_color {
                                let bx = col_x + eff_ir_line.ind_left_pt;
                                let bw = (col_w - eff_ir_line.ind_left_pt - eff_ir_line.ind_right_pt).max(1.0);
                                pages.last_mut().unwrap().ops.push(DrawCmd::FillRect {
                                    x: bx,
                                    y: cur_y,
                                    w: bw,
                                    h: line.height_pt,
                                    color: bg,
                                });
                            }

                            emit_line_draw_cmds(
                                &mut pages.last_mut().unwrap().ops,
                                &line,
                                col_x,
                                cur_y - suppress_top_trim,
                                &doc.settings,
                                pool,
                                math_measurer,
                                None,
                            );

                            // Wide inline graphics inside multi-column layouts spill rightward
                            // across subsequent columns; record a column exclusion band so later
                            // columns on the same page do not overlap the protruding graphic.
                            if cur_cols.len() > 1 {
                                for (item_x, inline) in &line.items {
                                    let iw = match inline {
                                        PlacedInline::Image(img) => img.width_pt,
                                        PlacedInline::Composite(comp) => comp.width_pt,
                                        _ => 0.0,
                                    };
                                    if iw > 0.0 && col_x + *item_x + iw > col_x + col_w + 12.0 {
                                        page_exclusions.push(FloatExclusion {
                                            x_left_pt: col_x + *item_x,
                                            x_right_pt: col_x + *item_x + iw,
                                            y_top_pt: cur_y,
                                            y_bottom_pt: cur_y + line.height_pt,
                                            wrap_mode: WrapMode::TopAndBottom,
                                        });
                                    }
                                }
                            }

                            // Section margin line numbering (`<w:lnNumType/>`).
                            if let Some(ref ln) = sec.line_numbering {
                                if !ir.suppress_line_numbers
                                    && ir.frame_pr.is_none()
                                    && !(line.ends_with_page_break && line_is_visually_empty(&line))
                                {
                                    let cur_page_idx = pages.len().saturating_sub(1);
                                    let should_restart = match ln.restart {
                                        LineNumberRestart::Page => {
                                            cur_page_idx != line_num_last_page_idx
                                                || sec_idx != line_num_last_sec_idx
                                        }
                                        LineNumberRestart::Section => {
                                            sec_idx != line_num_last_sec_idx
                                        }
                                        LineNumberRestart::Continuous => {
                                            line_num_last_sec_idx == usize::MAX
                                        }
                                    };
                                    if should_restart {
                                        line_num_next = ln.start;
                                    }
                                    line_num_last_page_idx = cur_page_idx;
                                    line_num_last_sec_idx = sec_idx;
                                    let num = line_num_next;
                                    line_num_next = line_num_next.saturating_add(1);
                                    if ln.count_by > 0 && num % ln.count_by == 0 {
                                        let num_str = num.to_string();
                                        let segs = super::shaper::shape_text_run(
                                            pool,
                                            &num_str,
                                            &ln.style,
                                            false,
                                        );
                                        let num_w: f64 = segs.iter().map(|s| s.width_pt).sum();
                                        let bind_ml = bindings.last().unwrap().margin_left_pt;
                                        let dist = ln.distance_pt.unwrap_or(if bind_ml >= 108.0 {
                                            36.0
                                        } else {
                                            18.0
                                        });
                                        let mut nx = (col_x - dist - num_w).max(2.0);
                                        let baseline_y = cur_y + line.baseline_offset_pt;
                                        let page_ops = &mut pages.last_mut().unwrap().ops;
                                        for seg in segs {
                                            let sw = seg.width_pt;
                                            page_ops.push(DrawCmd::TextSegment {
                                                x: nx,
                                                baseline_y,
                                                seg,
                                            });
                                            nx += sw;
                                        }
                                    }
                                }
                            }
                        }

                        if !line_is_visually_empty(&line) || ir.endnote_separator.is_some() {
                            page_started_by_auto_overflow = false;
                        }
                        let is_bare_column_break =
                            line.ends_with_column_break && line_is_visually_empty(&line);
                        if !is_bare_column_break {
                            cur_y += (line.height_pt - suppress_top_trim).max(1.0);
                            at_col_top = false;
                            is_first_page_of_sec = false;
                            lines_on_this_col += 1;
                            col_region.record_y(cur_col_idx, cur_y);
                            if let Some(bind) = bindings.last_mut() {
                                bind.content_bottom_y = bind.content_bottom_y.max(cur_y);
                            }
                        }

                        if line.ends_with_page_break {
                            let eff_ir_line = mirrored_ir_storage.as_ref().unwrap_or(ir);
                            if eff_ir_line.borders != BoxBorders::default() {
                                emit_paragraph_box_decorations(
                                    &mut pages.last_mut().unwrap().ops,
                                    eff_ir_line,
                                    col_x,
                                    col_w,
                                    seg_top_y,
                                    cur_y - seg_top_y,
                                    seg_top_y == para_start_y && !joins_prev_bdr,
                                    l_idx + 1 == total_lines && !joins_next_bdr,
                                );
                            }
                            // A trailing explicit page break immediately before a page-breaking
                            // section transition (`nextPage` / `oddPage` / `evenPage`) is absorbed
                            // by the section break rather than creating an extra blank page.
                            let absorbed_by_next_section = l_idx + 1 == total_lines
                                && b_idx + 1 == prepared.len()
                                && doc
                                    .sections
                                    .get(sec_idx + 1)
                                    .is_some_and(|ns| ns.break_kind != SectionBreakKind::Continuous);
                            let absorbed_by_doc_end = l_idx + 1 == total_lines
                                && b_idx + 1 == prepared.len()
                                && sec_idx + 1 == doc.sections.len()
                                && line_is_visually_empty(&line)
                                && !ir.has_last_rendered_page_break
                                && !ir.has_change_bar;
                            if absorbed_by_next_section || absorbed_by_doc_end {
                                break;
                            }
                            if let (Some(pg), Some(bind)) = (pages.last_mut(), bindings.last_mut()) {
                                bind.content_bottom_y = bind.content_bottom_y.max(col_region.max_y);
                                col_region.emit_separators_if_needed(pg, sec, bind);
                            }
                            fn_state.flush(&mut pages, &mut bindings, body_bottom_y);
                            while !fn_state.entries.is_empty() {
                                let (_, bb) = start_new_page(
                                    &mut pages,
                                    &mut bindings,
                                    sec,
                                    sec_idx,
                                    false,
                                    &mut logical_page_counter,
                                );
                                fn_state.sync_page_layout(bindings.last());
                                fn_state.flush(&mut pages, &mut bindings, bb);
                            }
                            let is_first = is_first_page_of_sec;
                            is_first_page_of_sec = false;
                            let (bt, bb) = start_new_page(
                                &mut pages,
                                &mut bindings,
                                sec,
                                sec_idx,
                                is_first,
                                &mut logical_page_counter,
                            );
                            fn_state.sync_page_layout(bindings.last());
                            body_top_y = bt;
                            body_bottom_y = bb;
                            cur_col_idx = 0;
                            cur_y = bt;
                            // When a paragraph opens with `<w:br w:type="page"/>` followed by
                            // remaining runs in the same paragraph in Word <= 2010 (`compat <= 14`),
                            // MS Word applies the paragraph's `space_before` on the newly opened page.
                            if l_idx == 0
                                && line.items.is_empty()
                                && l_idx + 1 < total_lines
                                && ir.space_before_pt > 0.0
                                && doc.settings.compatibility_mode <= 14
                            {
                                cur_y += ir.space_before_pt;
                            }
                            at_col_top = true;
                            page_started_by_auto_overflow = false;
                            prev_meta = None;
                            lines_on_this_col = 0;
                            seg_top_y = cur_y;
                            col_region.sec_page_idx += 1;
                            col_region.top_y = bt;
                            col_region.max_y = bt;
                            col_region.max_y_with_after = bt;
                            col_region.used_cols = 0;
                            if pages.len() != exclusions_page_count {
                                page_exclusions.clear();
                                exclusions_page_count = pages.len();
                            }
                            if !post_break_anchors_placed {
                                post_break_anchors_placed = true;
                                let bind_ml = bindings.last().unwrap().margin_left_pt;
                                let bind_mr = bindings.last().unwrap().margin_right_pt;
                                let new_cols = compute_section_columns(sec, bind_ml, bind_mr);
                                let (new_col_x, new_col_w) = new_cols[cur_col_idx.min(new_cols.len() - 1)];
                                let is_even_mirrored = doc.settings.mirror_margins
                                    && bindings
                                        .last()
                                        .is_some_and(|b| b.logical_page_number.is_multiple_of(2));
                                let cur_page_num = pages.len();
                                place_paragraph_anchors(
                                    ir,
                                    AnchorFilter::ByBreak(true),
                                    sec,
                                    bind_ml,
                                    bind_mr,
                                    new_col_x,
                                    new_col_w,
                                    is_even_mirrored,
                                    body_top_y,
                                    body_bottom_y,
                                    cur_y,
                                    cur_y,
                                    cur_page_num,
                                    pages.last_mut().unwrap(),
                                    &mut page_exclusions,
                                    &mut page_anchor_boxes,
                                    &doc.settings,
                                    pool,
                                    math_measurer,
                                );
                            }
                            let has_new_float_hit = !page_exclusions.is_empty()
                                && page_exclusions.iter().any(|ex| {
                                    ex.wrap_mode != WrapMode::None && ex.y_bottom_pt > cur_y + 0.5
                                });
                            if l_idx + 1 < total_lines && (active_has_floats || has_new_float_hit) {
                                let bind_ml = bindings.last().unwrap().margin_left_pt;
                                let bind_mr = bindings.last().unwrap().margin_right_pt;
                                let new_cols = compute_section_columns(sec, bind_ml, bind_mr);
                                let (new_col_x, new_col_w) = new_cols[cur_col_idx.min(new_cols.len() - 1)];
                                let reflowed = if has_new_float_hit {
                                    let new_eff_bot = col_region.effective_col_bottom_y(
                                        cur_col_idx,
                                        cols.len(),
                                        body_bottom_y - fn_state.reserved_h,
                                    );
                                    layout_paragraph_lines_with_floats_from_token(
                                        ir,
                                        new_col_x,
                                        new_col_w,
                                        cur_y,
                                        new_eff_bot,
                                        line.token_end,
                                        &page_exclusions,
                                        &doc.settings,
                                        pool,
                                        math_measurer,
                                        None,
                                    )
                                } else {
                                    layout_paragraph_lines_from_token(
                                        ir,
                                        new_col_w,
                                        line.token_end,
                                        &doc.settings,
                                        pool,
                                        math_measurer,
                                        None,
                                    )
                                };
                                active_col_w = new_col_w;
                                active_has_floats = has_new_float_hit;
                                active_start_token = line.token_end;
                                wrapped_lines_storage = Some(reflowed);
                                l_idx = 0;
                                continue;
                            }
                        } else if line.ends_with_column_break {
                            if ir.borders != BoxBorders::default() {
                                emit_paragraph_box_decorations(
                                    &mut pages.last_mut().unwrap().ops,
                                    ir,
                                    col_x,
                                    col_w,
                                    seg_top_y,
                                    cur_y - seg_top_y,
                                    seg_top_y == para_start_y,
                                    l_idx + 1 == total_lines,
                                );
                            }
                            let resume_tok = line.token_end;
                            advance_column_or_page(
                                &mut pages,
                                &mut bindings,
                                &mut fn_state,
                                &mut col_region,
                                &mut cur_col_idx,
                                &mut cur_y,
                                &mut body_top_y,
                                &mut body_bottom_y,
                                &mut at_col_top,
                                &mut prev_meta,
                                &mut is_first_page_of_sec,
                                &mut logical_page_counter,
                            );
                            if pages.len() != exclusions_page_count {
                                page_exclusions.clear();
                                exclusions_page_count = pages.len();
                            }
                            lines_on_this_col = 0;
                            // When a paragraph opens with a bare `<w:br w:type="column"/>` followed
                            // by content in the same paragraph, MS Word applies the paragraph's
                            // `space_before` at the top of the newly opened column on the same page
                            // (while suppressing it when the break advances onto a fresh page).
                            if l_idx == 0
                                && line_is_visually_empty(&line)
                                && l_idx + 1 < total_lines
                                && cur_col_idx > 0
                                && ir.space_before_pt > 0.0
                                && !ir.before_auto
                            {
                                cur_y += ir.space_before_pt;
                            }
                            seg_top_y = cur_y;
                            if l_idx + 1 < total_lines {
                                let remaining_has_content = wrapped_lines_storage
                                    .as_deref()
                                    .unwrap_or(lines)
                                    .get(l_idx + 1..)
                                    .is_some_and(|tail| tail.iter().any(|l| !l.items.is_empty()));
                                let bind_ml = bindings.last().unwrap().margin_left_pt;
                                let bind_mr = bindings.last().unwrap().margin_right_pt;
                                let new_cols = compute_section_columns(sec, bind_ml, bind_mr);
                                let (new_col_x, new_col_w) = new_cols[cur_col_idx.min(new_cols.len() - 1)];
                                let new_has_float_hit = !page_exclusions.is_empty()
                                    && page_exclusions.iter().any(|ex| {
                                        ex.wrap_mode != WrapMode::None
                                            && ex.y_bottom_pt > cur_y + 0.5
                                            && ex.x_right_pt > new_col_x - 36.0
                                            && ex.x_left_pt < new_col_x + new_col_w + 36.0
                                    });
                                if remaining_has_content
                                    && ((new_col_w - active_col_w).abs() > 0.5
                                        || active_has_floats
                                        || new_has_float_hit)
                                {
                                    let new_eff_bot = col_region.effective_col_bottom_y(
                                        cur_col_idx,
                                        cols.len(),
                                        body_bottom_y - fn_state.reserved_h,
                                    );
                                    let reflowed = if new_has_float_hit {
                                        layout_paragraph_lines_with_floats_from_token(
                                            ir,
                                            new_col_x,
                                            new_col_w,
                                            cur_y,
                                            new_eff_bot,
                                            resume_tok,
                                            &page_exclusions,
                                            &doc.settings,
                                            pool,
                                            math_measurer,
                                            None,
                                        )
                                    } else {
                                        layout_paragraph_lines_from_token(
                                            ir,
                                            new_col_w,
                                            resume_tok,
                                            &doc.settings,
                                            pool,
                                            math_measurer,
                                            None,
                                        )
                                    };
                                    active_col_w = new_col_w;
                                    active_has_floats = new_has_float_hit;
                                    active_start_token = resume_tok;
                                    wrapped_lines_storage = Some(reflowed);
                                    l_idx = 0;
                                    continue;
                                }
                            }
                        }

                        l_idx += 1;
                    }

                    if !deferred_ovf_placed {
                        let bind_ml = bindings.last().unwrap().margin_left_pt;
                        let bind_mr = bindings.last().unwrap().margin_right_pt;
                        let cur_cols = compute_section_columns(sec, bind_ml, bind_mr);
                        let (col_x, col_w) = cur_cols[cur_col_idx.min(cur_cols.len() - 1)];
                        let is_even_mirrored = doc.settings.mirror_margins
                            && bindings
                                .last()
                                .is_some_and(|b| b.logical_page_number.is_multiple_of(2));
                        let cur_page_num = pages.len();
                        place_paragraph_anchors(
                            ir,
                            AnchorFilter::OnlyOverflow {
                                imgs: &deferred_ovf_imgs,
                                tbs: &deferred_ovf_tbs,
                            },
                            sec,
                            bind_ml,
                            bind_mr,
                            col_x,
                            col_w,
                            is_even_mirrored,
                            body_top_y,
                            body_bottom_y,
                            para_box_top_y,
                            para_start_y,
                            cur_page_num,
                            pages.last_mut().unwrap(),
                            &mut page_exclusions,
                            &mut page_anchor_boxes,
                            &doc.settings,
                            pool,
                            math_measurer,
                        );
                    }

                    if lines_on_this_col > 0 && ir.borders != BoxBorders::default() {
                        let cur_cols = compute_section_columns(
                            sec,
                            bindings.last().unwrap().margin_left_pt,
                            bindings.last().unwrap().margin_right_pt,
                        );
                        let (col_x, col_w) = cur_cols[cur_col_idx.min(cur_cols.len() - 1)];
                        emit_paragraph_box_decorations(
                            &mut pages.last_mut().unwrap().ops,
                            ir,
                            col_x,
                            col_w,
                            seg_top_y,
                            cur_y - seg_top_y,
                            seg_top_y == para_start_y && !joins_prev_bdr,
                            !joins_next_bdr,
                        );
                        if seg_top_y == para_start_y && joins_prev_bdr {
                            emit_paragraph_between_border(
                                &mut pages.last_mut().unwrap().ops,
                                ir,
                                col_x,
                                col_w,
                                seg_top_y,
                            );
                        }
                        if pbdr_bot_ext > 0.0 {
                            cur_y += pbdr_bot_ext;
                            col_region.record_y(cur_col_idx, cur_y);
                        }
                    }

                    if lines_on_this_col > 0 {
                        col_region.record_y_with_after(cur_col_idx, cur_y, para_eff_after);
                    }
                    prev_meta = Some(meta.clone());
                }

                PreparedBlock::Table { ir: tbl_ir, table, meta } => {
                    prev_body_frame = None;
                    if table.rows.is_empty() {
                        continue;
                    }
                    // Re-prepare the table when the active column width differs from `primary_col_w`
                    // (unequal columns or continuous section inheriting a prior page's margins).
                    let rebuilt_table_opt: Option<PreparedTable> = {
                        let bind_ml = bindings.last().unwrap().margin_left_pt;
                        let bind_mr = bindings.last().unwrap().margin_right_pt;
                        let cur_cols = compute_section_columns(sec, bind_ml, bind_mr);
                        let (_, col_w) = cur_cols[cur_col_idx.min(cur_cols.len() - 1)];
                        if (col_w - primary_col_w).abs() > 0.5 {
                            let next_body_para_style = if tbl_ir.floating.is_none() {
                                prepared.get(b_idx + 1).and_then(|nb| match nb {
                                    PreparedBlock::Paragraph { meta: nm, .. } => {
                                        Some(nm.style_id.as_deref())
                                    }
                                    _ => None,
                                })
                            } else {
                                None
                            };
                            Some(prepare_table(
                                tbl_ir,
                                col_w,
                                false,
                                next_body_para_style,
                                &doc.settings,
                                pool,
                                math_measurer,
                                None,
                            ))
                        } else {
                            None
                        }
                    };
                    let active_table: &PreparedTable = rebuilt_table_opt.as_ref().unwrap_or(table);

                    if let Some(fp) = active_table.floating {
                        let full_col_h = (body_bottom_y - body_top_y).max(48.0);
                        let bind_ml = bindings.last().unwrap().margin_left_pt;
                        let bind_mr = bindings.last().unwrap().margin_right_pt;
                        let cur_cols = compute_section_columns(sec, bind_ml, bind_mr);
                        let (col_x, col_w) = cur_cols[cur_col_idx.min(cur_cols.len() - 1)];
                        let fp_offset_x = fp.tblp_x_pt.unwrap_or(if fp.x_spec.is_some() {
                            0.0
                        } else {
                            active_table.table_x_offset
                        });
                        let is_even_mirrored = doc.settings.mirror_margins
                            && bindings
                                .last()
                                .is_some_and(|b| b.logical_page_number.is_multiple_of(2));
                        let tx_pre = resolve_anchor_x(
                            fp.horz_anchor,
                            fp_offset_x,
                            fp.x_spec,
                            active_table.total_width_pt,
                            sec.page_width_pt,
                            bind_ml,
                            bind_mr,
                            col_x,
                            col_w,
                            is_even_mirrored,
                        );
                        let left_space_pre = (tx_pre - fp.left_from_text_pt) - col_x;
                        let right_space_pre =
                            (col_x + col_w) - (tx_pre + active_table.total_width_pt + fp.right_from_text_pt);
                        let is_full_width_flow_tbl = left_space_pre < 18.0 && right_space_pre < 18.0;
                        let eff_bottom_pre = col_region.effective_col_bottom_y(
                            cur_col_idx,
                            cols.len(),
                            body_bottom_y - fn_state.reserved_h,
                        );
                        let prev_gap = if matches!(
                            fp.vert_anchor,
                            AnchorRelV::Paragraph | AnchorRelV::Line
                        ) {
                            compute_inter_block_gap(
                                prev_meta.as_ref(),
                                meta,
                                &doc.settings,
                                at_col_top,
                                false,
                            )
                        } else {
                            0.0
                        };
                        let mut tbl_anchor_y = cur_y + prev_gap;
                        let ty_pre = resolve_anchor_y(
                            fp.vert_anchor,
                            fp.tblp_y_pt.unwrap_or(0.0),
                            fp.y_spec,
                            active_table.total_height_pt,
                            sec.page_height_pt,
                            sec.margins.top_pt,
                            sec.margins.bottom_pt,
                            body_top_y,
                            body_bottom_y,
                            tbl_anchor_y,
                        );
                        // With no side slot, an explicitly positioned page table followed
                        // by a list occupies the full band between caption and marker. Its
                        // first row must clear both the page offset and preceding text.
                        let page_table_before_list = is_full_width_flow_tbl
                            && fp.vert_anchor == AnchorRelV::Page
                            && fp.y_spec.is_none()
                            && fp.tblp_y_pt.is_some()
                            && matches!(
                                prepared.get(b_idx + 1),
                                Some(PreparedBlock::Paragraph { ir, .. }) if ir.list_marker.is_some()
                            );
                        let ty_pre = if page_table_before_list {
                            ty_pre.max(cur_y + fp.top_from_text_pt)
                        } else {
                            ty_pre
                        };
                        // A page anchor can leave less than a column even on a fresh page.
                        // Use the row paginator for overflow, including a single deferred row.
                        // Text anchors retain the existing opening-row constraint.
                        let min_tbl_opening_h: f64 = active_table
                            .rows
                            .iter()
                            .take(2)
                            .map(|r| r.height_pt)
                            .sum();
                        let should_split_in_flow = ty_pre + active_table.total_height_pt > eff_bottom_pre + 1.0
                            && (page_table_before_list
                                || (active_table.rows.len() >= 2
                                    && matches!(fp.vert_anchor, AnchorRelV::Paragraph | AnchorRelV::Line)
                                    && fp.y_spec.is_none()
                                    && (ty_pre + min_tbl_opening_h <= eff_bottom_pre + 1.0
                                        || is_full_width_flow_tbl)));

                        if !should_split_in_flow && active_table.total_height_pt <= full_col_h * 1.06 {
                            let mut ty = ty_pre;
                            let eff_bottom_y = eff_bottom_pre;
                            let defer_page_float_past_text = fp.vert_anchor == AnchorRelV::Page
                                && fp.y_spec.is_none()
                                && is_full_width_flow_tbl
                                && !at_col_top
                                && ty > 140.0
                                && cur_y > ty + 12.0
                                && cur_y > eff_bottom_y - 28.0;
                            if (matches!(fp.vert_anchor, AnchorRelV::Paragraph | AnchorRelV::Line)
                                && !at_col_top
                                && ty + active_table.total_height_pt > eff_bottom_y + 1.0)
                                || defer_page_float_past_text
                            {
                                advance_column_or_page(
                                    &mut pages,
                                    &mut bindings,
                                    &mut fn_state,
                                    &mut col_region,
                                    &mut cur_col_idx,
                                    &mut cur_y,
                                    &mut body_top_y,
                                    &mut body_bottom_y,
                                    &mut at_col_top,
                                    &mut prev_meta,
                                    &mut is_first_page_of_sec,
                                    &mut logical_page_counter,
                                );
                                if pages.len() != exclusions_page_count {
                                    page_exclusions.clear();
                                    exclusions_page_count = pages.len();
                                }
                                if !defer_page_float_past_text {
                                    tbl_anchor_y = cur_y;
                                    ty = cur_y + fp.tblp_y_pt.unwrap_or(0.0);
                                }
                            }

                            let bind_ml = bindings.last().unwrap().margin_left_pt;
                            let bind_mr = bindings.last().unwrap().margin_right_pt;
                            let cur_cols = compute_section_columns(sec, bind_ml, bind_mr);
                            let (col_x, col_w) = cur_cols[cur_col_idx.min(cur_cols.len() - 1)];
                            let is_even_mirrored = doc.settings.mirror_margins
                                && bindings
                                    .last()
                                    .is_some_and(|b| b.logical_page_number.is_multiple_of(2));
                            let tx = resolve_anchor_x(
                                fp.horz_anchor,
                                fp_offset_x,
                                fp.x_spec,
                                active_table.total_width_pt,
                                sec.page_width_pt,
                                bind_ml,
                                bind_mr,
                                col_x,
                                col_w,
                                is_even_mirrored,
                            );
                            // ECMA-376 §17.4.55: `<w:tblOverlap w:val="never"/>` pushes an
                            // overlapping floating table downward below any colliding floating
                            // table already placed on the same page.
                            let cur_pg_for_tbl = pages.len();
                            for _ in 0..8 {
                                let mut pushed = false;
                                let tbl_x1 = tx + active_table.total_width_pt;
                                let tbl_y1 = ty + active_table.total_height_pt;
                                for &(bp, bx0, by0, bx1, by1, b_ov) in &page_float_table_boxes {
                                    if bp != cur_pg_for_tbl {
                                        continue;
                                    }
                                    if fp.allow_overlap && b_ov {
                                        continue;
                                    }
                                    if tx < bx1 - 0.5
                                        && tbl_x1 > bx0 + 0.5
                                        && ty < by1 - 0.5
                                        && tbl_y1 > by0 + 0.5
                                    {
                                        ty = by1 + fp.top_from_text_pt;
                                        pushed = true;
                                        break;
                                    }
                                }
                                if !pushed {
                                    break;
                                }
                            }

                            let (top_ext, bot_ext) = if active_table.cell_spacing_pt == 0.0 {
                                let te = active_table
                                    .rows
                                    .first()
                                    .map_or(0.0, |r| {
                                        r.cells
                                            .iter()
                                            .filter_map(|c| c.borders.top.map(|b| b.width_pt))
                                            .fold(0.0f64, f64::max)
                                            * 0.5
                                    });
                                let be = active_table
                                    .rows
                                    .last()
                                    .map_or(0.0, |r| {
                                        r.cells
                                            .iter()
                                            .filter_map(|c| c.borders.bottom.map(|b| b.width_pt))
                                            .fold(0.0f64, f64::max)
                                            * 0.5
                                    });
                                (te, be)
                            } else {
                                (0.0, 0.0)
                            };
                            let draw_ty = ty + top_ext;
                            let float_row_bar_x = Some(change_bar_x_for_binding(
                                sec,
                                bindings.last(),
                                doc.settings.mirror_margins,
                            ));
                            let _ = emit_static_rows_slice(
                                &mut pages.last_mut().unwrap().ops,
                                &active_table.rows,
                                tx,
                                draw_ty,
                                float_row_bar_x,
                            );
                            for r in &active_table.rows {
                                fn_state.commit_new(
                                    &r.referenced_footnotes,
                                    fn_w_key,
                                    &footnote_render_cache,
                                );
                            }

                            let ex_l = tx - fp.left_from_text_pt;
                            let ex_r = tx + active_table.total_width_pt + fp.right_from_text_pt;
                            let ex_t = ty - fp.top_from_text_pt;
                            let ex_b = draw_ty + active_table.total_height_pt + bot_ext + fp.bottom_from_text_pt;
                            let left_space = ex_l - col_x;
                            let right_space = (col_x + col_w) - ex_r;
                            // Match Word's 0.25in (18pt) side-wrap threshold (`MIN_SLOT_W_PT`).
                            let wrap_mode = if left_space < 18.0 && right_space < 18.0 {
                                WrapMode::TopAndBottom
                            } else {
                                WrapMode::Square(WrapSide::BothSides)
                            };
                            page_exclusions.push(FloatExclusion {
                                x_left_pt: ex_l,
                                x_right_pt: ex_r,
                                y_top_pt: ex_t,
                                y_bottom_pt: ex_b,
                                wrap_mode,
                            });
                            page_float_table_boxes.push((
                                pages.len(),
                                tx,
                                draw_ty,
                                tx + active_table.total_width_pt,
                                draw_ty + active_table.total_height_pt + bot_ext + fp.bottom_from_text_pt,
                                fp.allow_overlap,
                            ));
                            let keep_prev_para_gap = wrap_mode != WrapMode::TopAndBottom
                                && fp.y_spec.is_none()
                                && matches!(fp.vert_anchor, AnchorRelV::Paragraph | AnchorRelV::Line)
                                && ty <= tbl_anchor_y + 1.0;
                            let page_float_pushes_flow = fp.vert_anchor == AnchorRelV::Page
                                && fp.y_spec.is_none()
                                && (page_table_before_list
                                    || ty <= tbl_anchor_y + 12.0
                                    || (fp.x_spec.is_some()
                                        && fp.horz_anchor == AnchorRelH::Margin
                                        && cur_y <= ex_t + 12.0));
                            if wrap_mode == WrapMode::TopAndBottom
                                && ((matches!(
                                    fp.vert_anchor,
                                    AnchorRelV::Paragraph | AnchorRelV::Line
                                ) && ty <= tbl_anchor_y + 12.0)
                                    || page_float_pushes_flow)
                            {
                                cur_y = cur_y.max(ex_b);
                                at_col_top = false;
                                col_region.record_y(cur_col_idx, cur_y);
                                prev_meta = Some(meta.clone());
                            } else if fp.y_spec == Some(CellVAlign::Bottom) {
                                col_region.record_y(cur_col_idx, ex_b.min(body_bottom_y));
                                prev_meta = Some(meta.clone());
                            } else if !keep_prev_para_gap {
                                prev_meta = Some(meta.clone());
                            }
                            continue;
                        } else {
                            // MS Word page-anchored overheight floating table rule: when a
                            // `vertAnchor="page"` table has `tblpY` above the current anchor flow
                            // position (`cur_y > ty_pre`) and exceeds the remaining page height
                            // below `ty_pre`, place its independent opening row at `ty_pre` and
                            // flow the remaining rows starting at the top of the next page.
                            let avail_from_ty = (eff_bottom_pre - ty_pre).max(0.0);
                            let can_fragment_page_float = cols.len() == 1
                                && fp.vert_anchor == AnchorRelV::Page
                                && fp.y_spec.is_none()
                                && ty_pre > body_top_y + 1.0
                                && cur_y > ty_pre + 0.5
                                && active_table.total_height_pt > avail_from_ty + 1.0
                                && active_table.rows.len() > 1
                                && active_table.rows[0]
                                    .cells
                                    .iter()
                                    .all(|c| c.v_merge == VMergeKind::None)
                                && active_table.rows[0].height_pt + fp.bottom_from_text_pt
                                    < avail_from_ty;
                            if can_fragment_page_float {
                                let bind_ml = bindings.last().unwrap().margin_left_pt;
                                let bind_mr = bindings.last().unwrap().margin_right_pt;
                                let cur_cols = compute_section_columns(sec, bind_ml, bind_mr);
                                let (col_x, col_w) = cur_cols[cur_col_idx.min(cur_cols.len() - 1)];
                                let is_even_mirrored = doc.settings.mirror_margins
                                    && bindings
                                        .last()
                                        .is_some_and(|b| b.logical_page_number.is_multiple_of(2));
                                let tx = resolve_anchor_x(
                                    fp.horz_anchor,
                                    fp_offset_x,
                                    fp.x_spec,
                                    active_table.total_width_pt,
                                    sec.page_width_pt,
                                    bind_ml,
                                    bind_mr,
                                    col_x,
                                    col_w,
                                    is_even_mirrored,
                                );
                                let frag_row_bar_x = Some(change_bar_x_for_binding(
                                    sec,
                                    bindings.last(),
                                    doc.settings.mirror_margins,
                                ));
                                let _ = emit_static_rows_slice(
                                    &mut pages.last_mut().unwrap().ops,
                                    &active_table.rows[..1],
                                    tx,
                                    ty_pre,
                                    frag_row_bar_x,
                                );
                                fn_state.commit_new(
                                    &active_table.rows[0].referenced_footnotes,
                                    fn_w_key,
                                    &footnote_render_cache,
                                );
                                advance_column_or_page(
                                    &mut pages,
                                    &mut bindings,
                                    &mut fn_state,
                                    &mut col_region,
                                    &mut cur_col_idx,
                                    &mut cur_y,
                                    &mut body_top_y,
                                    &mut body_bottom_y,
                                    &mut at_col_top,
                                    &mut prev_meta,
                                    &mut is_first_page_of_sec,
                                    &mut logical_page_counter,
                                );
                                if pages.len() != exclusions_page_count {
                                    page_exclusions.clear();
                                    exclusions_page_count = pages.len();
                                }
                                let mut rest = active_table.clone();
                                rest.table_x_offset = tx - col_x;
                                rest.rows = active_table.rows[1..].to_vec();
                                for r in &mut rest.rows {
                                    for c in &mut r.cells {
                                        if c.v_merge_end_row > 0 {
                                            c.v_merge_end_row = c.v_merge_end_row.saturating_sub(1);
                                        }
                                    }
                                }
                                rest.total_height_pt = rest.rows.iter().map(|r| r.height_pt).sum();
                                paginate_table_block(
                                    &rest,
                                    0.0,
                                    false,
                                    doc.settings.mirror_margins,
                                    sec,
                                    sec_idx,
                                    &cols,
                                    &mut col_region,
                                    &mut pages,
                                    &mut bindings,
                                    &mut fn_state,
                                    fn_w_key,
                                    &footnote_render_cache,
                                    &mut cur_col_idx,
                                    &mut cur_y,
                                    &mut body_top_y,
                                    &mut body_bottom_y,
                                    &mut at_col_top,
                                    &mut prev_meta,
                                    &mut is_first_page_of_sec,
                                    &mut logical_page_counter,
                                    &start_new_page,
                                );
                                col_region.record_y(cur_col_idx, cur_y);
                                prev_meta = Some(meta.clone());
                                continue;
                            }

                            // MS Word floating table pagination: a text-anchored floating table
                            // (`vertAnchor="text"`, `tblpY ≈ 0`) that does not fit in the remaining
                            // space of its anchor page defers its start to the top of the next
                            // page even when it will subsequently split across later pages.
                            let defer_float_table_start = cols.len() == 1
                                && !can_continue_on_same_page
                                && !at_col_top
                                && cur_y > body_top_y + 10.0
                                && matches!(fp.vert_anchor, AnchorRelV::Paragraph)
                                && fp.y_spec.is_none()
                                && fp.tblp_y_pt.unwrap_or(0.0) <= 0.01
                                && ty_pre + active_table.total_height_pt > eff_bottom_pre + 1.0;
                            if defer_float_table_start {
                                advance_column_or_page(
                                    &mut pages,
                                    &mut bindings,
                                    &mut fn_state,
                                    &mut col_region,
                                    &mut cur_col_idx,
                                    &mut cur_y,
                                    &mut body_top_y,
                                    &mut body_bottom_y,
                                    &mut at_col_top,
                                    &mut prev_meta,
                                    &mut is_first_page_of_sec,
                                    &mut logical_page_counter,
                                );
                                if pages.len() != exclusions_page_count {
                                    page_exclusions.clear();
                                    exclusions_page_count = pages.len();
                                }
                            }
                            let bind_ml = bindings.last().unwrap().margin_left_pt;
                            let bind_mr = bindings.last().unwrap().margin_right_pt;
                            let cur_cols = compute_section_columns(sec, bind_ml, bind_mr);
                            let (col_x, col_w) = cur_cols[cur_col_idx.min(cur_cols.len() - 1)];
                            let is_even_mirrored = doc.settings.mirror_margins
                                && bindings
                                    .last()
                                    .is_some_and(|b| b.logical_page_number.is_multiple_of(2));
                            let tx = resolve_anchor_x(
                                fp.horz_anchor,
                                fp_offset_x,
                                fp.x_spec,
                                active_table.total_width_pt,
                                sec.page_width_pt,
                                bind_ml,
                                bind_mr,
                                col_x,
                                col_w,
                                is_even_mirrored,
                            );
                            let mut shifted = active_table.clone();
                            shifted.table_x_offset = tx - col_x;
                            let gap = compute_inter_block_gap(
                                prev_meta.as_ref(),
                                meta,
                                &doc.settings,
                                at_col_top,
                                false,
                            );
                            if page_table_before_list {
                                cur_y = ty_pre;
                                at_col_top = cur_y <= body_top_y;
                            } else if fp.vert_anchor == AnchorRelV::Page
                                && at_col_top
                                && (ty_pre < cur_y - 1.0
                                    || (fp.y_spec.is_none()
                                        && fp.tblp_y_pt.is_some()
                                        && ty_pre > cur_y + 1.0
                                        && ty_pre < eff_bottom_pre - 36.0))
                            {
                                cur_y = ty_pre.max(0.0);
                            } else {
                                let py = fp.tblp_y_pt.unwrap_or(0.0);
                                let extra_y = if matches!(
                                    fp.vert_anchor,
                                    AnchorRelV::Paragraph | AnchorRelV::Line
                                ) && ((!defer_float_table_start && py >= 10.0)
                                    || (fp.x_spec.is_none() && (-60.0..=-4.0).contains(&py)))
                                {
                                    py
                                } else {
                                    0.0
                                };
                                cur_y = (cur_y + gap + extra_y).max(0.0);
                            }
                            let start_pages_len = pages.len();
                            let start_y_for_float = cur_y;
                            paginate_table_block(
                                &shifted,
                                0.0,
                                false,
                                doc.settings.mirror_margins,
                                sec,
                                sec_idx,
                                &cols,
                                &mut col_region,
                                &mut pages,
                                &mut bindings,
                                &mut fn_state,
                                fn_w_key,
                                &footnote_render_cache,
                                &mut cur_col_idx,
                                &mut cur_y,
                                &mut body_top_y,
                                &mut body_bottom_y,
                                &mut at_col_top,
                                &mut prev_meta,
                                &mut is_first_page_of_sec,
                                &mut logical_page_counter,
                                &start_new_page,
                            );
                            if page_table_before_list {
                                cur_y += fp.bottom_from_text_pt;
                            }
                            // ECMA-376 §17.4.57: when a text-wrapped floating table with open side
                            // margin (`left_space >= 24pt || right_space >= 24pt`) splits or flows
                            // onto its ending page and is followed by blank spacer paragraphs, those
                            // blank paragraphs wrap beside the ending page's table band rather than
                            // stacking below it.
                            let next_is_wrappable_blank = matches!(
                                prepared.get(b_idx + 1),
                                Some(PreparedBlock::Paragraph { ir: next_ir, .. })
                                    if next_ir.anchored_images.is_empty()
                                        && next_ir.anchored_textboxes.is_empty()
                                        && !next_ir.page_break_before
                                        && next_ir.frame_pr.is_none()
                                        && next_ir.list_marker.is_none()
                                        && next_ir.inlines.iter().all(|inl| matches!(
                                            inl,
                                            InlineIR::Text(tr) | InlineIR::BorderedText { run: tr, .. }
                                                if tr.text.trim().is_empty()
                                        ))
                            );
                            if !is_full_width_flow_tbl
                                && cols.len() == 1
                                && next_is_wrappable_blank
                            {
                                let split_across_pages = pages.len() > start_pages_len;
                                let band_top = if split_across_pages {
                                    body_top_y
                                } else {
                                    start_y_for_float
                                };
                                let tbl_end_y = cur_y;
                                if tbl_end_y > band_top + 1.0 {
                                    if pages.len() != exclusions_page_count {
                                        page_exclusions.clear();
                                        exclusions_page_count = pages.len();
                                    }
                                    page_exclusions.push(FloatExclusion {
                                        x_left_pt: (tx - fp.left_from_text_pt).max(0.0),
                                        x_right_pt: tx
                                            + active_table.total_width_pt
                                            + fp.right_from_text_pt,
                                        y_top_pt: (band_top - fp.top_from_text_pt).max(0.0),
                                        y_bottom_pt: tbl_end_y + fp.bottom_from_text_pt,
                                        wrap_mode: WrapMode::Square(WrapSide::BothSides),
                                    });
                                    col_region.record_y(cur_col_idx, tbl_end_y);
                                    cur_y = band_top;
                                    at_col_top = split_across_pages;
                                    prev_meta = None;
                                    continue;
                                }
                            }
                            col_region.record_y(cur_col_idx, cur_y);
                            prev_meta = Some(meta.clone());
                            continue;
                        }
                    }

                    // Normal flow table: clear any active `TopAndBottom` or full-width exclusion at `cur_y`.
                    if !page_exclusions.is_empty() {
                        let bind_ml = bindings.last().unwrap().margin_left_pt;
                        let bind_mr = bindings.last().unwrap().margin_right_pt;
                        let cur_cols = compute_section_columns(sec, bind_ml, bind_mr);
                        let (col_x, col_w) = cur_cols[cur_col_idx.min(cur_cols.len() - 1)];
                        for ex in &page_exclusions {
                            if ex.wrap_mode != WrapMode::None
                                && ex.y_top_pt <= cur_y + 12.0
                                && ex.y_bottom_pt > cur_y
                                && ex.x_right_pt > col_x + 1.0
                                && ex.x_left_pt < col_x + col_w - 1.0
                            {
                                let left_space = ex.x_left_pt - col_x;
                                let right_space = (col_x + col_w) - ex.x_right_pt;
                                if ex.wrap_mode == WrapMode::TopAndBottom
                                    || (left_space < active_table.total_width_pt
                                        && right_space < active_table.total_width_pt)
                                {
                                    cur_y = cur_y.max(ex.y_bottom_pt);
                                }
                            }
                        }
                    }

                    let gap = compute_inter_block_gap(
                        prev_meta.as_ref(),
                        meta,
                        &doc.settings,
                        at_col_top,
                        false,
                    );
                    cur_y += gap;

                    let next_block_min_h = if active_table
                        .rows
                        .last()
                        .is_some_and(|r| r.keep_with_next)
                    {
                        match prepared.get(b_idx + 1) {
                            Some(PreparedBlock::Paragraph {
                                ir: next_ir,
                                lines: next_lines,
                                meta: next_meta,
                                ..
                            }) if !next_ir.page_break_before
                                && next_ir.frame_pr.is_none()
                                && !next_lines.is_empty() =>
                            {
                                let gap_after = compute_inter_block_gap(
                                    Some(meta),
                                    next_meta,
                                    &doc.settings,
                                    false,
                                    false,
                                );
                                let body_h = if next_ir.keep_lines {
                                    lines_visual_span(next_lines)
                                } else if next_ir.widow_control && next_lines.len() >= 2 {
                                    lines_visual_span(&next_lines[..2])
                                } else {
                                    next_lines[0].visual_height_pt
                                };
                                gap_after + body_h
                            }
                            Some(PreparedBlock::Table {
                                table: next_tbl,
                                meta: next_meta,
                                ..
                            }) if next_tbl.floating.is_none() && !next_tbl.rows.is_empty() => {
                                let gap_after = compute_inter_block_gap(
                                    Some(meta),
                                    next_meta,
                                    &doc.settings,
                                    false,
                                    false,
                                );
                                let r0 = &next_tbl.rows[0];
                                gap_after
                                    + if r0.cant_split {
                                        r0.height_pt
                                    } else {
                                        min_row_opening_height(r0)
                                    }
                            }
                            _ => 0.0,
                        }
                    } else {
                        0.0
                    };

                    let allow_opening_header_only = doc.settings.compatibility_mode <= 14
                        && b_idx > 0
                        && matches!(
                            prepared.get(b_idx - 1),
                            Some(PreparedBlock::Paragraph { ir: prev_ir, .. })
                                if prev_ir.keep_next && !prev_ir.page_break_before
                        )
                        && {
                            let hcnt = active_table.rows.iter().take_while(|r| r.is_header).count();
                            hcnt > 0
                                && active_table.rows.len() > hcnt
                                && active_table.rows[..hcnt]
                                    .iter()
                                    .all(|r| r.height_rule == RowHeightRule::Auto)
                                && !active_table.rows[hcnt - 1].keep_with_next
                        };

                    paginate_table_block(
                        active_table,
                        next_block_min_h,
                        allow_opening_header_only,
                        doc.settings.mirror_margins,
                        sec,
                        sec_idx,
                        &cols,
                        &mut col_region,
                        &mut pages,
                        &mut bindings,
                        &mut fn_state,
                        fn_w_key,
                        &footnote_render_cache,
                        &mut cur_col_idx,
                        &mut cur_y,
                        &mut body_top_y,
                        &mut body_bottom_y,
                        &mut at_col_top,
                        &mut prev_meta,
                        &mut is_first_page_of_sec,
                        &mut logical_page_counter,
                        &start_new_page,
                    );
                    col_region.record_y(cur_col_idx, cur_y);
                    is_first_page_of_sec = false;
                    if let Some(bind) = bindings.last_mut() {
                        bind.content_bottom_y = bind.content_bottom_y.max(cur_y);
                    }

                    prev_meta = Some(meta.clone());
                }
            }
        }

        // Finalize active multi-column region on the section's final page:
        // draw vertical column separators (`sep="1"`) and set `cur_y` below the tallest column.
        if !at_col_top {
            let after_pt = prev_meta.as_ref().map_or(0.0, |pm| pm.space_after_pt);
            col_region.record_y_with_after(cur_col_idx, cur_y, after_pt);
        }
        if let (Some(pg), Some(bind)) = (pages.last_mut(), bindings.last_mut()) {
            bind.content_bottom_y = bind.content_bottom_y.max(col_region.max_y);
            col_region.emit_separators_if_needed(pg, sec, bind);
        }
        cur_y = col_region.max_y.max(cur_y);
        // ECMA-376 §17.4.38: MS Word always terminates `w:body` with a mandatory trailing
        // paragraph after a body-final `<w:tbl>`. When the table fills the final page down to
        // within one default line slot of the bottom margin, that trailing paragraph wraps onto
        // an additional empty final page.
        if sec_idx + 1 == doc.sections.len()
            && !at_col_top
            && cur_col_idx + 1 >= cols.len()
            && matches!(
                prepared.last(),
                Some(PreparedBlock::Table { table, .. }) if table.floating.is_none()
            )
        {
            let fm = crate::metrics::get_font_metrics(
                Some(doc.default_body_font.as_str()),
                false,
                false,
            );
            let tail_para_h = (fm.word_single_ratio * 11.0).max(11.0);
            let page_limit_y = body_bottom_y - fn_state.reserved_h;
            if cur_y + tail_para_h > page_limit_y + 0.05 {
                fn_state.flush(&mut pages, &mut bindings, body_bottom_y);
                let (nt, nb) = start_new_page(
                    &mut pages,
                    &mut bindings,
                    sec,
                    sec_idx,
                    false,
                    &mut logical_page_counter,
                );
                fn_state.sync_page_layout(bindings.last());
                body_top_y = nt;
                body_bottom_y = nb;
                cur_y = nt;
                at_col_top = true;
            }
        }
        prev_sec_cols_len = cols.len();
        prev_col_region_top_y = col_region.top_y;
        carried_sec_after_pt = if next_is_continuous {
            (col_region.max_y_with_after - cur_y).max(0.0)
        } else if sec.ended_with_empty_sect_carrier {
            sec.trailing_carrier_after_pt
        } else {
            prev_meta
                .as_ref()
                .filter(|pm| !pm.is_table)
                .map_or(0.0, |pm| pm.space_after_pt.max(0.0))
        };
    }
    fn_state.flush(&mut pages, &mut bindings, body_bottom_y);
    while !fn_state.entries.is_empty() {
        if let Some(last_sec) = doc.sections.last() {
            let last_sec_idx = doc.sections.len() - 1;
            let (_, bb) = start_new_page(
                &mut pages,
                &mut bindings,
                last_sec,
                last_sec_idx,
                false,
                &mut logical_page_counter,
            );
            fn_state.sync_page_layout(bindings.last());
            fn_state.flush(&mut pages, &mut bindings, bb);
        } else {
            break;
        }
    }

    // Apply per-page footnote mark restarting (`<w:footnotePr><w:numRestart w:val="eachPage"/>`).
    for (p_idx, fids, sep_top_y) in &fn_state.flushed_pages {
        let Some(bind) = bindings.get(*p_idx) else {
            continue;
        };
        let sec = &doc.sections[bind.sec_idx];
        if !sec.footnote_restart_each_page || fids.is_empty() {
            continue;
        }
        let mut remaps: Vec<(&str, String)> = Vec::new();
        for (local_i, fid) in fids.iter().enumerate() {
            if let Some(old_mark) = doc.footnote_marks.get(fid) {
                let new_mark = crate::numbering::format_counter(
                    (sec.footnote_num_start + local_i) as i64,
                    &sec.footnote_num_fmt,
                );
                if old_mark != &new_mark {
                    remaps.push((old_mark.as_str(), new_mark));
                }
            }
        }
        if !remaps.is_empty() {
            if let Some(page) = pages.get_mut(*p_idx) {
                for cmd in &mut page.ops {
                    if let DrawCmd::TextSegment { baseline_y, seg, .. } = cmd {
                        let is_fn_mark_candidate = seg.style.vert_align == VertAlignKind::Superscript
                            || *baseline_y >= *sep_top_y;
                        if is_fn_mark_candidate {
                            if let Some((_, new_mark)) =
                                remaps.iter().find(|(old, _)| *old == seg.text.as_str())
                            {
                                let shaped = super::shaper::shape_text_run(
                                    pool,
                                    new_mark,
                                    &seg.style,
                                    seg.rtl,
                                );
                                if let Some(first_seg) = shaped.into_iter().next() {
                                    *seg = first_seg;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Apply section vertical alignment (`<w:vAlign w:val="center|bottom|both"/>`) to body flow
    // operations BEFORE running headers and footers are prepended onto each physical page.
    for (page_idx, page) in pages.iter_mut().enumerate() {
        let bind = &bindings[page_idx];
        if bind.v_align == SectionVAlign::Top
            || bind.suppress_hf
            || bind.has_continuous_continuation
            || page.ops.is_empty()
        {
            continue;
        }
        let body_ops_end = bind.ops_before_fn_len.unwrap_or(page.ops.len()).min(page.ops.len());
        if body_ops_end == 0 {
            continue;
        }
        let avail_bottom = (bind.body_bottom_y - bind.fn_reserved_on_page).max(bind.body_top_y);
        let content_end = bind.content_bottom_y;
        let slack = (avail_bottom - content_end).max(0.0);
        if slack <= 0.5 || content_end <= bind.body_top_y + 0.5 {
            continue;
        }
        match bind.v_align {
            SectionVAlign::Top => {}
            SectionVAlign::Bottom => {
                let shifted = translate_cmds(&page.ops[..body_ops_end], 0.0, slack);
                page.ops[..body_ops_end].clone_from_slice(&shifted);
            }
            SectionVAlign::Center => {
                let shifted = translate_cmds(&page.ops[..body_ops_end], 0.0, slack * 0.5);
                page.ops[..body_ops_end].clone_from_slice(&shifted);
            }
            SectionVAlign::Both => {
                // Distribute vertical slack smoothly across distinct Y bands of body commands.
                let mut band_ys: Vec<f64> = Vec::new();
                for cmd in &page.ops[..body_ops_end] {
                    let cy = draw_cmd_anchor_y(cmd);
                    if band_ys.last().is_none_or(|&prev| (cy - prev).abs() > 4.0) {
                        band_ys.push(cy);
                    }
                }
                if band_ys.len() >= 2 {
                    let denom = (band_ys.len() - 1) as f64;
                    let mut band_idx = 0usize;
                    let mut shifted = Vec::with_capacity(body_ops_end);
                    for cmd in &page.ops[..body_ops_end] {
                        let cy = draw_cmd_anchor_y(cmd);
                        while band_idx + 1 < band_ys.len() && cy >= band_ys[band_idx + 1] - 2.0 {
                            band_idx += 1;
                        }
                        let dy = slack * (band_idx as f64 / denom);
                        shifted.extend(translate_cmds(std::slice::from_ref(cmd), 0.0, dy));
                    }
                    page.ops[..body_ops_end].clone_from_slice(&shifted);
                }
            }
        }
    }

    // Count physical pages per section (excluding automatically inserted blank parity pages)
    // for live `SECTIONPAGES` evaluation.
    let mut section_page_counts = vec![0usize; doc.sections.len()];
    for bind in &bindings {
        if !bind.suppress_hf {
            if let Some(cnt) = section_page_counts.get_mut(bind.sec_idx) {
                *cnt += 1;
            }
        }
    }

    // Finalize headers and footers on every physical page with exact `(page_number, total_pages, section_pages)`.
    let total_pages = pages.len();
    for (page_idx, page) in pages.iter_mut().enumerate() {
        let bind = &bindings[page_idx];
        let sec = &doc.sections[bind.sec_idx];
        if !bind.suppress_hf {
            let slot = select_hf_slot(
                sec.title_pg,
                bind.is_first_in_sec,
                doc.settings.even_and_odd_headers,
                bind.logical_page_number,
            );
            let field_ctx = FieldEvalContext {
                page_number: bind.logical_page_number,
                total_pages,
                section_pages: section_page_counts
                    .get(bind.sec_idx)
                    .copied()
                    .unwrap_or(1)
                    .max(1),
                page_num_format: PageNumFormat::from_ooxml(&sec.page_num_format),
            };
            let hf_w = (sec.page_width_pt - bind.hf_margin_left_pt - bind.hf_margin_right_pt).max(72.0);
            let (page_bt, _) = compute_page_bounds(
                sec,
                bind.sec_idx,
                bind.is_first_in_sec,
                bind.logical_page_number,
            );

            let hdr_story = match slot {
                1 => sec.headers_footers.first_header.as_ref(),
                2 => sec.headers_footers.even_header.as_ref(),
                _ => sec.headers_footers.default_header.as_ref(),
            };
            let mut hdr_ops = Vec::new();
            let mut actual_hdr_h = 0.0f64;
            if let Some(story) = hdr_story {
                let hdr_origin = AnchorPageOrigin {
                    origin_x_pt: bind.hf_margin_left_pt,
                    even_mirrored: doc.settings.mirror_margins && bind.logical_page_number.is_multiple_of(2),
                    origin_y_pt: bind.header_dist_pt,
                    body_top_y_pt: page_bt,
                    page_width_pt: sec.page_width_pt,
                    page_height_pt: sec.page_height_pt,
                    margin_top_pt: sec.margins.top_pt,
                    margin_bottom_pt: sec.margins.bottom_pt,
                };
                let hf_bar_x_rel = change_bar_x_for_binding(
                    sec,
                    Some(bind),
                    doc.settings.mirror_margins,
                ) - bind.hf_margin_left_pt;
                let (ops, hdr_h, bg_ops, _) = render_static_flow_blocks_with_bar(
                    &story.blocks,
                    hf_w,
                    &doc.settings,
                    pool,
                    math_measurer,
                    Some(field_ctx),
                    Some(hdr_origin),
                    Some(hf_bar_x_rel),
                );
                actual_hdr_h = hdr_h;
                if !bg_ops.is_empty() {
                    let mut tr_bg = translate_cmds(&bg_ops, bind.hf_margin_left_pt, bind.header_dist_pt);
                    tr_bg.append(&mut page.bg_ops);
                    page.bg_ops = tr_bg;
                }
                hdr_ops = translate_cmds(&ops, bind.hf_margin_left_pt, bind.header_dist_pt);
            }

            let ftr_story = match slot {
                1 => sec.headers_footers.first_footer.as_ref(),
                2 => sec.headers_footers.even_footer.as_ref(),
                _ => sec.headers_footers.default_footer.as_ref(),
            };
            let mut ftr_ops = Vec::new();
            let mut actual_ftr_h = 0.0f64;
            if let Some(story) = ftr_story {
                let est_ftr_h = sec_hf_heights[bind.sec_idx].1[slot];
                let est_ftr_y = (sec.page_height_pt - bind.footer_dist_pt - est_ftr_h).max(0.0);
                let ftr_origin = AnchorPageOrigin {
                    origin_x_pt: bind.hf_margin_left_pt,
                    even_mirrored: doc.settings.mirror_margins && bind.logical_page_number.is_multiple_of(2),
                    origin_y_pt: est_ftr_y,
                    body_top_y_pt: page_bt,
                    page_width_pt: sec.page_width_pt,
                    page_height_pt: sec.page_height_pt,
                    margin_top_pt: sec.margins.top_pt,
                    margin_bottom_pt: sec.margins.bottom_pt,
                };
                let hf_bar_x_rel = change_bar_x_for_binding(
                    sec,
                    Some(bind),
                    doc.settings.mirror_margins,
                ) - bind.hf_margin_left_pt;
                let (ops, ftr_h, bg_ops, _) = render_static_flow_blocks_with_bar(
                    &story.blocks,
                    hf_w,
                    &doc.settings,
                    pool,
                    math_measurer,
                    Some(field_ctx),
                    Some(ftr_origin),
                    Some(hf_bar_x_rel),
                );
                actual_ftr_h = ftr_h;
                let ftr_y = (sec.page_height_pt - bind.footer_dist_pt - ftr_h).max(0.0);
                if !bg_ops.is_empty() {
                    let mut tr_bg = translate_cmds(&bg_ops, bind.hf_margin_left_pt, ftr_y);
                    tr_bg.append(&mut page.bg_ops);
                    page.bg_ops = tr_bg;
                }
                ftr_ops = translate_cmds(&ops, bind.hf_margin_left_pt, ftr_y);
            }
            // In MS Word, footer and header layers (in footer-then-header stream order) render behind
            // the document body layer so body tables/shading sit on top of header/footer backdrops.
            let mut hf_ops = ftr_ops;
            hf_ops.append(&mut hdr_ops);
            if !hf_ops.is_empty() {
                hf_ops.append(&mut page.ops);
                page.ops = hf_ops;
            }
            if let Some(ref pb) = sec.page_borders {
                emit_page_borders(page, sec, bind, pb, &doc.settings, actual_hdr_h, actual_ftr_h);
            }
        }
        if let Some(&(orig_w, orig_h, dir)) = orig_section_dirs.get(bind.sec_idx) {
            if dir.is_vertical() {
                let (pivot_x, pivot_y, angle_deg) = match dir {
                    CellTextDirection::TbRl => (orig_w, 0.0, 90.0),
                    CellTextDirection::BtLr => (0.0, orig_h, -90.0),
                    _ => (0.0, 0.0, 0.0),
                };
                let wrap = |layer: &mut Vec<DrawCmd>| {
                    if !layer.is_empty() {
                        let inner = std::mem::take(layer);
                        layer.push(DrawCmd::RotatedGroup {
                            pivot_x,
                            pivot_y,
                            angle_deg,
                            ops: inner,
                        });
                    }
                };
                wrap(&mut page.bg_ops);
                wrap(&mut page.ops);
                wrap(&mut page.fg_ops);
                page.width_pt = orig_w;
                page.height_pt = orig_h;
            }
        }
    }

    super::review_margin::apply_review_margin(doc, &mut pages, pool, math_measurer);

    for page in &mut pages {
        resolve_tab_leaders(&mut page.bg_ops, pool);
        resolve_tab_leaders(&mut page.ops, pool);
        resolve_tab_leaders(&mut page.fg_ops, pool);
    }
    PaginatedDocument { pages, outlines }
}

/// Anchor the repeated glyphs to a common grid after all story offsets.
/// Keep complete cells within the original tab and leave its decorations
/// and the following text at their measured positions.
fn resolve_tab_leaders(ops: &mut [DrawCmd], pool: &mut FontPool) {
    for op in ops {
        match op {
            DrawCmd::TextSegment { x, seg, .. } => {
                let Some(pitch) = seg.leader_pitch_pt.take() else {
                    continue;
                };
                let first = (*x / pitch).ceil();
                let end = ((*x + seg.width_pt) / pitch).floor();
                let count = ((end - first).max(0.0) as usize).min(256);
                let pattern = seg.text.repeat(count);
                if let Some(fill) = super::shaper::shape_text_run(pool, &pattern, &seg.style, false)
                    .into_iter()
                    .next()
                {
                    *x = first * pitch;
                    *seg = fill;
                } else {
                    seg.glyphs.clear();
                    seg.text.clear();
                }
            }
            DrawCmd::RotatedGroup { ops, .. } | DrawCmd::ClipRect { ops, .. } => {
                resolve_tab_leaders(ops, pool);
            }
            _ => {}
        }
    }
}

fn mirrored_paragraph_for_page(
    ir: &ParagraphIR,
    is_even_page: bool,
    settings: &WordLayoutSettings,
) -> Option<ParagraphIR> {
    if !is_even_page || !ir.mirror_indents || ir.in_table {
        return None;
    }
    if settings.do_not_flip_mirror_indents {
        if !ir.bidi
            && ir.ind_left_pt.abs() < 0.1
            && ir.ind_right_pt.abs() < 0.1
            && ir.ind_first_line_pt > 0.1
        {
            let mut cloned = ir.clone();
            cloned.ind_right_pt = ir.ind_first_line_pt;
            return Some(cloned);
        }
        return None;
    }
    if (ir.ind_left_pt - ir.ind_right_pt).abs() > 0.1 {
        let mut cloned = ir.clone();
        std::mem::swap(&mut cloned.ind_left_pt, &mut cloned.ind_right_pt);
        return Some(cloned);
    }
    None
}

fn select_hf_slot(
    title_pg: bool,
    is_first_in_sec: bool,
    even_and_odd: bool,
    logical_page_num: usize,
) -> usize {
    if title_pg && is_first_in_sec {
        1
    } else if even_and_odd && logical_page_num % 2 == 0 {
        2
    } else {
        0
    }
}

fn effective_lr_margins(sec: &SectionIR, mirror_margins: bool, logical_page_num: usize) -> (f64, f64) {
    if mirror_margins && logical_page_num % 2 == 0 {
        (sec.margins.right_pt, sec.margins.left_pt)
    } else {
        (sec.margins.left_pt, sec.margins.right_pt)
    }
}

fn compute_section_columns(sec: &SectionIR, ml: f64, mr: f64) -> Vec<(f64, f64)> {
    let content_w = (sec.page_width_pt - ml - mr).max(72.0);
    if sec.cols_num <= 1 {
        let w = sec
            .col_widths_pt
            .first()
            .map(|&(cw, _)| cw.max(36.0))
            .unwrap_or(content_w);
        return vec![(ml, w)];
    }
    if !sec.col_widths_pt.is_empty() {
        let mut out = Vec::with_capacity(sec.col_widths_pt.len());
        let mut x = ml;
        for &(w, sp) in &sec.col_widths_pt {
            out.push((x, w.max(36.0)));
            x += w.max(36.0) + sp.max(0.0);
        }
        return out;
    }
    let n = sec.cols_num;
    let total_gap = (n - 1) as f64 * sec.cols_space_pt;
    let col_w = ((content_w - total_gap) / (n as f64)).max(36.0);
    (0..n)
        .map(|i| (ml + (i as f64) * (col_w + sec.cols_space_pt), col_w))
        .collect()
}

fn prepare_blocks<'a>(
    blocks: &'a [BlockIR],
    avail_w: f64,
    is_nested: bool,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> Vec<PreparedBlock<'a>> {
    let has_visible_nested = !is_nested
        || blocks
            .iter()
            .any(|b| !matches!(b, BlockIR::Paragraph(p) if p.is_vanished));
    let mut out = Vec::with_capacity(blocks.len());
    for (b_idx, block) in blocks.iter().enumerate() {
        match block {
            BlockIR::Paragraph(p)
                if p.is_vanished && (has_visible_nested || b_idx + 1 < blocks.len()) =>
            {
                continue
            }
            BlockIR::Paragraph(p) => {
                let lines = layout_paragraph_lines(p, avail_w, settings, pool, math_measurer, field_ctx);
                let drop_cap_balance = if !is_nested {
                    out.last().and_then(|prev_blk| match prev_blk {
                        PreparedBlock::Paragraph {
                            ir: prev_ir,
                            lines: prev_lines,
                            ..
                        } => {
                            let fp = prev_ir.frame_pr.filter(|f| f.drop_cap == DropCapKind::Drop)?;
                            let cap_line = prev_lines.first()?;
                            let body_lh = lines.first().map_or(14.0, |l| l.height_pt);
                            let n_lines = f64::from(fp.drop_cap_lines.max(1));
                            let mut cap_w = fp.width_pt.unwrap_or(0.0);
                            for (ix, it) in &cap_line.items {
                                let iw = match it {
                                    PlacedInline::Text(s) => s.width_pt,
                                    PlacedInline::KashidaBar(k) => k.width_pt,
                                    PlacedInline::Image(im) => im.width_pt,
                                    PlacedInline::Composite(c) => c.width_pt,
                                    PlacedInline::Ruby(rb) => rb.width_pt,
                                    PlacedInline::CombinedText(cb) => cb.width_pt,
                                    PlacedInline::Math(m) => m.width_pt,
                                    PlacedInline::ReviewAnchor(_) => 0.0,
                                };
                                cap_w = cap_w.max(*ix + iw);
                            }
                            let cap_w = cap_w.max(8.0);
                            let pad_r = if fp.h_space_pt > 0.0 { fp.h_space_pt } else { 2.0 };
                            let dc_ex = FloatExclusion {
                                x_left_pt: 0.0,
                                x_right_pt: cap_w + pad_r,
                                y_top_pt: -0.5,
                                y_bottom_pt: (n_lines - 0.15).max(0.5) * body_lh,
                                wrap_mode: WrapMode::Square(WrapSide::Right),
                            };
                            let wlines = layout_paragraph_lines_with_floats(
                                p,
                                0.0,
                                avail_w,
                                0.0,
                                1.0e6,
                                &[dc_ex],
                                settings,
                                pool,
                                math_measurer,
                                field_ctx,
                            );
                            Some((wlines, n_lines * body_lh))
                        }
                        _ => None,
                    })
                } else {
                    None
                };
                let meta = BlockSpacingMeta {
                    is_table: false,
                    style_id: p.style_id.clone(),
                    num_id: p.num_id,
                    space_before_pt: p.space_before_pt,
                    space_after_pt: p.space_after_pt,
                    before_auto: p.before_auto,
                    after_auto: p.after_auto,
                    contextual_spacing: p.contextual_spacing,
                    direct_contextual_spacing: p.direct_contextual_spacing,
                };
                out.push(PreparedBlock::Paragraph {
                    ir: p,
                    lines,
                    meta,
                    drop_cap_balance,
                });
            }
            BlockIR::Table(t) => {
                let next_body_para_style = if !is_nested && t.floating.is_none() {
                    blocks[b_idx + 1..]
                        .iter()
                        .find(|nb| !matches!(nb, BlockIR::Paragraph(np) if np.is_vanished))
                        .and_then(|nb| match nb {
                            BlockIR::Paragraph(np) => Some(np.style_id.as_deref()),
                            _ => None,
                        })
                } else {
                    None
                };
                let table = prepare_table(
                    t,
                    avail_w,
                    is_nested,
                    next_body_para_style,
                    settings,
                    pool,
                    math_measurer,
                    field_ctx,
                );
                let first_cell_style_id = t
                    .rows
                    .first()
                    .and_then(|r| r.cells.first())
                    .and_then(|c| c.blocks.first())
                    .and_then(|b| match b {
                        BlockIR::Paragraph(p) => p.style_id.clone(),
                        _ => None,
                    });
                let meta = BlockSpacingMeta {
                    is_table: true,
                    style_id: first_cell_style_id,
                    num_id: None,
                    space_before_pt: 0.0,
                    space_after_pt: 0.0,
                    before_auto: false,
                    after_auto: false,
                    contextual_spacing: false,
                    direct_contextual_spacing: false,
                };
                out.push(PreparedBlock::Table { ir: t, table, meta });
            }
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn prepare_table(
    tbl: &TableIR,
    avail_w: f64,
    is_nested: bool,
    next_body_para_style: Option<Option<&str>>,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> PreparedTable {
    let grid = super::table_layout::resolve_table_grid(
        tbl,
        avail_w,
        is_nested,
        settings,
        pool,
        math_measurer,
        field_ctx,
    );
    let n_cols = grid.col_widths_pt.len();
    let mut rows: Vec<PreparedTableRow> = Vec::with_capacity(tbl.rows.len());

    // First pass: lay out horizontal cell flows (`LrTb`) and compute base row heights.
    for (r_idx, row_ir) in tbl.rows.iter().enumerate() {
        let row_cs = row_ir.cell_spacing_pt.unwrap_or(grid.cell_spacing_pt);
        let row_all_empty_hidemark = !matches!(row_ir.height_rule, RowHeightRule::Exact(_))
            && !row_ir.has_change_bar
            && !row_ir.cells.is_empty()
            && row_ir.cells.iter().all(|c| {
                c.hide_mark
                    && c.v_merge == VMergeKind::None
                    && c.blocks.iter().all(|b| match b {
                        BlockIR::Paragraph(p) => p.inlines.is_empty() && p.list_marker.is_none(),
                        BlockIR::Table(_) => false,
                    })
            });
        let mut row_natural_max_h = 0.0f64;
        let mut row_atleast_floor_h = 0.0f64;
        let mut row_exact_extra_v_mar = 0.0f64;
        let mut row_exact_floor_v_mar = 0.0f64;
        let mut row_max_top_bdr = 0.0f64;
        let mut row_max_bot_bdr = 0.0f64;
        // ECMA-376 §17.4.43: with collapsed borders (`tblCellSpacing == 0`), an explicit
        // vertical `<w:tcMar>` (`top` / `bottom`) on any non-restart cell in a row (including
        // `vMerge="continue"` cells carrying per-row padding overrides) establishes the row's
        // shared vertical text margin for sibling non-merged cells that omit that direct override.
        let (row_shared_top_mar, row_shared_bot_mar) = if row_cs == 0.0 {
            let mut max_t = 0.0f64;
            let mut max_b = 0.0f64;
            for c in &row_ir.cells {
                if matches!(c.v_merge, VMergeKind::None | VMergeKind::Continue) {
                    if c.has_direct_tc_top_mar {
                        max_t = max_t.max(c.margins.top_pt);
                    }
                    if c.has_direct_tc_bottom_mar {
                        max_b = max_b.max(c.margins.bottom_pt);
                    }
                }
            }
            (max_t, max_b)
        } else {
            (0.0, 0.0)
        };
        let mut prep_cells: Vec<PreparedTableCell> = Vec::with_capacity(row_ir.cells.len());
        let mut row_fns: Vec<i64> = Vec::new();

        for (cell_idx, cell_ir) in row_ir.cells.iter().enumerate() {
            if cell_ir.grid_col >= n_cols {
                continue;
            }
            let c0 = cell_ir.grid_col;
            let c1 = (c0 + cell_ir.col_span.max(1)).min(n_cols);
            let (x_off, cell_w) = grid.cell_bounds(c0, c1, tbl.bidi_visual);
            let eff_left_pad = cell_eff_h_pad(cell_ir.margins.left_pt, cell_ir.borders.left, row_cs);
            let eff_right_pad = cell_eff_h_pad(cell_ir.margins.right_pt, cell_ir.borders.right, row_cs);
            let inner_w =
                (cell_w - 2.0 * row_cs - eff_left_pad - eff_right_pad).max(6.0);

            let (mut items, content_h, cell_fns) = if cell_ir.v_merge == VMergeKind::Continue
                || cell_ir.text_direction != CellTextDirection::LrTb
                || row_all_empty_hidemark
            {
                (Vec::new(), 0.0, Vec::new())
            } else {
                let next_para_style: Option<(Option<&str>, bool)> = {
                    let next_row_idx = if cell_ir.v_merge == VMergeKind::Restart {
                        let mut nr = r_idx + 1;
                        while nr < tbl.rows.len() {
                            let is_cont = tbl.rows[nr]
                                .cells
                                .iter()
                                .find(|nc| {
                                    nc.grid_col <= c0 && c0 < nc.grid_col + nc.col_span.max(1)
                                })
                                .is_some_and(|nc| nc.v_merge == VMergeKind::Continue);
                            if is_cont {
                                nr += 1;
                            } else {
                                break;
                            }
                        }
                        nr
                    } else {
                        r_idx + 1
                    };
                    if let Some(next_row) = tbl.rows.get(next_row_idx) {
                        next_row
                            .cells
                            .iter()
                            .find(|nc| nc.grid_col <= c0 && c0 < nc.grid_col + nc.col_span.max(1))
                            .and_then(|nc| nc.blocks.first())
                            .and_then(|b| match b {
                                BlockIR::Paragraph(np) => Some((np.style_id.as_deref(), false)),
                                _ => None,
                            })
                    } else if !is_nested
                        && tbl.floating.is_none()
                        && cell_idx + 1 == row_ir.cells.len()
                    {
                        next_body_para_style.map(|s| (s, true))
                    } else {
                        None
                    }
                };
                let prev_para_style: Option<(Option<&str>, bool)> = if r_idx > 0 {
                    let mut pr = r_idx;
                    let mut found = None;
                    while pr > 0 {
                        pr -= 1;
                        if let Some(pc) = tbl.rows[pr]
                            .cells
                            .iter()
                            .find(|pc| pc.grid_col <= c0 && c0 < pc.grid_col + pc.col_span.max(1))
                        {
                            if pc.v_merge == VMergeKind::Continue {
                                continue;
                            }
                            found = pc.blocks.last().and_then(|b| match b {
                                BlockIR::Paragraph(pp) => Some((pp.style_id.as_deref(), false)),
                                _ => None,
                            });
                            break;
                        }
                        break;
                    }
                    found
                } else {
                    None
                };
                build_cell_flow_items(
                    &cell_ir.blocks,
                    inner_w,
                    eff_left_pad,
                    cell_ir.hide_mark,
                    prev_para_style,
                    next_para_style,
                    settings,
                    pool,
                    math_measurer,
                    field_ctx,
                )
            };
            // In Word <= 2010 (`compat < 15`), a breakable non-header first row of a table
            // does not enforce paragraph widow/orphan control across the first page split.
            if r_idx == 0 && !row_ir.is_header && !row_ir.cant_split && settings.compatibility_mode < 15 {
                for it in &mut items {
                    it.widow_group = None;
                }
            }

            for fid in cell_fns {
                if !row_fns.contains(&fid) {
                    row_fns.push(fid);
                }
            }

            let mut b_top_eff = cell_ir.borders.top.map_or(0.0, |b| b.width_pt);
            let mut b_bot_eff = cell_ir.borders.bottom.map_or(0.0, |b| b.width_pt);
            // An explicit `<w:tblCellSpacing w:w="0"/>` switches the table to separated borders:
            // cells do not collapse horizontal borders across row seams and reserve their own
            // full top and bottom stroke widths.
            let has_sep_zero_spacing = row_cs == 0.0
                && (tbl.has_explicit_cell_spacing || row_ir.cell_spacing_pt.is_some());
            // Under Word's collapsed table border model (`tblCellSpacing` absent), an adjacent
            // row's explicit horizontal border on the shared seam still contributes its half-stroke
            // into this row even when this cell specifies `<w:top w:val="nil"/>` or `<w:bottom w:val="nil"/>`.
            if row_cs == 0.0 && !has_sep_zero_spacing {
                if r_idx > 0 && cell_ir.v_merge != VMergeKind::Continue {
                    let prev_bot = tbl.rows[r_idx - 1]
                        .cells
                        .iter()
                        .filter(|pc| {
                            let pc0 = pc.grid_col;
                            let pc1 = (pc0 + pc.col_span.max(1)).min(n_cols);
                            pc0 < c1 && pc1 > c0
                        })
                        .filter_map(|pc| pc.borders.bottom.map(|b| b.width_pt))
                        .fold(0.0_f64, f64::max);
                    b_top_eff = b_top_eff.max(prev_bot);
                }
                if r_idx + 1 < tbl.rows.len() {
                    let next_continues_vmerge = tbl.rows[r_idx + 1].cells.iter().any(|nc| {
                        let nc0 = nc.grid_col;
                        let nc1 = (nc0 + nc.col_span.max(1)).min(n_cols);
                        nc0 < c1 && nc1 > c0 && nc.v_merge == VMergeKind::Continue
                    });
                    if !next_continues_vmerge {
                        let next_top = tbl.rows[r_idx + 1]
                            .cells
                            .iter()
                            .filter(|nc| {
                                let nc0 = nc.grid_col;
                                let nc1 = (nc0 + nc.col_span.max(1)).min(n_cols);
                                nc0 < c1 && nc1 > c0
                            })
                            .filter_map(|nc| nc.borders.top.map(|b| b.width_pt))
                            .fold(0.0_f64, f64::max);
                        b_bot_eff = b_bot_eff.max(next_top);
                    }
                }
            }
            row_max_top_bdr = row_max_top_bdr.max(b_top_eff);
            row_max_bot_bdr = row_max_bot_bdr.max(b_bot_eff);
            let mut eff_margins = cell_ir.margins;
            if cell_ir.v_merge == VMergeKind::None {
                if !cell_ir.has_direct_tc_top_mar && row_shared_top_mar > eff_margins.top_pt {
                    eff_margins.top_pt = row_shared_top_mar;
                }
                if !cell_ir.has_direct_tc_bottom_mar && row_shared_bot_mar > eff_margins.bottom_pt {
                    eff_margins.bottom_pt = row_shared_bot_mar;
                }
            }
            let v_mar = eff_margins.top_pt + eff_margins.bottom_pt;
            let v_bdr_half = 0.5 * b_top_eff + 0.5 * b_bot_eff;
            let collapsed_bdr_h = if row_cs > 0.0 {
                0.0
            } else if has_sep_zero_spacing {
                b_top_eff + b_bot_eff
            } else {
                v_bdr_half
            };

            let full_cell_h = content_h + v_mar + collapsed_bdr_h;
            if cell_ir.v_merge == VMergeKind::None && cell_ir.text_direction == CellTextDirection::LrTb {
                row_natural_max_h = row_natural_max_h.max(full_cell_h);
            }
            if cell_ir.text_direction == CellTextDirection::LrTb {
                if let RowHeightRule::AtLeast(min_h) = row_ir.height_rule {
                    // ECMA-376 §17.4.81 / MS-DOCX: in Word 2010+ (`compatibilityMode >= 14`) or
                    // with `cantSplit`, explicit vertical cell/table margins (including shared
                    // row margins inherited from sibling `vMerge="continue"` cells) and horizontal
                    // border halves add on top of `<w:trHeight w:hRule="atLeast"/>`.
                    let has_eff_v_mar = cell_ir.has_explicit_v_mar
                        || (cell_ir.v_merge == VMergeKind::None
                            && (row_shared_top_mar >= 0.5 || row_shared_bot_mar >= 0.5));
                    let cell_floor = if cell_ir.v_merge != VMergeKind::Continue
                        && has_eff_v_mar
                        && v_mar >= 0.5
                        && (settings.compatibility_mode >= 14 || row_ir.cant_split)
                    {
                        min_h + v_mar + v_bdr_half
                    } else {
                        min_h + collapsed_bdr_h
                    };
                    row_atleast_floor_h = row_atleast_floor_h.max(cell_floor);
                }
            }
            if matches!(row_ir.height_rule, RowHeightRule::Exact(_))
                && ((settings.compatibility_mode >= 14 && cell_ir.has_direct_tc_v_mar)
                    || (settings.compatibility_mode <= 12 && cell_ir.has_explicit_v_mar))
            {
                // Word 2010 (`compat == 14`) adds both direct top and bottom `<w:tcMar>` on top of
                // `<w:trHeight w:hRule="exact"/>` for top-aligned cells, whereas vertically centered
                // or bottom-aligned cells absorb top `<w:tcMar>` inside the exact slot just like
                // Word 2013+ (`compat >= 15`); legacy Word 2007 (`compat <= 12`) likewise extends
                // exact rows by explicit table/cell bottom `<w:tblCellMar>` / `<w:tcMar>`.
                let exact_v_mar = if settings.compatibility_mode == 14
                    && cell_ir.v_align == CellVAlign::Top
                {
                    v_mar
                } else {
                    eff_margins.bottom_pt
                };
                if exact_v_mar >= 0.5 {
                    row_exact_extra_v_mar = row_exact_extra_v_mar.max(exact_v_mar);
                }
                if v_mar >= 0.5 {
                    row_exact_floor_v_mar = row_exact_floor_v_mar.max(v_mar);
                }
            }

            prep_cells.push(PreparedTableCell {
                grid_col: c0,
                col_span: c1 - c0,
                x_offset_pt: x_off,
                width_pt: cell_w,
                effective_height_pt: 0.0,
                v_merge: cell_ir.v_merge,
                v_merge_end_row: 0,
                bg_color: cell_ir.bg_color,
                borders: cell_ir.borders,
                own_bottom_border_pt: cell_ir.own_bottom_border_pt,
                content_height_pt: content_h,
                v_align: cell_ir.v_align,
                text_direction: cell_ir.text_direction,
                margins: eff_margins,
                collapsed_bdr_h_pt: collapsed_bdr_h,
                items,
                rotated_ops: Vec::new(),
            });
        }

        if !tbl.bidi_visual
            && tbl.floating.is_none()
            && !prep_cells.is_empty()
            && let Some(ra) = row_ir.row_align
        {
            let row_min_x = prep_cells
                .iter()
                .map(|c| c.x_offset_pt)
                .fold(f64::INFINITY, f64::min);
            let row_max_x = prep_cells
                .iter()
                .map(|c| c.x_offset_pt + c.width_pt)
                .fold(f64::NEG_INFINITY, f64::max);
            let row_w = (row_max_x - row_min_x).max(0.0);
            if row_w > 1.0 {
                let row_target_x = match ra {
                    TableAlign::Left => tbl.indent_pt,
                    TableAlign::Center => (avail_w - row_w) * 0.5,
                    TableAlign::Right => avail_w - row_w,
                };
                let row_dx = (row_target_x - grid.table_x_offset_pt) - row_min_x;
                if row_dx.abs() > 0.5 {
                    for pc in &mut prep_cells {
                        pc.x_offset_pt += row_dx;
                    }
                }
            }
        }

        // When any cell in this row carries horizontal cell borders while sibling
        // non-merged cells omit direct top or bottom borders, MS Word still reserves the
        // collapsed row border stroke thickness across the row's natural and split height.
        let mut row_shared_top_bdr = 0.0_f64;
        let mut row_shared_bot_bdr = 0.0_f64;
        for pc in &prep_cells {
            match pc.v_merge {
                VMergeKind::Continue | VMergeKind::None => {
                    if let Some(b) = pc.borders.top {
                        row_shared_top_bdr = row_shared_top_bdr.max(b.width_pt);
                    }
                    if let Some(b) = pc.borders.bottom {
                        row_shared_bot_bdr = row_shared_bot_bdr.max(b.width_pt);
                    }
                }
                VMergeKind::Restart => {
                    if let Some(b) = pc.borders.top {
                        row_shared_top_bdr = row_shared_top_bdr.max(b.width_pt);
                    }
                    if pc.own_bottom_border_pt > 0.0 {
                        row_shared_bot_bdr = row_shared_bot_bdr.max(pc.own_bottom_border_pt);
                    }
                }
            }
        }
        if row_cs == 0.0 && (row_shared_top_bdr > 0.0 || row_shared_bot_bdr > 0.0) {
            for pc in &mut prep_cells {
                if pc.v_merge == VMergeKind::None && pc.text_direction == CellTextDirection::LrTb {
                    let eff_top = pc
                        .borders
                        .top
                        .map_or(row_shared_top_bdr, |b| b.width_pt.max(row_shared_top_bdr));
                    let eff_bot = pc
                        .borders
                        .bottom
                        .map_or(row_shared_bot_bdr, |b| b.width_pt.max(row_shared_bot_bdr));
                    let eff_bdr_h = 0.5 * eff_top + 0.5 * eff_bot;
                    if eff_bdr_h > pc.collapsed_bdr_h_pt {
                        pc.collapsed_bdr_h_pt = eff_bdr_h;
                        let full_with_row_bdr = pc.content_height_pt
                            + pc.margins.top_pt
                            + pc.margins.bottom_pt
                            + pc.collapsed_bdr_h_pt;
                        row_natural_max_h = row_natural_max_h.max(full_with_row_bdr);
                    }
                }
            }
        }
        let base_row_h = match row_ir.height_rule {
            RowHeightRule::Auto => {
                if row_all_empty_hidemark {
                    0.0
                } else if row_natural_max_h > 0.1 {
                    row_natural_max_h
                } else {
                    4.0
                }
            }
            RowHeightRule::AtLeast(min_h) => row_natural_max_h
                .max(row_atleast_floor_h.max(min_h))
                .max(4.0),
            RowHeightRule::Exact(ex_h) => {
                if row_exact_floor_v_mar > 0.0 && ex_h <= row_exact_floor_v_mar {
                    row_exact_floor_v_mar.max(2.0)
                } else if row_exact_extra_v_mar > 0.0 && ex_h <= row_exact_extra_v_mar {
                    row_exact_extra_v_mar.max(2.0)
                } else {
                    (ex_h + row_exact_extra_v_mar).max(row_exact_floor_v_mar).max(2.0)
                }
            }
        };
        // Separate-border rows (`tblCellSpacing > 0`) do not collapse adjacent horizontal strokes,
        // so both cell borders occupy their full stroke thickness outside the cell box.
        let sep_bdr_extra = if row_cs > 0.0 {
            row_max_top_bdr + row_max_bot_bdr
        } else {
            0.0
        };
        let row_h = base_row_h + 2.0 * row_cs + sep_bdr_extra;

        // ECMA-376 §17.3.1.14: a table row stays attached to the following row when
        // `<w:keepNext/>` is active on the trailing paragraph of its opening non-continued cell,
        // except when that cell is a short sidebar heading beside a much taller multi-line body cell.
        let keep_with_next = row_ir
            .cells
            .iter()
            .enumerate()
            .find(|(_, c)| c.v_merge != VMergeKind::Continue && !c.blocks.is_empty())
            .is_some_and(|(ci, first_cell)| {
                let first_has_kn = matches!(
                    first_cell.blocks.last(),
                    Some(BlockIR::Paragraph(p)) if p.keep_next
                );
                if !first_has_kn {
                    return false;
                }
                let first_h = prep_cells.get(ci).map_or(row_h, |pc| pc.content_height_pt);
                let is_short_sidebar_heading =
                    row_ir.cells.len() >= 2 && row_h > 96.0 && first_h < row_h * 0.4;
                !is_short_sidebar_heading
            });

        let min_height_floor_pt = match row_ir.height_rule {
            RowHeightRule::Auto => 0.0,
            RowHeightRule::AtLeast(min_h) => {
                row_atleast_floor_h.max(min_h) + 2.0 * row_cs + sep_bdr_extra
            }
            RowHeightRule::Exact(_) => row_h,
        };
        rows.push(PreparedTableRow {
            is_header: row_ir.is_header,
            cant_split: row_ir.cant_split,
            keep_with_next,
            height_rule: row_ir.height_rule,
            height_pt: row_h,
            min_height_floor_pt,
            cell_spacing_pt: row_cs,
            has_change_bar: row_ir.has_change_bar,
            has_row_level_change_bar: row_ir.has_row_level_change_bar,
            cells: prep_cells,
            referenced_footnotes: row_fns,
        });
    }

    // Second pass: resolve vertical merges (`Restart` .. `Continue`), span row heights,
    // and lay out vertical-text cells (`BtLr` / `TbRl`) against their resolved span height.
    let num_rows = rows.len();
    for r in 0..num_rows {
        let num_cells = rows[r].cells.len();
        for c_idx in 0..num_cells {
            let col = rows[r].cells[c_idx].grid_col;
            let span = rows[r].cells[c_idx].col_span;
            let vm = rows[r].cells[c_idx].v_merge;
            let row_cs = rows[r].cell_spacing_pt;

            if vm == VMergeKind::None {
                rows[r].cells[c_idx].effective_height_pt = rows[r].height_pt;
                rows[r].cells[c_idx].v_merge_end_row = r + 1;
            } else if vm == VMergeKind::Restart {
                let mut span_end = r + 1;
                let mut span_h = rows[r].height_pt;
                while span_end < num_rows {
                    let cont_opt = rows[span_end].cells.iter().position(|cc| {
                        cc.grid_col == col && cc.col_span == span && cc.v_merge == VMergeKind::Continue
                    });
                    if cont_opt.is_some() {
                        span_h += rows[span_end].height_pt;
                        span_end += 1;
                    } else {
                        break;
                    }
                }
                rows[r].cells[c_idx].v_merge_end_row = span_end;

                if rows[r].cells[c_idx].text_direction == CellTextDirection::LrTb {
                    let bdr_h = if row_cs == 0.0 {
                        0.5 * rows[r].cells[c_idx].borders.top.map_or(0.0, |b| b.width_pt)
                            + 0.5 * rows[r].cells[c_idx].borders.bottom.map_or(0.0, |b| b.width_pt)
                    } else {
                        0.0
                    };
                    let needed_h = rows[r].cells[c_idx].content_height_pt
                        + rows[r].cells[c_idx].margins.top_pt
                        + rows[r].cells[c_idx].margins.bottom_pt
                        + bdr_h
                        + 2.0 * row_cs;
                    if needed_h > span_h
                        && !matches!(tbl.rows[span_end - 1].height_rule, RowHeightRule::Exact(_))
                    {
                        let deficit = needed_h - span_h;
                        rows[span_end - 1].height_pt += deficit;
                        span_h = needed_h;
                    }
                }
                rows[r].cells[c_idx].effective_height_pt = span_h;
            }
        }
    }

    // Re-sync `effective_height_pt` after any sibling `vMerge` expansion and lay out rotated cells.
    for r in 0..num_rows {
        let rh = rows[r].height_pt;
        let row_cs = rows[r].cell_spacing_pt;
        for c_idx in 0..rows[r].cells.len() {
            let vm = rows[r].cells[c_idx].v_merge;
            if vm == VMergeKind::None {
                rows[r].cells[c_idx].effective_height_pt = rh;
            } else if vm == VMergeKind::Restart {
                let end_r = rows[r].cells[c_idx].v_merge_end_row.min(num_rows);
                let total_h: f64 = rows[r..end_r].iter().map(|rr| rr.height_pt).sum();
                rows[r].cells[c_idx].effective_height_pt = total_h;
            }

            if vm != VMergeKind::Continue
                && rows[r].cells[c_idx].text_direction != CellTextDirection::LrTb
            {
                let eff_h = rows[r].cells[c_idx].effective_height_pt;
                let mar = rows[r].cells[c_idx].margins;
                let rot_avail_w = (eff_h - 2.0 * row_cs - mar.top_pt - mar.bottom_pt).max(12.0);
                // Locate matching source IR cell to shape rotated text along `rot_avail_w`.
                if let Some(src_cell) = tbl.rows[r]
                    .cells
                    .iter()
                    .find(|sc| sc.grid_col == rows[r].cells[c_idx].grid_col)
                {
                    let (mut rot_ops, rot_h, rot_bg, rot_fns) = render_static_flow_blocks(
                        &src_cell.blocks,
                        rot_avail_w,
                        settings,
                        pool,
                        math_measurer,
                        field_ctx,
                        None,
                    );
                    if !rot_bg.is_empty() {
                        let mut combined = rot_bg;
                        combined.append(&mut rot_ops);
                        rot_ops = combined;
                    }
                    rows[r].cells[c_idx].content_height_pt = rot_h;
                    rows[r].cells[c_idx].rotated_ops = rot_ops;
                    for fid in rot_fns {
                        if !rows[r].referenced_footnotes.contains(&fid) {
                            rows[r].referenced_footnotes.push(fid);
                        }
                    }
                }
            }
        }
    }

    let last_bot_bdr_ext = if grid.cell_spacing_pt == 0.0 {
        rows.last()
            .map(|r| {
                r.cells
                    .iter()
                    .filter_map(|c| c.borders.bottom.map(|b| b.width_pt))
                    .fold(0.0f64, f64::max)
                    * 0.5
            })
            .unwrap_or(0.0)
    } else {
        0.0
    };
    let total_height_pt: f64 = rows.iter().map(|r| r.height_pt).sum::<f64>()
        + if grid.cell_spacing_pt > 0.0 {
            2.0 * grid.cell_spacing_pt
        } else {
            last_bot_bdr_ext
        };

    PreparedTable {
        table_x_offset: grid.table_x_offset_pt,
        total_width_pt: grid.total_width_pt,
        total_height_pt,
        floating: tbl.floating,
        has_cell_frame_pr: tbl.has_cell_frame_pr,
        cell_frame_pr: tbl.cell_frame_pr,
        cell_spacing_pt: grid.cell_spacing_pt,
        tbl_borders: tbl.tbl_borders,
        outer_top_compound_bdr_pt: tbl.outer_top_compound_bdr_pt,
        outer_bottom_compound_bdr_pt: tbl.outer_bottom_compound_bdr_pt,
        inside_h: tbl.inside_h,
        rows,
    }
}

/// Builds a vertically splittable sequence of [`CellFlowItem`]s for a table cell's block story.
#[allow(clippy::too_many_arguments)]
fn build_cell_flow_items(
    blocks: &[BlockIR],
    avail_w: f64,
    cell_left_pad_pt: f64,
    cell_hide_mark: bool,
    prev_para_style: Option<(Option<&str>, bool)>,
    next_para_style: Option<(Option<&str>, bool)>,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> (Vec<CellFlowItem>, f64, Vec<i64>) {
    let prepared = prepare_blocks(blocks, avail_w, true, settings, pool, math_measurer, field_ctx);
    let has_cell_wrapping_floats = prepared.iter().any(|b| match b {
        PreparedBlock::Paragraph { ir, .. } => {
            ir.anchored_images.iter().any(|a| a.wrap_mode != WrapMode::None)
                || ir.anchored_textboxes.iter().any(|t| t.wrap_mode != WrapMode::None)
        }
        _ => false,
    });
    let cell_has_inline_img = prepared.iter().any(|b| match b {
        PreparedBlock::Paragraph { ir, .. } => {
            ir.inlines
                .iter()
                .any(|inl| matches!(inl, InlineIR::InlineImage(_) | InlineIR::InlineComposite(_)))
        }
        _ => false,
    });
    let mut cell_exclusions: Vec<FloatExclusion> = Vec::new();
    let mut max_float_bottom_y: f64 = 0.0;
    let mut items: Vec<CellFlowItem> = Vec::new();
    let mut all_fns: Vec<i64> = Vec::new();
    let mut y = 0.0f64;
    let mut prev_meta: Option<BlockSpacingMeta> = None;

    for (idx, block) in prepared.iter().enumerate() {
        match block {
            PreparedBlock::Paragraph { ir, lines, meta, .. } => {
                // ECMA-376 §17.4.66 / §17.4.23 (`<w:hideMark/>`): a mandatory empty trailing
                // `<w:p>` inside a `<w:tc>` after a nested `<w:tbl>` or inside a cell with
                // `<w:hideMark/>` contributes zero height to the row.
                let is_mandatory_empty_after_nested_tbl = idx > 0
                    && idx + 1 == prepared.len()
                    && (cell_hide_mark || matches!(prepared[idx - 1], PreparedBlock::Table { .. }))
                    && ir.list_marker.is_none()
                    && ir.anchored_images.is_empty()
                    && ir.anchored_textboxes.is_empty()
                    && ir.borders == BoxBorders::default()
                    && ir.bg_color.is_none()
                    && lines.iter().all(line_is_visually_empty);
                if is_mandatory_empty_after_nested_tbl {
                    continue;
                }
                // Inside a table cell, MS Word preserves explicit `space_before` on the
                // opening paragraph (`idx == 0`) rather than suppressing it as at a page top.
                let prev_para_borders: Option<&BoxBorders> = if idx > 0 {
                    match &prepared[idx - 1] {
                        PreparedBlock::Paragraph { ir: prev_ir, .. } => Some(&prev_ir.borders),
                        _ => None,
                    }
                } else {
                    None
                };
                let next_para_borders: Option<&BoxBorders> = prepared.get(idx + 1).and_then(|nb| {
                    match nb {
                        PreparedBlock::Paragraph { ir: next_ir, .. } => Some(&next_ir.borders),
                        _ => None,
                    }
                });
                let pbdr_top_ext = para_border_top_extent(prev_para_borders, &ir.borders);
                let pbdr_bot_ext = para_border_bottom_extent(&ir.borders, next_para_borders);
                let joins_prev_bdr = prev_para_borders
                    .is_some_and(|pb| *pb == ir.borders && *pb != BoxBorders::default());
                let joins_next_bdr = next_para_borders
                    .is_some_and(|nb| *nb == ir.borders && *nb != BoxBorders::default());

                let cell_para_box_top_y = y;
                let suppress_cs_before = idx == 0
                    && settings.compatibility_mode >= 15
                    && !meta.before_auto
                    && meta.contextual_spacing
                    && meta.num_id.is_none()
                    && prev_para_style.is_some_and(|(ps, _)| ps == meta.style_id.as_deref());
                let gap = compute_inter_block_gap(
                    prev_meta.as_ref(),
                    meta,
                    settings,
                    idx == 0,
                    !suppress_cs_before,
                );
                y += gap + pbdr_top_ext;

                let cell_anc_y = |rel_v: AnchorRelV, off_y: f64, base_para_y: f64, line_y: f64| -> Option<f64> {
                    match rel_v {
                        AnchorRelV::Paragraph => Some((base_para_y + off_y).max(0.0)),
                        AnchorRelV::Line => Some((line_y + off_y).max(0.0)),
                        AnchorRelV::Page | AnchorRelV::Margin | AnchorRelV::TopMargin => {
                            // With `layoutInCell="1"`, page/margin-relative vertical offsets anchor inside
                            // the cell relative to the cell top rather than adding the running flow `y`.
                            if off_y < 760.0 {
                                Some(off_y.max(0.0))
                            } else {
                                None
                            }
                        }
                        _ => Some((base_para_y + off_y).max(0.0)),
                    }
                };
                let cell_anc_x = |h_align: Option<ParaAlign>, off_x: f64, obj_w: f64| -> f64 {
                    match h_align {
                        Some(ParaAlign::Center) => ((avail_w - obj_w) * 0.5).max(0.0) + off_x,
                        Some(ParaAlign::Right) => (avail_w - obj_w).max(0.0) + off_x,
                        _ => off_x,
                    }
                };
                if has_cell_wrapping_floats {
                    for anc in &ir.anchored_images {
                        if anc.wrap_mode == WrapMode::None {
                            continue;
                        }
                        if let Some(ay) = cell_anc_y(anc.rel_v, anc.offset_y_pt, cell_para_box_top_y, y) {
                            max_float_bottom_y = max_float_bottom_y.max(ay + anc.height_pt);
                            push_polygon_float_exclusions(
                                &mut cell_exclusions,
                                cell_anc_x(anc.h_align, anc.offset_x_pt, anc.width_pt),
                                ay,
                                anc.width_pt,
                                anc.height_pt,
                                anc.dist_left_pt,
                                anc.dist_right_pt,
                                anc.dist_top_pt,
                                anc.dist_bottom_pt,
                                anc.wrap_mode,
                                &anc.wrap_polygon,
                                Some((0.0, avail_w)),
                                Some(0.0),
                            );
                        }
                    }
                    for tb in &ir.anchored_textboxes {
                        if tb.wrap_mode == WrapMode::None {
                            continue;
                        }
                        if let Some(ty) = cell_anc_y(tb.rel_v, tb.offset_y_pt, cell_para_box_top_y, y) {
                            max_float_bottom_y = max_float_bottom_y.max(ty + tb.height_pt);
                            push_polygon_float_exclusions(
                                &mut cell_exclusions,
                                cell_anc_x(tb.h_align, tb.offset_x_pt, tb.width_pt),
                                ty,
                                tb.width_pt,
                                tb.height_pt,
                                tb.dist_left_pt,
                                tb.dist_right_pt,
                                tb.dist_top_pt,
                                tb.dist_bottom_pt,
                                tb.wrap_mode,
                                &tb.wrap_polygon,
                                Some((0.0, avail_w)),
                                Some(0.0),
                            );
                        }
                    }
                }
                let has_cell_para_content =
                    !ir.inlines.is_empty() || ir.list_marker.is_some();
                let has_visible_cell_para_content = ir.list_marker.is_some()
                    || ir.inlines.iter().any(|inl| match inl {
                        InlineIR::Text(r) | InlineIR::BorderedText { run: r, .. } => {
                            r.text.chars().any(|c| !c.is_whitespace())
                        }
                        InlineIR::Tab(_) | InlineIR::PositionalTab { .. } => false,
                        _ => true,
                    });
                // Inside a table cell, an anchor-only paragraph carrying a wrapped vertical
                // connector (`layoutInCell="1"`, `relativeFrom="page"`) reserves its vertical
                // span or advances the flow cursor to its cell-relative vertical offset.
                let mut cell_vert_rule_min_h = 0.0f64;
                if !has_visible_cell_para_content && !ir.anchored_images.is_empty() {
                    let base_line_h = lines.first().map_or(11.5, |l| l.height_pt).max(6.0);
                    for anc in &ir.anchored_images {
                        let is_vert_rule = anc.rel_v == AnchorRelV::Page
                            && anc.width_pt <= 6.0
                            && anc.height_pt >= 18.0
                            && anc.height_pt > anc.width_pt * 3.0;
                        if !is_vert_rule {
                            continue;
                        }
                        if matches!(anc.wrap_mode, WrapMode::Tight(_)) && anc.behind_doc {
                            cell_vert_rule_min_h = cell_vert_rule_min_h.max(anc.height_pt);
                        } else if matches!(anc.wrap_mode, WrapMode::Through(_)) && !anc.behind_doc {
                            let dy = anc.offset_y_pt - y;
                            if dy > 0.0 && dy <= 10.0 * base_line_h {
                                y += dy;
                            }
                        }
                    }
                }
                let wrapped_cell_lines = if !cell_exclusions.is_empty() && has_cell_para_content {
                    Some(layout_paragraph_lines_with_floats(
                        ir,
                        0.0,
                        avail_w,
                        y,
                        f64::INFINITY,
                        &cell_exclusions,
                        settings,
                        pool,
                        math_measurer,
                        field_ctx,
                    ))
                } else {
                    None
                };
                let eff_lines: &[LaidOutLine] = wrapped_cell_lines.as_deref().unwrap_or(lines.as_slice());
                let total_lines = eff_lines.len();

                for (l_idx, line) in eff_lines.iter().enumerate() {
                    if line.y_skip_before_pt > 0.0 {
                        y += line.y_skip_before_pt;
                    }
                    let mut ops = Vec::new();
                    let mut unaligned_bg_ops = Vec::new();
                    let mut fg_cell_ops = Vec::new();
                    let mut page_rel_bg_ops = Vec::new();
                    let mut page_rel_fg_ops = Vec::new();
                    let mut page_rel_min_bottom_pt = 0.0f64;
                    if l_idx == 0 && (!ir.anchored_images.is_empty() || !ir.anchored_textboxes.is_empty()) {
                        enum CellAnc<'a> {
                            Img(&'a AnchoredImageIR),
                            Tb(&'a AnchoredTextBoxIR),
                        }
                        let mut cell_ancs: Vec<(u32, usize, CellAnc<'_>)> = Vec::with_capacity(
                            ir.anchored_images.len() + ir.anchored_textboxes.len(),
                        );
                        for (i, anc) in ir.anchored_images.iter().enumerate() {
                            cell_ancs.push((anc.relative_height, i, CellAnc::Img(anc)));
                        }
                        let tb_off = ir.anchored_images.len();
                        for (i, tb) in ir.anchored_textboxes.iter().enumerate() {
                            cell_ancs.push((tb.relative_height, tb_off + i, CellAnc::Tb(tb)));
                        }
                        cell_ancs.sort_by_key(|&(z, i, _)| (z, i));
                        // Unwrapped objects can protrude above the cell without
                        // changing the row height or excluding any text.
                        let draw_y = |rel_v, wrap, dy: f64| {
                            let page_rel = rel_v == AnchorRelV::Page && dy < 760.0;
                            let top = match rel_v {
                                AnchorRelV::Page if page_rel && wrap == WrapMode::None => dy,
                                AnchorRelV::Page if page_rel => dy.max(0.0),
                                AnchorRelV::Paragraph => cell_para_box_top_y + dy,
                                _ => y + dy,
                            };
                            (page_rel, top)
                        };
                        for (_, _, ch) in cell_ancs {
                            match ch {
                                CellAnc::Img(anc) => {
                                    let (is_page_rel, anc_draw_y) =
                                        draw_y(anc.rel_v, anc.wrap_mode, anc.offset_y_pt);
                                    // Page offsets of an unwrapped picture start at the
                                    // cell edge. Column offsets start after the padding.
                                    let draw_x = if is_page_rel
                                        && anc.rel_h == AnchorRelH::Page
                                        && anc.wrap_mode == WrapMode::None
                                        && anc.h_align.is_none()
                                    {
                                        anc.offset_x_pt - cell_left_pad_pt
                                    } else {
                                        cell_anc_x(anc.h_align, anc.offset_x_pt, anc.width_pt)
                                    };
                                    let cmd = build_anchored_image_draw_cmd(
                                        anc,
                                        draw_x,
                                        anc_draw_y,
                                    );
                                    if is_page_rel {
                                        if anc.wrap_mode != WrapMode::None {
                                            page_rel_min_bottom_pt = page_rel_min_bottom_pt
                                                .max(anc_draw_y + anc.height_pt + anc.dist_bottom_pt);
                                        }
                                        if anc.behind_doc {
                                            page_rel_bg_ops.push(cmd);
                                        } else {
                                            page_rel_fg_ops.push(cmd);
                                        }
                                    } else if anc.behind_doc {
                                        unaligned_bg_ops.push(cmd);
                                    } else {
                                        fg_cell_ops.push(cmd);
                                    }
                                }
                                CellAnc::Tb(tb) => {
                                    let (is_page_rel, tb_draw_y) =
                                        draw_y(tb.rel_v, tb.wrap_mode, tb.offset_y_pt);
                                    let (mut tb_cmds, box_h) = render_anchored_textbox_cmds(
                                        tb,
                                        cell_anc_x(tb.h_align, tb.offset_x_pt, tb.width_pt),
                                        tb_draw_y,
                                        settings,
                                        pool,
                                        math_measurer,
                                        field_ctx,
                                    );
                                    if is_page_rel {
                                        if tb.wrap_mode != WrapMode::None {
                                            let eff_h = if tb.height_pt >= 0.45 {
                                                tb.height_pt
                                            } else {
                                                box_h
                                            };
                                            page_rel_min_bottom_pt = page_rel_min_bottom_pt
                                                .max(tb_draw_y + eff_h + tb.dist_bottom_pt);
                                        }
                                        if tb.behind_doc {
                                            page_rel_bg_ops.append(&mut tb_cmds);
                                        } else {
                                            page_rel_fg_ops.append(&mut tb_cmds);
                                        }
                                    } else if tb.behind_doc {
                                        unaligned_bg_ops.append(&mut tb_cmds);
                                    } else {
                                        fg_cell_ops.append(&mut tb_cmds);
                                    }
                                }
                            }
                        }
                    }

                    if let Some(bg) = ir.bg_color {
                        let bx = ir.ind_left_pt;
                        let bw = (avail_w - ir.ind_left_pt - ir.ind_right_pt).max(1.0);
                        ops.push(DrawCmd::FillRect {
                            x: bx,
                            y,
                            w: bw,
                            h: line.height_pt,
                            color: bg,
                        });
                    }
                    emit_line_draw_cmds(
                        &mut ops,
                        line,
                        0.0,
                        y,
                        settings,
                        pool,
                        math_measurer,
                        field_ctx,
                    );
                    ops.append(&mut fg_cell_ops);

                    if ir.borders != BoxBorders::default() {
                        emit_paragraph_box_decorations(
                            &mut ops,
                            ir,
                            0.0,
                            avail_w,
                            y,
                            line.height_pt,
                            l_idx == 0 && !joins_prev_bdr,
                            l_idx + 1 == total_lines && !joins_next_bdr,
                        );
                        if l_idx == 0 && joins_prev_bdr {
                            emit_paragraph_between_border(&mut ops, ir, 0.0, avail_w, y);
                        }
                    }

                    for &fid in &line.referenced_footnotes {
                        if !all_fns.contains(&fid) {
                            all_fns.push(fid);
                        }
                    }

                    let pbdr_extra = if l_idx + 1 == total_lines {
                        pbdr_bot_ext
                    } else {
                        0.0
                    };
                    let vert_rule_min = if l_idx == 0 { cell_vert_rule_min_h } else { 0.0 };
                    let item_h = line.height_pt.max(vert_rule_min) + pbdr_extra;
                    let trailing_after_pt = if l_idx + 1 == total_lines
                        && idx + 1 < prepared.len()
                        && !ir.after_auto
                        && !ir.direct_contextual_spacing
                        && ((ir.num_id.is_some() && ir.space_after_pt >= 10.0)
                            || (cell_has_inline_img && ir.space_after_pt >= 5.0))
                    {
                        let suppressed_by_next_same_style =
                            ir.contextual_spacing
                                && prepared.get(idx + 1).is_some_and(|nb| match nb {
                                    PreparedBlock::Paragraph { ir: next_ir, .. } => {
                                        ir.style_id.is_some() && ir.style_id == next_ir.style_id
                                    }
                                    _ => false,
                                });
                        if suppressed_by_next_same_style {
                            0.0
                        } else {
                            ir.space_after_pt
                        }
                    } else {
                        0.0
                    };
                    items.push(CellFlowItem {
                        y_pt: y,
                        height_pt: item_h,
                        trailing_after_pt,
                        ops,
                        unaligned_bg_ops,
                        page_rel_bg_ops,
                        page_rel_fg_ops,
                        page_rel_min_bottom_pt,
                        referenced_footnotes: line.referenced_footnotes.clone(),
                        widow_group: (settings.compatibility_mode >= 15
                            && ir.widow_control
                            && total_lines >= 2)
                            .then_some((idx as u32, l_idx, total_lines)),
                        keep_lines_group: (settings.compatibility_mode >= 15
                            && ir.keep_lines
                            && total_lines >= 2)
                            .then_some(idx as u32),
                        keep_with_next: settings.compatibility_mode >= 15
                            && ir.keep_next
                            && idx + 1 < prepared.len(),
                        has_revision: line.has_revision || ir.has_para_level_change_bar,
                    });
                    y += item_h;
                }
                prev_meta = Some(meta.clone());
            }
            PreparedBlock::Table { table, meta, .. } => {
                let gap = compute_inter_block_gap(prev_meta.as_ref(), meta, settings, prev_meta.is_none(), false);
                let mut nested_tbl_x_off = table.table_x_offset;
                let mut nested_float_bot_pad = 0.0f64;
                if let Some(fp) = table.floating {
                    let fp_x_off = fp.tblp_x_pt.unwrap_or(if fp.x_spec.is_some() {
                        0.0
                    } else {
                        table.table_x_offset
                    });
                    let tx = match fp.x_spec {
                        Some(ParaAlign::Center) => {
                            ((avail_w - table.total_width_pt) * 0.5).max(0.0) + fp_x_off
                        }
                        Some(ParaAlign::Right) => {
                            (avail_w - table.total_width_pt).max(0.0) + fp_x_off
                        }
                        _ => fp_x_off,
                    };
                    let ty = match fp.vert_anchor {
                        AnchorRelV::Page | AnchorRelV::Margin | AnchorRelV::TopMargin => {
                            fp.tblp_y_pt.unwrap_or(0.0).max(0.0)
                        }
                        _ => (y + gap + fp.tblp_y_pt.unwrap_or(0.0)).max(0.0),
                    };
                    let ex_l = tx - fp.left_from_text_pt;
                    let ex_r = tx + table.total_width_pt + fp.right_from_text_pt;
                    let left_space = ex_l;
                    let right_space = avail_w - ex_r;
                    let is_side_wrap = left_space >= 18.0 || right_space >= 18.0;
                    let is_offset_float = matches!(
                        fp.vert_anchor,
                        AnchorRelV::Paragraph | AnchorRelV::Line
                    ) && fp.tblp_y_pt.unwrap_or(0.0) > 12.0;
                    if is_side_wrap || is_offset_float {
                        cell_exclusions.push(FloatExclusion {
                            x_left_pt: ex_l.max(0.0),
                            x_right_pt: ex_r.min(avail_w),
                            y_top_pt: (ty - fp.top_from_text_pt).max(0.0),
                            y_bottom_pt: ty + table.total_height_pt + fp.bottom_from_text_pt,
                            wrap_mode: if is_side_wrap {
                                WrapMode::Square(WrapSide::BothSides)
                            } else {
                                WrapMode::TopAndBottom
                            },
                        });
                        let mut flt_ops = Vec::new();
                        let flt_h = emit_static_rows_slice(&mut flt_ops, &table.rows, tx, ty, None);
                        let mut flt_fns = Vec::new();
                        for r in &table.rows {
                            for &fid in &r.referenced_footnotes {
                                if !flt_fns.contains(&fid) {
                                    flt_fns.push(fid);
                                }
                                if !all_fns.contains(&fid) {
                                    all_fns.push(fid);
                                }
                            }
                        }
                        max_float_bottom_y =
                            max_float_bottom_y.max(ty + flt_h + fp.bottom_from_text_pt);
                        items.push(CellFlowItem {
                            y_pt: y,
                            height_pt: 0.0,
                            trailing_after_pt: 0.0,
                            ops: flt_ops,
                            unaligned_bg_ops: Vec::new(),
                            page_rel_bg_ops: Vec::new(),
                            page_rel_fg_ops: Vec::new(),
                            page_rel_min_bottom_pt: 0.0,
                            referenced_footnotes: flt_fns,
                            widow_group: None,
                            keep_lines_group: None,
                            keep_with_next: false,
                            has_revision: table.rows.iter().any(|r| r.has_change_bar),
                        });
                        continue;
                    }
                    nested_tbl_x_off = tx;
                    nested_float_bot_pad = fp.bottom_from_text_pt;
                    if matches!(fp.vert_anchor, AnchorRelV::Paragraph | AnchorRelV::Line) {
                        y = ty.max(y + gap);
                    } else if matches!(
                        fp.vert_anchor,
                        AnchorRelV::Page | AnchorRelV::Margin | AnchorRelV::TopMargin
                    ) && fp.tblp_y_pt.is_some_and(|py| py > 0.0)
                    {
                        y = ty;
                    } else {
                        y += gap;
                    }
                } else {
                    y += gap;
                }
                // Emit nested table rows as splittable `CellFlowItem`s (grouping only active
                // `vMerge` spans together) so outer cells containing multi-row nested tables can
                // break across page boundaries cleanly instead of leaving half-empty pages.
                let mut r_i = 0usize;
                let n_rows = table.rows.len();
                while r_i < n_rows {
                    let mut group_end = r_i + 1;
                    let mut scan = r_i;
                    while scan < group_end {
                        for cell in &table.rows[scan].cells {
                            if cell.v_merge == VMergeKind::Restart {
                                group_end = group_end.max(cell.v_merge_end_row.min(n_rows));
                            }
                        }
                        scan += 1;
                    }
                    let slice = &table.rows[r_i..group_end];
                    // If a single-row nested table without `cantSplit`, `vMerge`, or non-top
                    // alignment contains multiple flow items (e.g. boxed callouts or multi-column
                    // nested tables inside an outer layout cell), emit horizontal non-overlapping
                    // bands so the outer table cell can split cleanly across page boundaries.
                    let can_split_single_nested_row = slice.len() == 1
                        && !slice[0].is_header
                        && !slice[0].cant_split
                        && (slice[0].cell_spacing_pt == 0.0 || slice[0].cells.len() == 1)
                        && !slice[0].cells.is_empty()
                        && slice[0].cells.iter().all(|c| {
                            c.v_merge == VMergeKind::None
                                && c.text_direction == CellTextDirection::LrTb
                                && (c.v_align == CellVAlign::Top
                                    || (slice[0].cells.len() == 1
                                        && c.content_height_pt
                                            + c.margins.top_pt
                                            + c.margins.bottom_pt
                                            + c.collapsed_bdr_h_pt
                                            + 2.0 * slice[0].cell_spacing_pt
                                            >= slice[0].height_pt - 1.0))
                        })
                        && slice[0].cells.iter().any(|c| c.items.len() > 1);
                    if can_split_single_nested_row && slice[0].cells.len() == 1 {
                        let nrow = &slice[0];
                        let ncell = &nrow.cells[0];
                        let ncs = nrow.cell_spacing_pt;
                        let row_start_y = y;
                        let row_end_y = row_start_y + nrow.height_pt;
                        let cx = nested_tbl_x_off + ncell.x_offset_pt + ncs;
                        let cw = (ncell.width_pt - 2.0 * ncs).max(1.0);
                        let top_bdr_half = if ncs == 0.0 {
                            ncell.borders.top.map_or(0.0, |b| 0.5 * b.width_pt)
                        } else {
                            0.0
                        };
                        let top_pad = ncell.margins.top_pt + top_bdr_half;
                        let inner_x = cx + cell_eff_h_pad(ncell.margins.left_pt, ncell.borders.left, ncs);
                        let n_it = ncell.items.len();
                        let mut slice_y = row_start_y;
                        for (it_i, nit) in ncell.items.iter().enumerate() {
                            let is_first = it_i == 0;
                            let is_last = it_i + 1 == n_it;
                            let content_y = if is_first { slice_y + ncs + top_pad } else { slice_y };
                            let next_slice_y = if is_last {
                                row_end_y.max(content_y + nit.height_pt + ncs)
                            } else {
                                let delta = (ncell.items[it_i + 1].y_pt - nit.y_pt).max(nit.height_pt);
                                (content_y + delta).min(row_end_y)
                            };
                            let slice_h = (next_slice_y - slice_y).max(0.5);
                            let box_y = if is_first { slice_y + ncs } else { slice_y };
                            let box_h = (slice_h
                                - if is_first { ncs } else { 0.0 }
                                - if is_last { ncs } else { 0.0 })
                                .max(0.5);
                            let mut s_ops = Vec::new();
                            if let Some(bg) = ncell.bg_color {
                                s_ops.push(DrawCmd::FillRect {
                                    x: cx,
                                    y: box_y,
                                    w: cw,
                                    h: box_h,
                                    color: bg,
                                });
                            }
                            let dy = content_y - nit.y_pt;
                            for cmd in translate_cmds(&nit.unaligned_bg_ops, inner_x, dy) {
                                s_ops.push(cmd);
                            }
                            for cmd in translate_cmds(&nit.ops, inner_x, dy) {
                                s_ops.push(cmd);
                            }
                            stroke_cell_box(
                                &mut s_ops,
                                cx,
                                box_y,
                                cw,
                                box_h,
                                if is_first { ncell.borders.top } else { None },
                                if is_last { ncell.borders.bottom } else { None },
                                ncell.borders.left,
                                ncell.borders.right,
                            );
                            for &fid in &nit.referenced_footnotes {
                                if !all_fns.contains(&fid) {
                                    all_fns.push(fid);
                                }
                            }
                            items.push(CellFlowItem {
                                y_pt: slice_y,
                                height_pt: slice_h,
                                trailing_after_pt: 0.0,
                                ops: s_ops,
                                unaligned_bg_ops: Vec::new(),
                                page_rel_bg_ops: translate_cmds(&nit.page_rel_bg_ops, inner_x, top_pad),
                                page_rel_fg_ops: translate_cmds(&nit.page_rel_fg_ops, inner_x, top_pad),
                                page_rel_min_bottom_pt: nit.page_rel_min_bottom_pt,
                                referenced_footnotes: nit.referenced_footnotes.clone(),
                                widow_group: nit.widow_group.map(|(p, l, t)| {
                                    (((idx as u32) << 16) ^ ((r_i as u32) << 8) ^ p.wrapping_add(1), l, t)
                                }),
                                keep_lines_group: nit.keep_lines_group.map(|p| {
                                    ((idx as u32) << 16) ^ ((r_i as u32) << 8) ^ p.wrapping_add(1)
                                }),
                                keep_with_next: nit.keep_with_next,
                                has_revision: nit.has_revision || nrow.has_row_level_change_bar,
                            });
                            slice_y = next_slice_y;
                        }
                        y = slice_y.max(row_end_y);
                        r_i = group_end;
                        continue;
                    }
                    if can_split_single_nested_row && slice[0].cells.len() > 1 {
                        let nrow = &slice[0];
                        let row_h = nrow.height_pt.max(0.5);
                        let top_pads: Vec<f64> = nrow
                            .cells
                            .iter()
                            .map(|c| c.margins.top_pt + c.borders.top.map_or(0.0, |b| 0.5 * b.width_pt))
                            .collect();
                        let mut intervals: Vec<(f64, f64)> = Vec::new();
                        for (ci, ncell) in nrow.cells.iter().enumerate() {
                            let tp = top_pads[ci];
                            for nit in &ncell.items {
                                let s = (tp + nit.y_pt).clamp(0.0, row_h);
                                let e = (tp + nit.y_pt + nit.height_pt).clamp(s, row_h);
                                if e > s + 0.05 {
                                    intervals.push((s, e));
                                }
                            }
                        }
                        intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
                        let mut merged: Vec<(f64, f64)> = Vec::new();
                        for (s, e) in intervals {
                            if let Some(last) = merged.last_mut() {
                                if s < last.1 - 0.5 {
                                    if e > last.1 {
                                        last.1 = e;
                                    }
                                    continue;
                                }
                            }
                            merged.push((s, e));
                        }
                        if merged.len() > 1 {
                            let row_start_y = y;
                            let n_bands = merged.len();
                            let mut band_bounds: Vec<(f64, f64)> = Vec::with_capacity(n_bands);
                            for (bi, &(_, be)) in merged.iter().enumerate() {
                                let b_top = if bi == 0 { 0.0 } else { band_bounds[bi - 1].1 };
                                let b_bot = if bi + 1 == n_bands {
                                    row_h
                                } else {
                                    let next_s = merged[bi + 1].0;
                                    be.min(next_s).max(b_top + 0.5)
                                };
                                band_bounds.push((b_top, b_bot));
                            }
                            let mut emitted_flags: Vec<Vec<bool>> = nrow
                                .cells
                                .iter()
                                .map(|c| vec![false; c.items.len()])
                                .collect();
                            for (bi, &(b_top, b_bot)) in band_bounds.iter().enumerate() {
                                let is_first = bi == 0;
                                let is_last = bi + 1 == n_bands;
                                let slice_y = row_start_y + b_top;
                                let slice_h = (b_bot - b_top).max(0.5);
                                let mut s_ops = Vec::new();
                                let mut s_fns = Vec::new();
                                for (ci, ncell) in nrow.cells.iter().enumerate() {
                                    let cx = table.table_x_offset + ncell.x_offset_pt;
                                    let cw = ncell.width_pt.max(1.0);
                                    if let Some(bg) = ncell.bg_color {
                                        s_ops.push(DrawCmd::FillRect {
                                            x: cx,
                                            y: slice_y,
                                            w: cw,
                                            h: slice_h,
                                            color: bg,
                                        });
                                    }
                                    let tp = top_pads[ci];
                                    let inner_x = cx + cell_eff_h_pad(ncell.margins.left_pt, ncell.borders.left, 0.0);
                                    for (it_i, nit) in ncell.items.iter().enumerate() {
                                        if emitted_flags[ci][it_i] {
                                            continue;
                                        }
                                        let item_rel_y = tp + nit.y_pt;
                                        if is_last || item_rel_y < b_bot - 0.25 {
                                            emitted_flags[ci][it_i] = true;
                                            let dy = row_start_y + tp;
                                            for cmd in translate_cmds(&nit.unaligned_bg_ops, inner_x, dy) {
                                                s_ops.push(cmd);
                                            }
                                            for cmd in translate_cmds(&nit.ops, inner_x, dy) {
                                                s_ops.push(cmd);
                                            }
                                            for &fid in &nit.referenced_footnotes {
                                                if !s_fns.contains(&fid) {
                                                    s_fns.push(fid);
                                                }
                                                if !all_fns.contains(&fid) {
                                                    all_fns.push(fid);
                                                }
                                            }
                                        }
                                    }
                                }
                                for ncell in &nrow.cells {
                                    let cx = table.table_x_offset + ncell.x_offset_pt;
                                    let cw = ncell.width_pt.max(1.0);
                                    stroke_cell_box(
                                        &mut s_ops,
                                        cx,
                                        slice_y,
                                        cw,
                                        slice_h,
                                        if is_first { ncell.borders.top } else { None },
                                        if is_last { ncell.borders.bottom } else { None },
                                        ncell.borders.left,
                                        ncell.borders.right,
                                    );
                                }
                                items.push(CellFlowItem {
                                    y_pt: slice_y,
                                    height_pt: slice_h,
                                    trailing_after_pt: 0.0,
                                    ops: s_ops,
                                    unaligned_bg_ops: Vec::new(),
                                    page_rel_bg_ops: Vec::new(),
                                    page_rel_fg_ops: Vec::new(),
                                    page_rel_min_bottom_pt: 0.0,
                                    referenced_footnotes: s_fns,
                                    widow_group: None,
                                    keep_lines_group: None,
                                    keep_with_next: false,
                                    has_revision: nrow.has_change_bar,
                                });
                            }
                            y = row_start_y + row_h;
                            r_i = group_end;
                            continue;
                        }
                    }
                    let mut group_ops = Vec::new();
                    let group_h = emit_static_rows_slice(
                        &mut group_ops,
                        slice,
                        nested_tbl_x_off,
                        y,
                        None,
                    );
                    let mut group_fns = Vec::new();
                    for r in slice {
                        for &fid in &r.referenced_footnotes {
                            if !group_fns.contains(&fid) {
                                group_fns.push(fid);
                            }
                            if !all_fns.contains(&fid) {
                                all_fns.push(fid);
                            }
                        }
                    }
                    items.push(CellFlowItem {
                        y_pt: y,
                        height_pt: group_h,
                        trailing_after_pt: 0.0,
                        ops: group_ops,
                        unaligned_bg_ops: Vec::new(),
                        page_rel_bg_ops: Vec::new(),
                        page_rel_fg_ops: Vec::new(),
                        page_rel_min_bottom_pt: 0.0,
                        referenced_footnotes: group_fns,
                        widow_group: None,
                        keep_lines_group: None,
                        keep_with_next: false,
                        has_revision: slice.iter().any(|r| r.has_change_bar),
                    });
                    y += group_h;
                    r_i = group_end;
                }
                y += nested_float_bot_pad;
                prev_meta = Some(meta.clone());
            }
        }
    }

    if let Some(pm) = prev_meta {
        let next_diff_style = pm.contextual_spacing
            && !pm.after_auto
            && pm.space_after_pt > 0.0
            && next_para_style.is_some_and(|(ns, is_from_body)| {
                (!is_from_body || pm.num_id.is_none()) && ns != pm.style_id.as_deref()
            });
        // ECMA-376 §17.3.1.9: style-level contextualSpacing suppresses trailing `space_after`
        // at a cell boundary for non-list paragraphs when the adjacent row/body continues with
        // the same style, whereas numbered/bulleted list paragraphs (`ListParagraph`) keep their
        // trailing spacing at the end of a cell.
        let suppress_cs_after = pm.direct_contextual_spacing
            || (pm.contextual_spacing && pm.num_id.is_none() && !next_diff_style);
        if (!pm.after_auto || settings.dont_use_html_autospacing)
            && !suppress_cs_after
            && pm.space_after_pt > 0.0
        {
            y += pm.space_after_pt;
        }
    }
    if max_float_bottom_y > y {
        y = max_float_bottom_y;
    }

    (items, y, all_fns)
}

#[derive(Clone)]
struct ActiveVMerge<'a> {
    cell: &'a PreparedTableCell,
    cell_spacing_pt: f64,
    segment_start_y: f64,
    segment_accum_h: f64,
    item_cursor: usize,
    is_first_segment: bool,
    rotated_emitted: bool,
    end_row: usize,
}

#[allow(clippy::too_many_arguments)]
fn paginate_table_block<F>(
    table: &PreparedTable,
    next_block_min_h: f64,
    allow_opening_header_only: bool,
    mirror_margins: bool,
    sec: &SectionIR,
    sec_idx: usize,
    cols: &[(f64, f64)],
    col_region: &mut ColumnRegionState,
    pages: &mut Vec<LaidOutPage>,
    bindings: &mut Vec<PageFurnitureBinding>,
    fn_state: &mut PageFootnotesState,
    fn_w_key: i64,
    footnote_render_cache: &FootnoteCache,
    cur_col_idx: &mut usize,
    cur_y: &mut f64,
    body_top_y: &mut f64,
    body_bottom_y: &mut f64,
    at_col_top: &mut bool,
    prev_meta: &mut Option<BlockSpacingMeta>,
    is_first_page_of_sec: &mut bool,
    logical_page_counter: &mut usize,
    start_new_page: &F,
) where
    F: Fn(
        &mut Vec<LaidOutPage>,
        &mut Vec<PageFurnitureBinding>,
        &SectionIR,
        usize,
        bool,
        &mut usize,
    ) -> (f64, f64),
{
    let rows = &table.rows;
    if rows.is_empty() {
        return;
    }

    let current_table_x = |bindings: &[PageFurnitureBinding], col_idx: usize| -> f64 {
        let cur_cols = compute_section_columns(
            sec,
            bindings.last().unwrap().margin_left_pt,
            bindings.last().unwrap().margin_right_pt,
        );
        let (col_x, _) = cur_cols[col_idx.min(cur_cols.len() - 1)];
        col_x + table.table_x_offset
    };

    let advance_col_or_page = |pages: &mut Vec<LaidOutPage>,
                               bindings: &mut Vec<PageFurnitureBinding>,
                               fn_st: &mut PageFootnotesState,
                               col_reg: &mut ColumnRegionState,
                               col_idx: &mut usize,
                               y_ref: &mut f64,
                               bt_ref: &mut f64,
                               bb_ref: &mut f64,
                               top_ref: &mut bool,
                               pm_ref: &mut Option<BlockSpacingMeta>,
                               first_flag: &mut bool,
                               log_cnt: &mut usize| {
        if !*top_ref {
            col_reg.record_y(*col_idx, *y_ref);
        }
        if *col_idx + 1 < cols.len() {
            *col_idx += 1;
            *y_ref = col_reg.top_y;
            *top_ref = true;
            *pm_ref = None;
        } else {
            if let (Some(pg), Some(bind)) = (pages.last_mut(), bindings.last_mut()) {
                bind.content_bottom_y = bind.content_bottom_y.max(col_reg.max_y);
                col_reg.emit_separators_if_needed(pg, sec, bind);
            }
            fn_st.flush(pages, bindings, *bb_ref);
            let is_first = *first_flag;
            *first_flag = false;
            let (bt, bb) = start_new_page(pages, bindings, sec, sec_idx, is_first, log_cnt);
            fn_st.sync_page_layout(bindings.last());
            *bt_ref = bt;
            *bb_ref = bb;
            *col_idx = 0;
            *y_ref = bt;
            *top_ref = true;
            *pm_ref = None;
            col_reg.sec_page_idx += 1;
            col_reg.top_y = bt;
            col_reg.max_y = bt;
            col_reg.max_y_with_after = bt;
            col_reg.used_cols = 0;
        }
    };

    let raw_header_prefix_count = rows.iter().take_while(|r| r.is_header).count();
    let header_prefix_count = if raw_header_prefix_count >= rows.len() {
        0
    } else {
        raw_header_prefix_count
    };
    let header_total_h: f64 = rows[..header_prefix_count].iter().map(|r| r.height_pt).sum();
    // ECMA-376 §17.4.57: text-anchored floating tables (`<w:tblpPr w:vertAnchor="text"/>`)
    // reserve `bottomFromText` clearance above the bottom page margin when splitting across pages.
    let float_bottom_pad_pt = table
        .floating
        .as_ref()
        .filter(|fp| matches!(fp.vert_anchor, AnchorRelV::Paragraph | AnchorRelV::Line))
        .map_or(0.0, |fp| fp.bottom_from_text_pt.max(0.0));

    // Charge the top edge before deciding whether the opening rows fit.
    let table_top_ext = if table.cell_spacing_pt > 0.0 {
        table.cell_spacing_pt
    } else {
        rows[0]
            .cells
            .iter()
            .filter_map(|c| c.borders.top.map(|b| b.width_pt))
            .fold(0.0f64, f64::max)
            * 0.5
    };

    // If leading `tblHeader` + first data row cannot start on the remaining space (and the first
    // data row cannot even open a single slice), advance before drawing the header.
    if !*at_col_top {
        let col_bot = col_region.effective_col_bottom_y(
            *cur_col_idx,
            cols.len(),
            *body_bottom_y - float_bottom_pad_pt,
        );
        let eff_bottom_y = col_region.effective_col_bottom_y(
            *cur_col_idx,
            cols.len(),
            *body_bottom_y - fn_state.reserved_h - float_bottom_pad_pt,
        );
        let avail_h = eff_bottom_y - *cur_y;
        let full_col_h = (col_bot - col_region.top_y).max(48.0);
        let min_open_h = if header_prefix_count > 0 && rows.len() > header_prefix_count {
            // A repeated header and the mandatory part of its first data row
            // share one footnote area, including the separator only once.
            let mut refs: Vec<i64> = rows[..header_prefix_count]
                .iter()
                .flat_map(|r| r.referenced_footnotes.iter().copied())
                .collect();
            let mut opening = table_top_ext + header_total_h;
            if !allow_opening_header_only {
                opening += first_data_height(&rows[header_prefix_count], &mut refs);
            }
            opening + fn_state.measure_new_delta(&refs, fn_w_key, footnote_render_cache)
        } else if rows.len() == 1 && rows[0].keep_with_next && next_block_min_h > 0.5 {
            rows[0].height_pt + next_block_min_h
        } else {
            let r0 = &rows[0];
            if r0.cant_split || r0.is_header {
                r0.height_pt
            } else {
                min_row_opening_height(r0)
            }
        };
        let all_rows_header_overflow = raw_header_prefix_count >= rows.len()
            && rows.len() >= 2
            && table.total_height_pt > avail_h + 0.25;
        if (min_open_h > avail_h + 0.25 && min_open_h <= full_col_h) || all_rows_header_overflow {
            advance_col_or_page(
                pages,
                bindings,
                fn_state,
                col_region,
                cur_col_idx,
                cur_y,
                body_top_y,
                body_bottom_y,
                at_col_top,
                prev_meta,
                is_first_page_of_sec,
                logical_page_counter,
            );
        }
    }

    let mut active_vmerges: Vec<ActiveVMerge<'_>> = Vec::new();
    if table_top_ext > 0.0 {
        *cur_y += table_top_ext;
    }

    for (r_idx, row) in rows.iter().enumerate() {
        let mut cell_item_cursor = vec![0usize; row.cells.len()];
        let mut rem_min_height = row.min_height_floor_pt;
        let mut is_continuation = false;

        loop {
            let col_bot = col_region.effective_col_bottom_y(
                *cur_col_idx,
                cols.len(),
                *body_bottom_y - float_bottom_pad_pt,
            );
            let eff_bottom_y = col_region.effective_col_bottom_y(
                *cur_col_idx,
                cols.len(),
                *body_bottom_y - fn_state.reserved_h - float_bottom_pad_pt,
            );
            let avail_h = (eff_bottom_y - *cur_y).max(0.0);
            let full_col_h = (col_bot - col_region.top_y).max(48.0);
            let page_full_h = (*body_bottom_y - float_bottom_pad_pt - *body_top_y).max(full_col_h);
            let at_real_page_top = *cur_y <= *body_top_y + table_top_ext + header_total_h + 0.5;

            let (mut rem_row_h, rem_fns) = if !is_continuation {
                (row.height_pt, row.referenced_footnotes.clone())
            } else {
                compute_remaining_row_height_and_fns(row, &cell_item_cursor, rem_min_height)
            };
            // When a split `vMerge` cell finishes on this row after a page break, MS Word keeps
            // top/bottom cell padding on the continued page slice and expands the closing row so
            // the remaining merged text fits without clipping.
            for avm in &active_vmerges {
                if !avm.is_first_segment
                    && avm.end_row <= r_idx + 1
                    && avm.cell.text_direction == CellTextDirection::LrTb
                    && avm.item_cursor < avm.cell.items.len()
                {
                    let first = &avm.cell.items[avm.item_cursor];
                    let last = avm.cell.items.last().unwrap();
                    let inner_h = (last.y_pt + last.height_pt - first.y_pt).max(first.height_pt);
                    let need_seg_h = inner_h
                        + avm.cell.margins.top_pt
                        + avm.cell.margins.bottom_pt
                        + 2.0 * avm.cell_spacing_pt;
                    let extra_h = (need_seg_h - avm.segment_accum_h).max(0.0);
                    rem_row_h = rem_row_h.max(extra_h);
                }
            }
            let rem_fn_delta = fn_state.measure_new_delta(&rem_fns, fn_w_key, footnote_render_cache);

            // ECMA-376 §17.3.1.14: when `<w:keepNext/>` chains consecutive table rows together,
            // move the whole chain to a fresh page/column if it overflows here while fitting fresh.
            let at_fresh_table_top_pre = *at_col_top
                || (*cur_y <= *body_top_y + header_total_h + 0.5 && active_vmerges.is_empty());
            if !is_continuation
                && !at_fresh_table_top_pre
                && row.keep_with_next
                && (r_idx + 1 < rows.len() || next_block_min_h > 0.5)
            {
                let mut chain_h = row.height_pt;
                let mut k = r_idx + 1;
                let mut chain_reaches_end = k >= rows.len();
                while k < rows.len() {
                    if rows[k].keep_with_next && k + 1 < rows.len() {
                        chain_h += rows[k].height_pt;
                        k += 1;
                    } else if rows[k].keep_with_next && k + 1 == rows.len() && next_block_min_h > 0.5 {
                        chain_h += rows[k].height_pt;
                        chain_reaches_end = true;
                        break;
                    } else {
                        chain_h += if rows[k].cant_split {
                            rows[k].height_pt
                        } else {
                            min_row_opening_height(&rows[k])
                        };
                        break;
                    }
                }
                if chain_reaches_end && next_block_min_h > 0.5 {
                    chain_h += next_block_min_h;
                }
                let fresh_avail = (full_col_h - if r_idx >= header_prefix_count { header_total_h } else { 0.0 }).max(24.0);
                // If the previous row on this same page already had `keep_with_next` (meaning the
                // chain started earlier on this page and exceeded a full page height), do not
                // artificially break the active `keep_with_next` bond by pushing the remaining
                // suffix to the next page while the current row itself still fits.
                let prev_row_kept_into_here = r_idx > header_prefix_count
                    && rows[r_idx - 1].keep_with_next;
                // Even if the full `keepNext` chain exceeds a single page, keep the current
                // row intact on a fresh page when it overflows here and fits whole on a new page.
                let move_chain_or_row = (!prev_row_kept_into_here
                    && chain_h + rem_fn_delta > avail_h + 0.25
                    && chain_h <= fresh_avail + 0.25)
                    || (row.height_pt + rem_fn_delta > avail_h + 0.25
                        && row.height_pt <= fresh_avail + 0.25);
                if move_chain_or_row {
                    let table_x = current_table_x(bindings, *cur_col_idx);
                    flush_active_vmerges_at_page_break(
                        &mut pages.last_mut().unwrap().ops,
                        &mut active_vmerges,
                        table,
                        table_x,
                        fn_state,
                        fn_w_key,
                        footnote_render_cache,
                    );
                    advance_col_or_page(
                        pages,
                        bindings,
                        fn_state,
                        col_region,
                        cur_col_idx,
                        cur_y,
                        body_top_y,
                        body_bottom_y,
                        at_col_top,
                        prev_meta,
                        is_first_page_of_sec,
                        logical_page_counter,
                    );
                    if r_idx >= header_prefix_count && header_prefix_count > 0 {
                        if table_top_ext > 0.0 {
                            *cur_y += table_top_ext;
                        }
                        let new_tx = current_table_x(bindings, *cur_col_idx);
                        let hdr_bar_x = Some(change_bar_x_for_binding(
                            sec,
                            bindings.last(),
                            mirror_margins,
                        ));
                        let hdr_h = emit_static_rows_slice(
                            &mut pages.last_mut().unwrap().ops,
                            &rows[..header_prefix_count],
                            new_tx,
                            *cur_y,
                            hdr_bar_x,
                        );
                        *cur_y += hdr_h;
                    }
                    for avm in &mut active_vmerges {
                        avm.segment_start_y = *cur_y;
                    }
                    continue;
                }
            }

            // Case 1: The whole remaining row fits on the current page/column.
            if rem_row_h + rem_fn_delta <= avail_h + 0.25 {
                let table_x = current_table_x(bindings, *cur_col_idx);
                let row_top_y = *cur_y;

                // Register new `vMerge=Restart` cells when this row first starts.
                if !is_continuation {
                    for cell in &row.cells {
                        if cell.v_merge == VMergeKind::Restart {
                            active_vmerges.push(ActiveVMerge {
                                cell,
                                cell_spacing_pt: row.cell_spacing_pt,
                                segment_start_y: row_top_y,
                                segment_accum_h: 0.0,
                                item_cursor: 0,
                                is_first_segment: true,
                                rotated_emitted: false,
                                end_row: cell.v_merge_end_row,
                            });
                        }
                    }
                }

                // Emit all `VMergeKind::None` cells of this row (remaining items).
                let top_break_bdr = table.tbl_borders.top.or(table.inside_h);
                let row_bar_x = Some(change_bar_x_for_binding(
                    sec,
                    bindings.last(),
                    mirror_margins,
                ));
                emit_regular_row_cells(
                    &mut pages.last_mut().unwrap().ops,
                    row,
                    &cell_item_cursor,
                    None,
                    table_x,
                    row_top_y,
                    rem_row_h,
                    is_continuation,
                    false,
                    top_break_bdr,
                    None,
                    row_bar_x,
                );
                fn_state.commit_new(&rem_fns, fn_w_key, footnote_render_cache);

                *cur_y += rem_row_h;
                *at_col_top = false;
                *is_first_page_of_sec = false;
                if let Some(bind) = bindings.last_mut() {
                    bind.content_bottom_y = bind.content_bottom_y.max(*cur_y);
                }

                // Advance all active `vMerge` segments across this row and flush those ending here.
                for avm in &mut active_vmerges {
                    avm.segment_accum_h += rem_row_h;
                }
                let page_ops = &mut pages.last_mut().unwrap().ops;
                let mut i = 0;
                while i < active_vmerges.len() {
                    if active_vmerges[i].end_row <= r_idx + 1 {
                        let avm = active_vmerges.remove(i);
                        flush_vmerge_segment(
                            page_ops,
                            &avm,
                            table,
                            table_x,
                            true,
                            fn_state,
                            fn_w_key,
                            footnote_render_cache,
                        );
                    } else {
                        i += 1;
                    }
                }
                break;
            }

            // Case 2: Remaining row does NOT fit. Decide whether to move whole row to next page
            // or split the row across the page boundary.
            // Note: in a continuous section starting mid-page (`col_region.top_y > *body_top_y`),
            // `*at_col_top` is true at the section start even though a fresh page has `page_full_h`.
            let at_fresh_table_top = at_real_page_top && (*at_col_top || active_vmerges.is_empty());
            let min_slice_need = min_row_slice_height(
                row,
                &cell_item_cursor,
                is_continuation,
                fn_state,
                fn_w_key,
                footnote_render_cache,
            );
            let row_has_visible_content = row.cells.iter().any(|c| {
                c.v_merge == VMergeKind::None
                    && c.items.iter().any(|it| !it.ops.is_empty())
            });
            let single_line_row = !is_continuation
                && row.cells.iter().all(|c| {
                    c.v_merge != VMergeKind::None || c.items.len() <= 1
                })
                && row_has_visible_content;
            let has_closing_vmerge_overflow = active_vmerges.iter().any(|avm| {
                avm.end_row <= r_idx + 1
                    && avm.cell.text_direction == CellTextDirection::LrTb
                    && avm.item_cursor < avm.cell.items.len()
            });
            let cannot_split_here = row.is_header
                || (!has_closing_vmerge_overflow && single_line_row && rem_row_h <= page_full_h)
                || (!is_continuation && row.cant_split && rem_row_h <= page_full_h)
                || (!is_continuation
                    && matches!(row.height_rule, RowHeightRule::Exact(_))
                    && rem_row_h <= page_full_h)
                || (!is_continuation
                    && !has_closing_vmerge_overflow
                    && row_has_visible_content
                    && matches!(
                        row.height_rule,
                        RowHeightRule::AtLeast(min_h)
                            if min_h > avail_h + 0.25 && min_h <= page_full_h * 0.5
                    )
                    && rem_row_h <= page_full_h)
                || (!at_fresh_table_top && min_slice_need > avail_h + 0.25);

            if cannot_split_here && !at_fresh_table_top {
                // Flush active `vMerge` spans on the outgoing page before advancing.
                let table_x = current_table_x(bindings, *cur_col_idx);
                flush_active_vmerges_at_page_break(
                    &mut pages.last_mut().unwrap().ops,
                    &mut active_vmerges,
                    table,
                    table_x,
                    fn_state,
                    fn_w_key,
                    footnote_render_cache,
                );

                advance_col_or_page(
                    pages,
                    bindings,
                    fn_state,
                    col_region,
                    cur_col_idx,
                    cur_y,
                    body_top_y,
                    body_bottom_y,
                    at_col_top,
                    prev_meta,
                    is_first_page_of_sec,
                    logical_page_counter,
                );

                // Repeat leading `<w:tblHeader/>` rows at the top of the new page.
                if r_idx >= header_prefix_count && header_prefix_count > 0 {
                    if table_top_ext > 0.0 {
                        *cur_y += table_top_ext;
                    }
                    let new_tx = current_table_x(bindings, *cur_col_idx);
                    let hdr_bar_x = Some(change_bar_x_for_binding(
                        sec,
                        bindings.last(),
                        mirror_margins,
                    ));
                    let hdr_h = emit_static_rows_slice(
                        &mut pages.last_mut().unwrap().ops,
                        &rows[..header_prefix_count],
                        new_tx,
                        *cur_y,
                        hdr_bar_x,
                    );
                    *cur_y += hdr_h;
                }
                for avm in &mut active_vmerges {
                    avm.segment_start_y = *cur_y;
                }
                continue;
            }

            // Case 3: Split this tall row across the page boundary.
            let table_x = current_table_x(bindings, *cur_col_idx);
            let row_top_y = *cur_y;

            if !is_continuation {
                for cell in &row.cells {
                    if cell.v_merge == VMergeKind::Restart {
                        active_vmerges.push(ActiveVMerge {
                            cell,
                            cell_spacing_pt: row.cell_spacing_pt,
                            segment_start_y: row_top_y,
                            segment_accum_h: 0.0,
                            item_cursor: 0,
                            is_first_segment: true,
                            rotated_emitted: false,
                            end_row: cell.v_merge_end_row,
                        });
                    }
                }
            }

            // Determine how many `CellFlowItem`s fit in each regular cell within `avail_h`.
            let fit_slice = |body_limit| {
                compute_row_split_slice(
                    row,
                    &cell_item_cursor,
                    is_continuation,
                    avail_h,
                    body_limit,
                    at_fresh_table_top,
                    rem_min_height,
                    fn_state,
                    fn_w_key,
                    footnote_render_cache,
                )
            };
            let (mut end_cursors, mut slice_h, mut slice_fns) = fit_slice(avail_h);
            let mut note_h = fn_state.measure_new_delta(&slice_fns, fn_w_key, footnote_render_cache);
            // Starting the footnote area in a later cell also displaces earlier
            // columns. Refit a top-aligned slice once against the new separator.
            // Other alignments depend on the final row height, and an existing
            // note area already has a separator in the page budget.
            if note_h > 0.0
                && slice_h + note_h > avail_h + 0.05
                && fn_state.entries.is_empty()
                && row.cells.iter().all(|cell| cell.v_align == CellVAlign::Top)
            {
                (end_cursors, slice_h, slice_fns) = fit_slice((avail_h - note_h).max(0.0));
                note_h = fn_state.measure_new_delta(&slice_fns, fn_w_key, footnote_render_cache);
            }

            // Guard: if nothing fitted — or if starting a row that fits cleanly on a fresh page
            // failed to place any legal opening slice in at least one non-empty cell (e.g. a
            // 2-line widow-controlled paragraph inside one cell) — push the whole row to next page.
            let any_progressed = end_cursors
                .iter()
                .zip(cell_item_cursor.iter())
                .any(|(&e, &c)| e > c);
            let block_tall_multicolumn =
                row.cells.len() <= 1 || rem_row_h <= full_col_h * 0.55;
            let max_cell_h = row
                .cells
                .iter()
                .filter(|c| c.v_merge == VMergeKind::None)
                .map(|c| c.content_height_pt)
                .fold(0.0f64, f64::max);
            let mut active_open_cells = 0usize;
            let mut blocked_open_cells = 0usize;
            let mut tallest_blocked = false;
            for (ci, c) in row.cells.iter().enumerate() {
                if c.v_merge == VMergeKind::None && cell_item_cursor[ci] < c.items.len() {
                    active_open_cells += 1;
                    if end_cursors[ci] == cell_item_cursor[ci]
                        && (c.items[cell_item_cursor[ci]].widow_group.is_some()
                            || c.items[cell_item_cursor[ci]].keep_lines_group.is_some()
                            || c.items[cell_item_cursor[ci]].keep_with_next)
                    {
                        blocked_open_cells += 1;
                        if c.content_height_pt >= max_cell_h - 1.0 {
                            tallest_blocked = true;
                        }
                    }
                }
            }
            let blocked_opening_cell = !is_continuation
                && block_tall_multicolumn
                && rem_row_h <= full_col_h
                && blocked_open_cells > 0
                && (row.cells.len() <= 3
                    || tallest_blocked
                    || blocked_open_cells * 2 >= active_open_cells);
            let blocked_by_min_height = !is_continuation
                && !has_closing_vmerge_overflow
                && rem_min_height > avail_h + 0.05
                && rem_min_height <= full_col_h;
            let blocked_short_label_cell = !is_continuation
                && rem_min_height >= 24.0
                && row.cells.len() >= 2
                && rem_row_h <= full_col_h
                && row.cells.first().is_some_and(|c0| {
                    if c0.v_merge != VMergeKind::None || c0.items.len() != 2 {
                        return false;
                    }
                    let top_bdr_half = if row.cell_spacing_pt == 0.0 {
                        0.5 * c0.borders.top.map_or(0.0, |b| b.width_pt)
                    } else {
                        0.0
                    };
                    let bot_bdr_half = if row.cell_spacing_pt == 0.0 {
                        0.5 * c0.borders.bottom.map_or(0.0, |b| b.width_pt)
                    } else {
                        0.0
                    };
                    let full_c0_h = c0.margins.top_pt
                        + top_bdr_half
                        + c0.content_height_pt
                        + c0.margins.bottom_pt
                        + bot_bdr_half
                        + 2.0 * row.cell_spacing_pt;
                    full_c0_h <= 72.0
                        && full_c0_h > avail_h + 0.05
                        && end_cursors[0] < c0.items.len()
                });
            let any_visible_opening_blocked = !is_continuation
                && rem_row_h <= full_col_h
                && row.cells.iter().enumerate().any(|(ci, c)| {
                    c.v_merge == VMergeKind::None
                        && cell_item_cursor[ci] < c.items.len()
                        && end_cursors[ci] == cell_item_cursor[ci]
                        && !c.items[cell_item_cursor[ci]].ops.is_empty()
                });
            if ((!any_progressed && slice_h < 1.0)
                || blocked_opening_cell
                || blocked_by_min_height
                || blocked_short_label_cell
                || any_visible_opening_blocked)
                && !at_fresh_table_top
            {
                // Undo freshly added Restart vMerges from this row if not yet emitted.
                if !is_continuation {
                    active_vmerges.retain(|a| !(a.is_first_segment && a.segment_accum_h <= 0.0));
                }
                flush_active_vmerges_at_page_break(
                    &mut pages.last_mut().unwrap().ops,
                    &mut active_vmerges,
                    table,
                    table_x,
                    fn_state,
                    fn_w_key,
                    footnote_render_cache,
                );
                advance_col_or_page(
                    pages,
                    bindings,
                    fn_state,
                    col_region,
                    cur_col_idx,
                    cur_y,
                    body_top_y,
                    body_bottom_y,
                    at_col_top,
                    prev_meta,
                    is_first_page_of_sec,
                    logical_page_counter,
                );
                if r_idx >= header_prefix_count && header_prefix_count > 0 {
                    if table_top_ext > 0.0 {
                        *cur_y += table_top_ext;
                    }
                    let new_tx = current_table_x(bindings, *cur_col_idx);
                    let hdr_bar_x = Some(change_bar_x_for_binding(
                        sec,
                        bindings.last(),
                        mirror_margins,
                    ));
                    let hdr_h = emit_static_rows_slice(
                        &mut pages.last_mut().unwrap().ops,
                        &rows[..header_prefix_count],
                        new_tx,
                        *cur_y,
                        hdr_bar_x,
                    );
                    *cur_y += hdr_h;
                }
                for avm in &mut active_vmerges {
                    avm.segment_start_y = *cur_y;
                }
                continue;
            }

            let body_room = (avail_h - note_h).max(0.0);
            if has_closing_vmerge_overflow && body_room > slice_h {
                // When a tall `vMerge` cell closes on this split row and continues onto the next
                // page, extend this page's slice to the bottom margin so the merged column fills
                // the outgoing page instead of leaving unused whitespace above the break.
                slice_h = body_room;
            } else if slice_h < 1.0 {
                slice_h = body_room.max(12.0);
            }

            let top_break_bdr = table.tbl_borders.top.or(table.inside_h);
            let bot_break_bdr = table.tbl_borders.bottom.or(table.inside_h);
            let row_bar_x = Some(change_bar_x_for_binding(
                sec,
                bindings.last(),
                mirror_margins,
            ));
            emit_regular_row_cells(
                &mut pages.last_mut().unwrap().ops,
                row,
                &cell_item_cursor,
                Some(&end_cursors),
                table_x,
                row_top_y,
                slice_h,
                is_continuation,
                true,
                top_break_bdr,
                bot_break_bdr,
                row_bar_x,
            );
            fn_state.commit_new(&slice_fns, fn_w_key, footnote_render_cache);

            *cur_y += slice_h;
            *at_col_top = false;
            *is_first_page_of_sec = false;
            if let Some(bind) = bindings.last_mut() {
                bind.content_bottom_y = bind.content_bottom_y.max(*cur_y);
            }
            cell_item_cursor = end_cursors;
            is_continuation = true;

            for avm in &mut active_vmerges {
                avm.segment_accum_h += slice_h;
            }

            // Check whether all cells of this row are now completely drained (can happen if
            // `at_fresh_table_top` forced the final oversized item onto this page).
            let any_items_left = row.cells.iter().enumerate().any(|(ci, c)| {
                c.v_merge == VMergeKind::None && cell_item_cursor[ci] < c.items.len()
            });
            // ECMA-376 §17.4.81: in MS Word, when a top- or center-aligned non-vMerge split row
            // carrying `<w:trHeight w:hRule="atLeast"/>` continues onto the next page, the
            // trailing continuation fragment still enforces the row's `trHeight` floor (bottom-
            // aligned rows, exact-height rows, vMerge-start rows, or rows taller than a full
            // column subtract already-laid-out slice height).
            let has_bottom_aligned = row.cells.iter().any(|c| c.v_align == CellVAlign::Bottom);
            let has_vmerge_restart = row.cells.iter().any(|c| c.v_merge == VMergeKind::Restart);
            if !any_items_left
                || has_bottom_aligned
                || !matches!(row.height_rule, RowHeightRule::AtLeast(_))
                || has_vmerge_restart
                || rem_min_height > full_col_h
            {
                rem_min_height = (rem_min_height - slice_h).max(0.0);
            }
            let closing_vmerge_needs_next_page = active_vmerges.iter().any(|avm| {
                if avm.end_row > r_idx + 1
                    || avm.cell.text_direction != CellTextDirection::LrTb
                    || avm.item_cursor >= avm.cell.items.len()
                {
                    return false;
                }
                let first = &avm.cell.items[avm.item_cursor];
                let last = avm.cell.items.last().unwrap();
                let inner_h = (last.y_pt + last.height_pt - first.y_pt).max(first.height_pt);
                let need_seg_h = inner_h
                    + avm.cell.margins.top_pt
                    + avm.cell.margins.bottom_pt
                    + 2.0 * avm.cell_spacing_pt;
                need_seg_h > avm.segment_accum_h + 0.5
            });
            if !any_items_left && rem_min_height <= 0.5 && !closing_vmerge_needs_next_page {
                let page_ops = &mut pages.last_mut().unwrap().ops;
                let mut i = 0;
                while i < active_vmerges.len() {
                    if active_vmerges[i].end_row <= r_idx + 1 {
                        let avm = active_vmerges.remove(i);
                        flush_vmerge_segment(
                            page_ops,
                            &avm,
                            table,
                            table_x,
                            true,
                            fn_state,
                            fn_w_key,
                            footnote_render_cache,
                        );
                    } else {
                        i += 1;
                    }
                }
                break;
            }

            // Close active `vMerge` spans on the outgoing page, advance, and repeat `tblHeader`.
            flush_active_vmerges_at_page_break(
                &mut pages.last_mut().unwrap().ops,
                &mut active_vmerges,
                table,
                table_x,
                fn_state,
                fn_w_key,
                footnote_render_cache,
            );
            advance_col_or_page(
                pages,
                bindings,
                fn_state,
                col_region,
                cur_col_idx,
                cur_y,
                body_top_y,
                body_bottom_y,
                at_col_top,
                prev_meta,
                is_first_page_of_sec,
                logical_page_counter,
            );
            if r_idx >= header_prefix_count && header_prefix_count > 0 {
                if table_top_ext > 0.0 {
                    *cur_y += table_top_ext;
                }
                let new_tx = current_table_x(bindings, *cur_col_idx);
                let hdr_bar_x = Some(change_bar_x_for_binding(
                    sec,
                    bindings.last(),
                    mirror_margins,
                ));
                let hdr_h = emit_static_rows_slice(
                    &mut pages.last_mut().unwrap().ops,
                    &rows[..header_prefix_count],
                    new_tx,
                    *cur_y,
                    hdr_bar_x,
                );
                *cur_y += hdr_h;
            }
            for avm in &mut active_vmerges {
                avm.segment_start_y = *cur_y;
            }
        }
    }

    // Safety flush for any still-open `vMerge` at the very end of the table.
    if !active_vmerges.is_empty() {
        let table_x = current_table_x(bindings, *cur_col_idx);
        let page_ops = &mut pages.last_mut().unwrap().ops;
        for avm in active_vmerges.drain(..) {
            if avm.segment_accum_h > 0.1 {
                flush_vmerge_segment(
                    page_ops,
                    &avm,
                    table,
                    table_x,
                    true,
                    fn_state,
                    fn_w_key,
                    footnote_render_cache,
                );
            }
        }
    }
    if table.cell_spacing_pt > 0.0 {
        *cur_y += table.cell_spacing_pt;
    } else if let Some(last_row) = rows.last() {
        let bot_ext = last_row
            .cells
            .iter()
            .filter_map(|c| c.borders.bottom.map(|b| b.width_pt))
            .fold(0.0f64, f64::max)
            * 0.5;
        if bot_ext > 0.0 {
            *cur_y += bot_ext;
        }
    }
}

/// Measure a legal first fragment under the header. Include a complete
/// keep chain, the first widow-controlled lines and only their references.
/// Other lookahead (e.g. a caption before an ordinary row) needs the top
/// of the row, without committing a split or its bottom cell margins.
fn first_data_height(row: &PreparedTableRow, refs: &mut Vec<i64>) -> f64 {
    if row.cant_split || matches!(row.height_rule, RowHeightRule::Exact(_)) {
        refs.extend_from_slice(&row.referenced_footnotes);
        return row.height_pt;
    }
    let mut required = row.min_height_floor_pt;
    for cell in &row.cells {
        if cell.v_merge != VMergeKind::None {
            continue;
        }
        for (idx, item) in cell.items.iter().enumerate() {
            refs.extend_from_slice(&item.referenced_footnotes);
            if let Some(next) = cell.items.get(idx + 1) {
                let kept = item.keep_lines_group.is_some()
                    && item.keep_lines_group == next.keep_lines_group;
                let widow = item.widow_group.is_some_and(|(group, line, total)| {
                    next.widow_group.is_some_and(|(g, _, _)| g == group)
                        && (line == 0 || line + 2 == total)
                });
                if item.keep_with_next || kept || widow {
                    continue;
                }
            }
            required = required.max(
                cell.margins.top_pt + item.y_pt + item.height_pt + item.trailing_after_pt
                    + cell.margins.bottom_pt + cell.collapsed_bdr_h_pt + 2.0 * row.cell_spacing_pt,
            );
            break;
        }
    }
    if required > 0.0 { required.min(row.height_pt) } else { row.height_pt }
}

fn min_row_opening_height(row: &PreparedTableRow) -> f64 {
    let mut min_h = 0.0f64;
    for cell in &row.cells {
        if cell.v_merge != VMergeKind::None {
            continue;
        }
        if let Some(first) = cell.items.first() {
            min_h = min_h.max(cell.margins.top_pt + first.y_pt + first.height_pt + 2.0 * row.cell_spacing_pt);
        }
    }
    if min_h > 0.0 {
        min_h.min(row.height_pt)
    } else {
        row.height_pt
    }
}

fn min_row_slice_height(
    row: &PreparedTableRow,
    cursors: &[usize],
    is_continuation: bool,
    fn_state: &PageFootnotesState,
    fn_w_key: i64,
    fn_cache: &FootnoteCache,
) -> f64 {
    let mut min_h = f64::INFINITY;
    for (ci, cell) in row.cells.iter().enumerate() {
        if cell.v_merge != VMergeKind::None {
            continue;
        }
        let cur = cursors[ci];
        if let Some(item) = cell.items.get(cur) {
            let top_pad = if is_continuation {
                cell.margins.top_pt
            } else {
                cell.margins.top_pt + item.y_pt
            };
            let fn_d = fn_state.measure_new_delta(&item.referenced_footnotes, fn_w_key, fn_cache);
            let need = top_pad
                + item.height_pt
                + cell.margins.bottom_pt
                + cell.collapsed_bdr_h_pt
                + 2.0 * row.cell_spacing_pt
                + fn_d;
            min_h = min_h.min(need);
        }
    }
    if min_h.is_finite() {
        min_h
    } else {
        row.height_pt
    }
}

fn compute_remaining_row_height_and_fns(
    row: &PreparedTableRow,
    cursors: &[usize],
    rem_min_height: f64,
) -> (f64, Vec<i64>) {
    let mut max_h = rem_min_height;
    let mut fns = Vec::new();
    for (ci, cell) in row.cells.iter().enumerate() {
        if cell.v_merge != VMergeKind::None {
            continue;
        }
        let cur = cursors[ci];
        if cur < cell.items.len() {
            let base_y = cell.items[cur].y_pt;
            let rem_page_rel_min = cell.items[cur..]
                .iter()
                .map(|it| it.page_rel_min_bottom_pt)
                .fold(0.0f64, f64::max);
            let rem_content = (cell.content_height_pt - base_y)
                .max(rem_page_rel_min)
                .max(0.0);
            let h = cell.margins.top_pt
                + rem_content
                + cell.margins.bottom_pt
                + cell.collapsed_bdr_h_pt
                + 2.0 * row.cell_spacing_pt;
            max_h = max_h.max(h);
            for it in &cell.items[cur..] {
                for &fid in &it.referenced_footnotes {
                    if !fns.contains(&fid) {
                        fns.push(fid);
                    }
                }
            }
        }
    }
    (max_h.max(4.0), fns)
}

#[allow(clippy::too_many_arguments)]
fn compute_row_split_slice(
    row: &PreparedTableRow,
    cursors: &[usize],
    is_continuation: bool,
    avail_h: f64,
    body_limit: f64,
    force_progress: bool,
    rem_min_height: f64,
    fn_state: &PageFootnotesState,
    fn_w_key: i64,
    fn_cache: &FootnoteCache,
) -> (Vec<usize>, f64, Vec<i64>) {
    let mut end_cursors = cursors.to_vec();
    let mut max_used_h = 0.0f64;
    let mut slice_fns: Vec<i64> = Vec::new();
    let cs = row.cell_spacing_pt;

    // In a mirrored grid, logical column zero is the rightmost cell.
    // Fit the first footnote area in physical order so a reference on the
    // left reserves its separator before filling the right-hand label.
    // Keep cursors and the final reference list in document order.
    let mirrored = fn_state.entries.is_empty()
        && !row.referenced_footnotes.is_empty()
        && row.cells.first().zip(row.cells.last()).is_some_and(|(a, b)| {
            a.x_offset_pt > b.x_offset_pt
        });
    for i in 0..row.cells.len() {
        let ci = if mirrored { row.cells.len() - 1 - i } else { i };
        let cell = &row.cells[ci];
        if cell.v_merge != VMergeKind::None {
            continue;
        }
        let cur = cursors[ci];
        if cur >= cell.items.len() {
            continue;
        }
        let top_pad = cell.margins.top_pt;
        let base_y = if is_continuation { cell.items[cur].y_pt } else { 0.0 };
        let mut end = cur;
        let mut cell_used_h = 0.0f64;
        let mut slice_page_rel_min_h = 0.0f64;
        let notes_before_cell = slice_fns.len();

        while end < cell.items.len() {
            let it = &cell.items[end];
            let next_page_rel_min_h = slice_page_rel_min_h.max(it.page_rel_min_bottom_pt);
            let is_final_item = end + 1 == cell.items.len();
            let is_last_visible_item = is_final_item && !it.ops.is_empty();
            let cand_content_h = if is_last_visible_item {
                (cell.content_height_pt - base_y)
                    .max(it.y_pt + it.height_pt + it.trailing_after_pt - base_y)
                    .max(it.height_pt + it.trailing_after_pt)
                    .max(next_page_rel_min_h)
            } else if is_final_item {
                (it.y_pt + it.height_pt + it.trailing_after_pt - base_y)
                    .max(it.height_pt + it.trailing_after_pt)
                    .max(next_page_rel_min_h)
            } else {
                (it.y_pt + it.height_pt + it.trailing_after_pt - base_y)
                    .max(it.height_pt + it.trailing_after_pt)
            };
            let mut trial_fns = slice_fns.clone();
            for &fid in &it.referenced_footnotes {
                if !trial_fns.contains(&fid) {
                    trial_fns.push(fid);
                }
            }
            let fn_d = fn_state.measure_new_delta(&trial_fns, fn_w_key, fn_cache);
            let bot_pad = cell.margins.bottom_pt;
            let cand_total_h = top_pad + cand_content_h + bot_pad + cell.collapsed_bdr_h_pt + 2.0 * cs;
            if cand_total_h <= body_limit + 0.05
                && cand_total_h + fn_d <= avail_h + 0.05
                && (body_limit >= avail_h || max_used_h + fn_d <= avail_h + 0.05)
            {
                cell_used_h = cand_total_h;
                slice_page_rel_min_h = next_page_rel_min_h;
                slice_fns = trial_fns;
                end += 1;
            } else {
                break;
            }
        }
        // Respect `<w:keepLines/>`, `<w:widowControl/>`, and `<w:keepNext/>` inside split
        // table cells (Word 2013+ keeps chained heading/keepLines cell paragraphs together).
        let mut rolled_back = false;
        loop {
            let prev_end = end;
            if end > cur && end < cell.items.len() {
                if let (Some(kl_in), Some(kl_out)) =
                    (cell.items[end - 1].keep_lines_group, cell.items[end].keep_lines_group)
                {
                    if kl_in == kl_out {
                        let mut para_start = end - 1;
                        while para_start > cur
                            && cell.items[para_start - 1].keep_lines_group == Some(kl_in)
                        {
                            para_start -= 1;
                        }
                        if para_start < end && (para_start > cur || !force_progress) {
                            end = para_start;
                            rolled_back = true;
                        }
                    }
                }
            }
            if end == prev_end && end > cur && end < cell.items.len() {
                if let (Some((p_in, l_in, tot)), Some((p_out, _, _))) =
                    (cell.items[end - 1].widow_group, cell.items[end].widow_group)
                {
                    if p_in == p_out && tot >= 2 {
                        let rem_after = tot.saturating_sub(l_in + 1);
                        let mut para_start = end - 1;
                        while para_start > cur
                            && cell.items[para_start - 1]
                                .widow_group
                                .is_some_and(|(p, _, _)| p == p_in)
                        {
                            para_start -= 1;
                        }
                        let placed_in_para = end - para_start;
                        let new_end = if tot <= 3 {
                            para_start
                        } else if placed_in_para == 1 {
                            para_start
                        } else if rem_after == 1 && placed_in_para >= 3 {
                            end - 1
                        } else if rem_after == 1 {
                            para_start
                        } else {
                            end
                        };
                        if new_end < end && (new_end > cur || !force_progress) {
                            end = new_end;
                            rolled_back = true;
                        }
                    }
                }
            }
            if end == prev_end
                && end > cur
                && end < cell.items.len()
                && cell.items[end - 1].keep_with_next
            {
                let mut chain_start = end - 1;
                while chain_start > cur && cell.items[chain_start - 1].keep_with_next {
                    chain_start -= 1;
                }
                if chain_start > cur || !force_progress {
                    end = chain_start;
                    rolled_back = true;
                }
            }
            if end == prev_end {
                break;
            }
        }
        if rolled_back {
            // Release notes belonging to deferred lines before fitting the next
            // cell. Keep references already present in earlier cells.
            if slice_fns.len() > notes_before_cell {
                slice_fns.truncate(notes_before_cell);
                for item in &cell.items[cur..end] {
                    for &fid in &item.referenced_footnotes {
                        if !slice_fns.contains(&fid) {
                            slice_fns.push(fid);
                        }
                    }
                }
            }
            if end > cur {
                let last = &cell.items[end - 1];
                let cand_content_h = (last.y_pt + last.height_pt + last.trailing_after_pt - base_y)
                    .max(last.height_pt + last.trailing_after_pt);
                cell_used_h = top_pad
                    + cand_content_h
                    + cell.margins.bottom_pt
                    + cell.collapsed_bdr_h_pt
                    + 2.0 * cs;
            } else {
                cell_used_h = 0.0;
            }
        }
        end_cursors[ci] = end;
        if end > cur {
            max_used_h = max_used_h.max(cell_used_h);
        }
    }

    // Mirrored cells were fitted in physical order. Restore reference
    // order for note placement after the last rollback.
    if mirrored && slice_fns.len() > 1 {
        slice_fns.clear();
        for (ci, cell) in row.cells.iter().enumerate() {
            if cell.v_merge != VMergeKind::None {
                continue;
            }
            for it in &cell.items[cursors[ci]..end_cursors[ci]] {
                for &fid in &it.referenced_footnotes {
                    if !slice_fns.contains(&fid) {
                        slice_fns.push(fid);
                    }
                }
            }
        }
    }

    // Guarantee forward progress on a fresh column/page even if a single item is taller than `avail_h`.
    if force_progress && end_cursors.iter().zip(cursors.iter()).all(|(&e, &c)| e == c) {
        for (ci, cell) in row.cells.iter().enumerate() {
            if cell.v_merge == VMergeKind::None && cursors[ci] < cell.items.len() {
                let it = &cell.items[cursors[ci]];
                let top_pad = if is_continuation { 0.0 } else { cell.margins.top_pt };
                end_cursors[ci] = cursors[ci] + 1;
                max_used_h = max_used_h.max((top_pad + it.height_pt + 2.0 * cs).min(avail_h.max(12.0)));
                for &fid in &it.referenced_footnotes {
                    if !slice_fns.contains(&fid) {
                        slice_fns.push(fid);
                    }
                }
                break;
            }
        }
    }

    if max_used_h <= 0.0 && rem_min_height > 0.0 {
        max_used_h = rem_min_height.min(avail_h);
    }

    (end_cursors, max_used_h, slice_fns)
}

#[allow(clippy::too_many_arguments)]
fn flush_active_vmerges_at_page_break(
    page_ops: &mut Vec<DrawCmd>,
    active_vmerges: &mut [ActiveVMerge<'_>],
    table: &PreparedTable,
    table_x: f64,
    fn_state: &mut PageFootnotesState,
    fn_w_key: i64,
    fn_cache: &FootnoteCache,
) {
    for avm in active_vmerges.iter_mut() {
        if avm.segment_accum_h <= 0.1 {
            continue;
        }
        let consumed = flush_vmerge_segment(
            page_ops,
            avm,
            table,
            table_x,
            false,
            fn_state,
            fn_w_key,
            fn_cache,
        );
        avm.item_cursor = consumed.0;
        avm.rotated_emitted = consumed.1;
        avm.segment_accum_h = 0.0;
        avm.is_first_segment = false;
    }
}

#[allow(clippy::too_many_arguments)]
fn flush_vmerge_segment(
    ops: &mut Vec<DrawCmd>,
    avm: &ActiveVMerge<'_>,
    table: &PreparedTable,
    table_x: f64,
    is_final_segment: bool,
    fn_state: &mut PageFootnotesState,
    fn_w_key: i64,
    fn_cache: &FootnoteCache,
) -> (usize, bool) {
    let cell = avm.cell;
    let cs = avm.cell_spacing_pt;
    let cx = table_x + cell.x_offset_pt + cs;
    let cy = avm.segment_start_y + cs;
    let cw = (cell.width_pt - 2.0 * cs).max(1.0);
    let ch = (avm.segment_accum_h - 2.0 * cs).max(1.0);

    if let Some(bg) = cell.bg_color {
        ops.push(DrawCmd::FillRect {
            x: cx,
            y: cy,
            w: cw,
            h: ch,
            color: bg,
        });
    }

    let mut next_cursor = avm.item_cursor;
    let mut rot_emitted = avm.rotated_emitted;

    if cell.text_direction != CellTextDirection::LrTb {
        if !rot_emitted && !cell.rotated_ops.is_empty() {
            emit_rotated_cell_ops(ops, cell, cx, cy, cw, ch);
            rot_emitted = true;
        }
    } else if next_cursor < cell.items.len() {
        // On a continued page slice after a page break, MS Word preserves the cell's top padding
        // below the top border of the resumed page so merged and unmerged columns align cleanly.
        let top_pad = cell.margins.top_pt;
        let bot_pad = if is_final_segment {
            cell.margins.bottom_pt
        } else {
            0.0
        };
        let base_y = if avm.is_first_segment {
            0.0
        } else {
            cell.items[next_cursor].y_pt
        };
        let avail_inner_h = (ch - top_pad - bot_pad).max(0.0);

        let end = if is_final_segment {
            cell.items.len()
        } else {
            let mut e = next_cursor;
            while e < cell.items.len() {
                let it = &cell.items[e];
                let need = (it.y_pt + it.height_pt - base_y).max(it.height_pt);
                if need <= avail_inner_h + 0.25 {
                    e += 1;
                } else {
                    break;
                }
            }
            e
        };

        if end > next_cursor {
            let slice_content_h = if is_final_segment {
                (cell.content_height_pt - base_y).max(0.0)
            } else {
                let last = &cell.items[end - 1];
                (last.y_pt + last.height_pt - base_y).max(0.0)
            };
            let extra_v = if avm.is_first_segment && (is_final_segment || end == cell.items.len()) {
                match cell.v_align {
                    CellVAlign::Top => 0.0,
                    CellVAlign::Center => ((avail_inner_h - slice_content_h) * 0.5).max(0.0),
                    CellVAlign::Bottom => (avail_inner_h - slice_content_h).max(0.0),
                }
            } else {
                0.0
            };
            let inner_x = cx + cell_eff_h_pad(cell.margins.left_pt, cell.borders.left, cs);
            let page_rel_y = cy + top_pad;
            let unaligned_y = cy + top_pad - base_y;
            let inner_y = cy + top_pad + extra_v - base_y;
            for it in &cell.items[next_cursor..end] {
                fn_state.commit_new(&it.referenced_footnotes, fn_w_key, fn_cache);
                for cmd in translate_cmds(&it.page_rel_bg_ops, inner_x, page_rel_y) {
                    ops.push(cmd);
                }
                for cmd in translate_cmds(&it.unaligned_bg_ops, inner_x, unaligned_y) {
                    ops.push(cmd);
                }
                for cmd in translate_cmds(&it.ops, inner_x, inner_y) {
                    ops.push(cmd);
                }
                for cmd in translate_cmds(&it.page_rel_fg_ops, inner_x, page_rel_y) {
                    ops.push(cmd);
                }
            }
            next_cursor = end;
        }
    }

    let top_bdr = if avm.is_first_segment {
        cell.borders.top
    } else {
        table.tbl_borders.top.or(table.inside_h).or(cell.borders.top)
    };
    let bot_bdr = if is_final_segment {
        cell.borders.bottom
    } else {
        table
            .tbl_borders
            .bottom
            .or(table.inside_h)
            .or(cell.borders.bottom)
    };
    stroke_cell_box(ops, cx, cy, cw, ch, top_bdr, bot_bdr, cell.borders.left, cell.borders.right);

    (next_cursor, rot_emitted)
}

#[allow(clippy::too_many_arguments)]
fn emit_regular_row_cells(
    ops: &mut Vec<DrawCmd>,
    row: &PreparedTableRow,
    start_cursors: &[usize],
    end_cursors: Option<&[usize]>,
    table_x: f64,
    row_y: f64,
    slice_h: f64,
    is_continuation: bool,
    is_split_bottom: bool,
    top_break_border: Option<BorderStroke>,
    bot_break_border: Option<BorderStroke>,
    row_bar_x: Option<f64>,
) {
    let cs = row.cell_spacing_pt;
    let mut row_rev_bands: Vec<(f64, f64)> = Vec::new();
    let collect_line_bars = row.has_change_bar && !row.has_row_level_change_bar && row_bar_x.is_some();
    if row.has_change_bar && row.has_row_level_change_bar {
        if let Some(bar_x) = row_bar_x {
            ops.push(DrawCmd::FillRect {
                x: bar_x - 0.375,
                y: row_y,
                w: 0.75,
                h: slice_h,
                color: RgbColor::BLACK,
            });
        }
    }

    // Pass 1: cell background fills and cell inner contents.
    for (ci, cell) in row.cells.iter().enumerate() {
        if cell.v_merge != VMergeKind::None {
            continue;
        }
        let cx = table_x + cell.x_offset_pt + cs;
        let cy = row_y + cs;
        let cw = (cell.width_pt - 2.0 * cs).max(1.0);
        let ch = (slice_h - 2.0 * cs).max(1.0);

        if let Some(bg) = cell.bg_color {
            ops.push(DrawCmd::FillRect {
                x: cx,
                y: cy,
                w: cw,
                h: ch,
                color: bg,
            });
        }

        if cell.text_direction != CellTextDirection::LrTb {
            if !is_continuation && !cell.rotated_ops.is_empty() {
                emit_rotated_cell_ops(ops, cell, cx, cy, cw, ch);
            }
            continue;
        }

        let start = start_cursors[ci];
        let end = end_cursors.map_or(cell.items.len(), |ec| ec[ci]);
        if start < end && end <= cell.items.len() {
            let top_bdr_half = if cs == 0.0 {
                let bdr = if is_continuation {
                    top_break_border.or(cell.borders.top)
                } else {
                    cell.borders.top
                };
                bdr.map_or(0.0, |b| 0.5 * b.width_pt)
            } else {
                0.0
            };
            let bot_bdr_half = if cs == 0.0 {
                let bdr = if is_split_bottom {
                    bot_break_border.or(cell.borders.bottom)
                } else {
                    cell.borders.bottom
                };
                bdr.map_or(0.0, |b| 0.5 * b.width_pt)
            } else {
                0.0
            };
            let top_pad = cell.margins.top_pt + top_bdr_half;
            let bot_pad = cell.margins.bottom_pt + bot_bdr_half;
            let base_y = if is_continuation {
                cell.items[start].y_pt
            } else {
                0.0
            };
            let avail_inner_h = (ch - top_pad - bot_pad).max(0.0);
            let extra_v = if !is_continuation && !is_split_bottom {
                match cell.v_align {
                    CellVAlign::Top => 0.0,
                    CellVAlign::Center => ((avail_inner_h - cell.content_height_pt) * 0.5).max(0.0),
                    CellVAlign::Bottom => (avail_inner_h - cell.content_height_pt).max(0.0),
                }
            } else {
                0.0
            };
            let inner_x = cx + cell_eff_h_pad(cell.margins.left_pt, cell.borders.left, cs);
            let page_rel_y = cy + top_pad;
            let unaligned_y = cy + top_pad - base_y;
            let inner_y = cy + top_pad + extra_v - base_y;
            for it in &cell.items[start..end] {
                if collect_line_bars && it.has_revision {
                    let iy0 = (inner_y + it.y_pt).clamp(row_y, row_y + slice_h);
                    let iy1 = (inner_y + it.y_pt + it.height_pt).clamp(iy0, row_y + slice_h);
                    if iy1 > iy0 + 0.1 {
                        row_rev_bands.push((iy0, iy1));
                    }
                }
                for cmd in translate_cmds(&it.page_rel_bg_ops, inner_x, page_rel_y) {
                    ops.push(cmd);
                }
                for cmd in translate_cmds(&it.unaligned_bg_ops, inner_x, unaligned_y) {
                    ops.push(cmd);
                }
                for cmd in translate_cmds(&it.ops, inner_x, inner_y) {
                    ops.push(cmd);
                }
                for cmd in translate_cmds(&it.page_rel_fg_ops, inner_x, page_rel_y) {
                    ops.push(cmd);
                }
            }
        }
    }

    if collect_line_bars {
        if let Some(bar_x) = row_bar_x {
            if row_rev_bands.is_empty() {
                ops.push(DrawCmd::FillRect {
                    x: bar_x - 0.375,
                    y: row_y,
                    w: 0.75,
                    h: slice_h,
                    color: RgbColor::BLACK,
                });
            } else {
                row_rev_bands.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut cur_y0 = row_rev_bands[0].0;
                let mut cur_y1 = row_rev_bands[0].1;
                for &(y0, y1) in &row_rev_bands[1..] {
                    if y0 <= cur_y1 + 1.0 {
                        cur_y1 = cur_y1.max(y1);
                    } else {
                        ops.push(DrawCmd::FillRect {
                            x: bar_x - 0.375,
                            y: cur_y0,
                            w: 0.75,
                            h: (cur_y1 - cur_y0).max(0.5),
                            color: RgbColor::BLACK,
                        });
                        cur_y0 = y0;
                        cur_y1 = y1;
                    }
                }
                ops.push(DrawCmd::FillRect {
                    x: bar_x - 0.375,
                    y: cur_y0,
                    w: 0.75,
                    h: (cur_y1 - cur_y0).max(0.5),
                    color: RgbColor::BLACK,
                });
            }
        }
    }

    // Pass 2: cell borders drawn on top of fills.
    for cell in &row.cells {
        if cell.v_merge != VMergeKind::None {
            continue;
        }
        let cx = table_x + cell.x_offset_pt + cs;
        let cy = row_y + cs;
        let cw = (cell.width_pt - 2.0 * cs).max(1.0);
        let ch = (slice_h - 2.0 * cs).max(1.0);

        let top_bdr = if is_continuation {
            top_break_border.or(cell.borders.top)
        } else {
            cell.borders.top
        };
        let bot_bdr = if is_split_bottom {
            bot_break_border.or(cell.borders.bottom)
        } else {
            cell.borders.bottom
        };
        stroke_cell_box(ops, cx, cy, cw, ch, top_bdr, bot_bdr, cell.borders.left, cell.borders.right);
    }
}

fn emit_rotated_cell_ops(
    ops: &mut Vec<DrawCmd>,
    cell: &PreparedTableCell,
    cx: f64,
    cy: f64,
    cw: f64,
    ch: f64,
) {
    let avail_across = (cw - cell.margins.left_pt - cell.margins.right_pt).max(0.0);
    let extra_across = match cell.v_align {
        CellVAlign::Top => 0.0,
        CellVAlign::Center => ((avail_across - cell.content_height_pt) * 0.5).max(0.0),
        CellVAlign::Bottom => (avail_across - cell.content_height_pt).max(0.0),
    };
    match cell.text_direction {
        CellTextDirection::BtLr => {
            ops.push(DrawCmd::RotatedGroup {
                pivot_x: cx + cell.margins.left_pt + extra_across,
                pivot_y: cy + ch - cell.margins.bottom_pt,
                angle_deg: -90.0,
                ops: cell.rotated_ops.clone(),
            });
        }
        CellTextDirection::TbRl => {
            ops.push(DrawCmd::RotatedGroup {
                pivot_x: cx + cw - cell.margins.right_pt - extra_across,
                pivot_y: cy + cell.margins.top_pt,
                angle_deg: 90.0,
                ops: cell.rotated_ops.clone(),
            });
        }
        CellTextDirection::LrTb | CellTextDirection::LrTbV => {}
    }
}

/// Effective horizontal cell padding when borders collapse (`cell_spacing_pt == 0`):
/// MS Word measures `<w:tcMar>` from the border centerline, but clamps inner text to clear
/// the inward half of a thick cell border (`0.5 * width_pt`).
#[inline]
fn cell_eff_h_pad(margin_pt: f64, border: Option<BorderStroke>, cell_spacing_pt: f64) -> f64 {
    if cell_spacing_pt == 0.0 {
        margin_pt.max(border.map_or(0.0, |b| 0.5 * b.width_pt))
    } else {
        margin_pt
    }
}

#[allow(clippy::too_many_arguments)]
fn stroke_cell_box(
    ops: &mut Vec<DrawCmd>,
    cx: f64,
    cy: f64,
    cw: f64,
    ch: f64,
    top: Option<BorderStroke>,
    bottom: Option<BorderStroke>,
    left: Option<BorderStroke>,
    right: Option<BorderStroke>,
) {
    if let Some(b) = top {
        ops.push(DrawCmd::StrokeLine {
            x1: cx,
            y1: cy,
            x2: cx + cw,
            y2: cy,
            stroke: b,
        });
    }
    if let Some(b) = bottom {
        ops.push(DrawCmd::StrokeLine {
            x1: cx,
            y1: cy + ch,
            x2: cx + cw,
            y2: cy + ch,
            stroke: b,
        });
    }
    if let Some(b) = left {
        ops.push(DrawCmd::StrokeLine {
            x1: cx,
            y1: cy,
            x2: cx,
            y2: cy + ch,
            stroke: b,
        });
    }
    if let Some(b) = right {
        ops.push(DrawCmd::StrokeLine {
            x1: cx + cw,
            y1: cy,
            x2: cx + cw,
            y2: cy + ch,
            stroke: b,
        });
    }
}

fn emit_static_table_cmds(ops: &mut Vec<DrawCmd>, table: &PreparedTable, origin_x: f64, start_y: f64) -> f64 {
    emit_static_rows_slice(ops, &table.rows, origin_x + table.table_x_offset, start_y, None)
}

fn emit_static_rows_slice(
    ops: &mut Vec<DrawCmd>,
    rows: &[PreparedTableRow],
    table_x: f64,
    start_y: f64,
    row_bar_x: Option<f64>,
) -> f64 {
    let mut y = start_y;
    for row in rows {
        let mut row_rev_bands: Vec<(f64, f64)> = Vec::new();
        let collect_line_bars =
            row.has_change_bar && !row.has_row_level_change_bar && row_bar_x.is_some();
        if row.has_change_bar && row.has_row_level_change_bar {
            if let Some(bar_x) = row_bar_x {
                ops.push(DrawCmd::FillRect {
                    x: bar_x - 0.375,
                    y,
                    w: 0.75,
                    h: row.height_pt,
                    color: RgbColor::BLACK,
                });
            }
        }
        let cs = row.cell_spacing_pt;
        // Pass 1: fills + contents.
        for cell in &row.cells {
            if cell.v_merge == VMergeKind::Continue {
                continue;
            }
            let cx = table_x + cell.x_offset_pt + cs;
            let cy = y + cs;
            let cw = (cell.width_pt - 2.0 * cs).max(1.0);
            let ch = (cell.effective_height_pt - 2.0 * cs).max(1.0);

            if let Some(bg) = cell.bg_color {
                ops.push(DrawCmd::FillRect {
                    x: cx,
                    y: cy,
                    w: cw,
                    h: ch,
                    color: bg,
                });
            }

            if cell.text_direction != CellTextDirection::LrTb {
                if !cell.rotated_ops.is_empty() {
                    emit_rotated_cell_ops(ops, cell, cx, cy, cw, ch);
                }
                continue;
            }

            let top_bdr_half = if cs == 0.0 {
                cell.borders.top.map_or(0.0, |b| 0.5 * b.width_pt)
            } else {
                0.0
            };
            let bot_bdr_half = if cs == 0.0 {
                cell.borders.bottom.map_or(0.0, |b| 0.5 * b.width_pt)
            } else {
                0.0
            };
            let avail_inner_h = (ch - cell.margins.top_pt - cell.margins.bottom_pt - top_bdr_half - bot_bdr_half).max(0.0);
            let extra_v = match cell.v_align {
                CellVAlign::Top => 0.0,
                CellVAlign::Center => ((avail_inner_h - cell.content_height_pt) * 0.5).max(0.0),
                CellVAlign::Bottom => (avail_inner_h - cell.content_height_pt).max(0.0),
            };
            let inner_x = cx + cell_eff_h_pad(cell.margins.left_pt, cell.borders.left, cs);
            let unaligned_y = cy + cell.margins.top_pt + top_bdr_half;
            let inner_y = unaligned_y + extra_v;
            for it in &cell.items {
                if collect_line_bars && it.has_revision {
                    let iy0 = (inner_y + it.y_pt).clamp(cy, cy + ch);
                    let iy1 = (inner_y + it.y_pt + it.height_pt).clamp(iy0, cy + ch);
                    if iy1 > iy0 + 0.1 {
                        row_rev_bands.push((iy0, iy1));
                    }
                }
                for cmd in translate_cmds(&it.page_rel_bg_ops, inner_x, unaligned_y) {
                    ops.push(cmd);
                }
                for cmd in translate_cmds(&it.unaligned_bg_ops, inner_x, unaligned_y) {
                    ops.push(cmd);
                }
                for cmd in translate_cmds(&it.ops, inner_x, inner_y) {
                    ops.push(cmd);
                }
                for cmd in translate_cmds(&it.page_rel_fg_ops, inner_x, unaligned_y) {
                    ops.push(cmd);
                }
            }
        }
        if collect_line_bars {
            if let Some(bar_x) = row_bar_x {
                if row_rev_bands.is_empty() {
                    ops.push(DrawCmd::FillRect {
                        x: bar_x - 0.375,
                        y,
                        w: 0.75,
                        h: row.height_pt,
                        color: RgbColor::BLACK,
                    });
                } else {
                    row_rev_bands.sort_by(|a, b| a.0.total_cmp(&b.0));
                    let mut cur_y0 = row_rev_bands[0].0;
                    let mut cur_y1 = row_rev_bands[0].1;
                    for &(y0, y1) in &row_rev_bands[1..] {
                        if y0 <= cur_y1 + 1.0 {
                            cur_y1 = cur_y1.max(y1);
                        } else {
                            ops.push(DrawCmd::FillRect {
                                x: bar_x - 0.375,
                                y: cur_y0,
                                w: 0.75,
                                h: (cur_y1 - cur_y0).max(0.5),
                                color: RgbColor::BLACK,
                            });
                            cur_y0 = y0;
                            cur_y1 = y1;
                        }
                    }
                    ops.push(DrawCmd::FillRect {
                        x: bar_x - 0.375,
                        y: cur_y0,
                        w: 0.75,
                        h: (cur_y1 - cur_y0).max(0.5),
                        color: RgbColor::BLACK,
                    });
                }
            }
        }
        // Pass 2: borders.
        for cell in &row.cells {
            if cell.v_merge == VMergeKind::Continue {
                continue;
            }
            let cx = table_x + cell.x_offset_pt + cs;
            let cy = y + cs;
            let cw = (cell.width_pt - 2.0 * cs).max(1.0);
            let ch = (cell.effective_height_pt - 2.0 * cs).max(1.0);
            stroke_cell_box(
                ops,
                cx,
                cy,
                cw,
                ch,
                cell.borders.top,
                cell.borders.bottom,
                cell.borders.left,
                cell.borders.right,
            );
        }
        y += row.height_pt;
    }
    y - start_y
}

/// Renders a non-paginated sub-story (table cell, header, footer, footnote, or textbox) in local `(0, 0)` coordinates.
/// Prepares a footnote story into vertically splittable [`CellFlowItem`] lines matching
/// `render_static_flow_blocks` geometry, enabling Word-accurate footnote continuation across pages.
fn prepare_footnote_items(
    blocks: &[BlockIR],
    avail_w: f64,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
) -> PreparedFootnote {
    let prepared = prepare_blocks(blocks, avail_w, false, settings, pool, math_measurer, None);
    let mut items: Vec<CellFlowItem> = Vec::new();
    let mut y = 0.0f64;
    let mut prev_meta: Option<BlockSpacingMeta> = None;
    let mut first_space_before_pt = 0.0f64;

    for (idx, block) in prepared.iter().enumerate() {
        match block {
            PreparedBlock::Paragraph { ir, lines, meta, .. } => {
                if prev_meta.is_none() && !meta.before_auto {
                    first_space_before_pt = meta.space_before_pt.max(0.0);
                }
                let gap = compute_inter_block_gap(prev_meta.as_ref(), meta, settings, prev_meta.is_none(), false);
                y += gap;
                let top_bdr_ext = ir.borders.top.map_or(0.0, |b| b.space_pt + b.width_pt);
                y += top_bdr_ext;
                let total_lines = lines.len();
                let para_any_line_rev = lines.iter().any(|l| l.has_revision);
                for (l_idx, line) in lines.iter().enumerate() {
                    let mut ops = Vec::new();
                    if let Some(bg) = ir.bg_color {
                        let bx = ir.ind_left_pt;
                        let bw = (avail_w - ir.ind_left_pt - ir.ind_right_pt).max(1.0);
                        ops.push(DrawCmd::FillRect {
                            x: bx,
                            y,
                            w: bw,
                            h: line.height_pt,
                            color: bg,
                        });
                    }
                    emit_line_draw_cmds(&mut ops, line, 0.0, y, settings, pool, math_measurer, None);
                    let bot_bdr_ext = if l_idx + 1 == total_lines {
                        ir.borders.bottom.map_or(0.0, |b| b.space_pt + b.width_pt)
                    } else {
                        0.0
                    };
                    if ir.borders != BoxBorders::default() {
                        emit_paragraph_box_decorations(
                            &mut ops,
                            ir,
                            0.0,
                            avail_w,
                            y,
                            line.height_pt,
                            l_idx == 0,
                            l_idx + 1 == total_lines,
                        );
                    }
                    let item_h = line.height_pt + bot_bdr_ext;
                    items.push(CellFlowItem {
                        y_pt: y,
                        height_pt: item_h,
                        trailing_after_pt: 0.0,
                        ops,
                        unaligned_bg_ops: Vec::new(),
                        page_rel_bg_ops: Vec::new(),
                        page_rel_fg_ops: Vec::new(),
                        page_rel_min_bottom_pt: 0.0,
                        referenced_footnotes: Vec::new(),
                        widow_group: (ir.widow_control && total_lines >= 2)
                            .then_some((idx as u32, l_idx, total_lines)),
                        keep_lines_group: None,
                        keep_with_next: false,
                        has_revision: ir.has_change_bar
                            && (ir.has_para_level_change_bar
                                || line.has_revision
                                || !para_any_line_rev),
                    });
                    y += item_h;
                }
                prev_meta = Some(meta.clone());
            }
            PreparedBlock::Table { table, meta, .. } => {
                let gap = compute_inter_block_gap(prev_meta.as_ref(), meta, settings, prev_meta.is_none(), false);
                y += gap;
                let mut ops = Vec::new();
                let h = emit_static_table_cmds(&mut ops, table, 0.0, y);
                items.push(CellFlowItem {
                    y_pt: y,
                    height_pt: h,
                    trailing_after_pt: 0.0,
                    ops,
                    unaligned_bg_ops: Vec::new(),
                    page_rel_bg_ops: Vec::new(),
                    page_rel_fg_ops: Vec::new(),
                    page_rel_min_bottom_pt: 0.0,
                    referenced_footnotes: Vec::new(),
                    widow_group: None,
                    keep_lines_group: None,
                    keep_with_next: false,
                    has_revision: table.rows.iter().any(|r| r.has_change_bar),
                });
                y += h;
                prev_meta = Some(meta.clone());
            }
        }
    }
    let mut last_space_after_pt = 0.0f64;
    if let Some(pm) = prev_meta {
        if !pm.after_auto && !pm.contextual_spacing && pm.space_after_pt > 0.0 {
            last_space_after_pt = pm.space_after_pt;
            y += pm.space_after_pt;
        }
    }
    PreparedFootnote {
        items,
        total_h: y,
        first_space_before_pt,
        last_space_after_pt,
    }
}

fn render_static_flow_blocks(
    blocks: &[BlockIR],
    avail_w: f64,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
    anchor_origin: Option<AnchorPageOrigin>,
) -> (Vec<DrawCmd>, f64, Vec<DrawCmd>, Vec<i64>) {
    render_static_flow_blocks_inner(
        blocks,
        avail_w,
        settings,
        pool,
        math_measurer,
        field_ctx,
        anchor_origin,
        anchor_origin.is_some(),
        None,
        anchor_origin.map_or(0.0, |o| o.origin_y_pt),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_static_flow_blocks_with_bar(
    blocks: &[BlockIR],
    avail_w: f64,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
    anchor_origin: Option<AnchorPageOrigin>,
    change_bar_x_rel: Option<f64>,
) -> (Vec<DrawCmd>, f64, Vec<DrawCmd>, Vec<i64>) {
    render_static_flow_blocks_inner(
        blocks,
        avail_w,
        settings,
        pool,
        math_measurer,
        field_ctx,
        anchor_origin,
        anchor_origin.is_some(),
        change_bar_x_rel,
        anchor_origin.map_or(0.0, |o| o.origin_y_pt),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn render_static_flow_blocks_inner(
    blocks: &[BlockIR],
    avail_w: f64,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
    anchor_origin: Option<AnchorPageOrigin>,
    skip_floating_frames_in_flow: bool,
    change_bar_x_rel: Option<f64>,
    hf_origin_y_pt: f64,
    clip_max_h: Option<f64>,
) -> (Vec<DrawCmd>, f64, Vec<DrawCmd>, Vec<i64>) {
    let prepared = prepare_blocks(blocks, avail_w, false, settings, pool, math_measurer, field_ctx);
    let mut ops = Vec::new();
    let mut bg_ops = Vec::new();
    let mut referenced_fns: Vec<i64> = Vec::new();
    let mut y = 0.0f64;
    let mut max_frame_bottom = 0.0f64;
    let mut prev_meta: Option<BlockSpacingMeta> = None;
    let mut prev_para_borders: Option<BoxBorders> = None;
    let mut static_exclusions: Vec<FloatExclusion> = Vec::new();

    for (b_idx, block) in prepared.iter().enumerate() {
        if let Some(max_h) = clip_max_h {
            if b_idx > 0 && y >= max_h - 0.5 {
                break;
            }
        }
        match block {
            PreparedBlock::Paragraph { ir, lines, meta, .. } => {
                // Positioned `<w:framePr>` paragraphs inside headers/footers float outside the
                // vertical flow (`wrap="around"` / `notBeside` / `auto`); `wrap="none"` frames
                // anchored to paragraph/text do not advance `y` when overlaid on sibling flow
                // blocks, but still contribute a floor to the total header/footer extent.
                if skip_floating_frames_in_flow {
                    if let Some(fp) = ir.frame_pr {
                        if fp.drop_cap == DropCapKind::None {
                            if anchor_origin.is_none()
                                && fp.v_anchor != AnchorRelV::Page
                                && ((fp.wrap_none && fp.x_pt.is_none() && fp.x_align.is_none())
                                    || !ir.anchored_images.is_empty()
                                    || !ir.anchored_textboxes.is_empty())
                            {
                                let fh: f64 = lines.iter().map(|l| l.height_pt).sum();
                                let fy_off = if matches!(
                                    fp.v_anchor,
                                    AnchorRelV::Paragraph | AnchorRelV::Line
                                ) {
                                    fp.y_pt.unwrap_or(0.0).max(0.0)
                                } else {
                                    0.0
                                };
                                max_frame_bottom = max_frame_bottom.max(y + fy_off + fh);
                            }
                            if let Some(orig) = anchor_origin {
                                let (frame_lines, box_w, shift_x) =
                                    if let Some(w) = fp.width_pt.filter(|&w| w > 1.0) {
                                        let fl = layout_paragraph_lines(
                                            ir,
                                            w,
                                            settings,
                                            pool,
                                            math_measurer,
                                            field_ctx,
                                        );
                                        (fl, w, 0.0)
                                    } else {
                                        let mut min_x = f64::INFINITY;
                                        let mut max_x = f64::NEG_INFINITY;
                                        for line in lines {
                                            for (ix, item) in &line.items {
                                                let iw = match item {
                                                    PlacedInline::Text(s) => s.width_pt,
                                                    PlacedInline::KashidaBar(k) => k.width_pt,
                                                    PlacedInline::Image(im) => im.width_pt,
                                                    PlacedInline::Composite(c) => c.width_pt,
                                                    PlacedInline::Ruby(rb) => rb.width_pt,
                                                    PlacedInline::CombinedText(cb) => cb.width_pt,
                                                    PlacedInline::Math(m) => m.width_pt,
                                                    PlacedInline::ReviewAnchor(_) => 0.0,
                                                };
                                                min_x = min_x.min(*ix);
                                                max_x = max_x.max(*ix + iw);
                                            }
                                        }
                                        let rebase = fp.x_pt.is_some() || fp.x_align.is_some();
                                        let (bw, sx) = if min_x.is_finite() && max_x >= min_x {
                                            ((max_x - min_x).max(1.0), if rebase { -min_x } else { 0.0 })
                                        } else {
                                            (24.0, 0.0)
                                        };
                                        (lines.clone(), bw, sx)
                                    };
                                let fx = if let Some(x_pt) = fp.x_pt {
                                    match fp.h_anchor {
                                        AnchorRelH::Page => x_pt - orig.origin_x_pt,
                                        _ => x_pt,
                                    }
                                } else if let Some(xa) = fp.x_align {
                                    let ref_w = if fp.h_anchor == AnchorRelH::Page {
                                        orig.page_width_pt
                                    } else {
                                        avail_w
                                    };
                                    let raw_x = match xa {
                                        ParaAlign::Right => (ref_w - box_w).max(0.0),
                                        ParaAlign::Center => ((ref_w - box_w) * 0.5).max(0.0),
                                        _ => 0.0,
                                    };
                                    if fp.h_anchor == AnchorRelH::Page {
                                        raw_x - orig.origin_x_pt
                                    } else {
                                        raw_x
                                    }
                                } else {
                                    0.0
                                };
                                let mut fy = match fp.v_anchor {
                                    AnchorRelV::Page | AnchorRelV::TopMargin => {
                                        fp.y_pt.unwrap_or(0.0) - orig.origin_y_pt
                                    }
                                    AnchorRelV::BottomMargin => {
                                        (orig.page_height_pt - orig.margin_bottom_pt) - orig.origin_y_pt
                                            + fp.y_pt.unwrap_or(0.0)
                                    }
                                    AnchorRelV::Margin => {
                                        orig.body_top_y_pt - orig.origin_y_pt + fp.y_pt.unwrap_or(0.0)
                                    }
                                    AnchorRelV::Paragraph | AnchorRelV::Line => y + fp.y_pt.unwrap_or(0.0),
                                };
                                for line in &frame_lines {
                                    for &fid in &line.referenced_footnotes {
                                        if !referenced_fns.contains(&fid) {
                                            referenced_fns.push(fid);
                                        }
                                    }
                                    emit_line_draw_cmds(
                                        &mut ops,
                                        line,
                                        fx + shift_x,
                                        fy,
                                        settings,
                                        pool,
                                        math_measurer,
                                        field_ctx,
                                    );
                                    fy += line.height_pt;
                                }
                            }
                            continue;
                        }
                    }
                }

                // Inside a table cell, MS Word preserves explicit `space_before` on the
                // opening paragraph (`prev_meta.is_none()`) rather than suppressing it as at a page top.
                let gap = compute_inter_block_gap(prev_meta.as_ref(), meta, settings, prev_meta.is_none(), true);
                y += gap;
                let p_start = y;

                if !ir.anchored_images.is_empty() || !ir.anchored_textboxes.is_empty() {
                    for anc in &ir.anchored_images {
                        let ax = anchor_origin.map_or(anc.offset_x_pt, |orig| {
                            orig.local_x(anc.rel_h, anc.h_align, anc.width_pt, anc.offset_x_pt, avail_w)
                        });
                        let ay = if let (Some(va), Some(orig)) = (anc.v_align, anchor_origin) {
                            orig.aligned_y(anc.rel_v, va, anc.height_pt, anc.offset_y_pt, p_start)
                        } else {
                            match (anc.rel_v, anchor_origin) {
                                (AnchorRelV::Page | AnchorRelV::TopMargin, Some(orig)) => {
                                    anc.offset_y_pt - orig.origin_y_pt
                                }
                                (AnchorRelV::BottomMargin, Some(orig)) => {
                                    (orig.page_height_pt - orig.margin_bottom_pt) - orig.origin_y_pt
                                        + anc.offset_y_pt
                                }
                                (AnchorRelV::Margin, Some(orig)) => {
                                    orig.body_top_y_pt - orig.origin_y_pt + anc.offset_y_pt
                                }
                                (AnchorRelV::Page | AnchorRelV::TopMargin | AnchorRelV::Margin, None) => {
                                    anc.offset_y_pt
                                }
                                _ => p_start + anc.offset_y_pt,
                            }
                        };
                        let cmd = build_anchored_image_draw_cmd(anc, ax, ay);
                        if anc.behind_doc {
                            bg_ops.push(cmd);
                        } else {
                            ops.push(cmd);
                        }
                        if anc.wrap_mode == WrapMode::TopAndBottom
                            && matches!(anc.rel_v, AnchorRelV::Paragraph | AnchorRelV::Line)
                        {
                            let clear_y = ay + anc.height_pt + anc.dist_bottom_pt;
                            if clear_y > y {
                                y = clear_y;
                            }
                        } else if skip_floating_frames_in_flow
                            && !anc.behind_doc
                            && matches!(
                                anc.wrap_mode,
                                WrapMode::Square(_) | WrapMode::Tight(_) | WrapMode::Through(_)
                            )
                        {
                            push_polygon_float_exclusions(
                                &mut static_exclusions,
                                ax,
                                ay,
                                anc.width_pt,
                                anc.height_pt,
                                anc.dist_left_pt,
                                anc.dist_right_pt,
                                anc.dist_top_pt,
                                anc.dist_bottom_pt,
                                anc.wrap_mode,
                                &anc.wrap_polygon,
                                Some((0.0, avail_w)),
                                Some(0.0),
                            );
                        }
                    }
                    for tb in &ir.anchored_textboxes {
                        let tx = if let Some(orig) = anchor_origin {
                            orig.local_x(tb.rel_h, tb.h_align, tb.width_pt, tb.offset_x_pt, avail_w)
                        } else {
                            tb.offset_x_pt + match tb.h_align {
                                Some(ParaAlign::Center) => (avail_w - tb.width_pt) * 0.5,
                                Some(ParaAlign::Right) => avail_w - tb.width_pt,
                                _ => 0.0,
                            }
                        };
                        let ty = if let (Some(va), Some(orig)) = (tb.v_anchor_align, anchor_origin) {
                            orig.aligned_y(tb.rel_v, va, tb.height_pt, tb.offset_y_pt, p_start)
                        } else {
                            match (tb.rel_v, anchor_origin) {
                                (AnchorRelV::Page | AnchorRelV::TopMargin, Some(orig)) => {
                                    tb.offset_y_pt - orig.origin_y_pt
                                }
                                (AnchorRelV::BottomMargin, Some(orig)) => {
                                    (orig.page_height_pt - orig.margin_bottom_pt) - orig.origin_y_pt
                                        + tb.offset_y_pt
                                }
                                (AnchorRelV::Margin, Some(orig)) => {
                                    orig.body_top_y_pt - orig.origin_y_pt + tb.offset_y_pt
                                }
                                _ => p_start + tb.offset_y_pt,
                            }
                        };
                        let (mut tb_cmds, _) = render_anchored_textbox_cmds(
                            tb,
                            tx,
                            ty,
                            settings,
                            pool,
                            math_measurer,
                            field_ctx,
                        );
                        if tb.behind_doc {
                            bg_ops.append(&mut tb_cmds);
                        } else {
                            ops.append(&mut tb_cmds);
                            if skip_floating_frames_in_flow
                                && matches!(
                                    tb.wrap_mode,
                                    WrapMode::Square(_) | WrapMode::Tight(_) | WrapMode::Through(_)
                                )
                            {
                                push_polygon_float_exclusions(
                                    &mut static_exclusions,
                                    tx,
                                    ty,
                                    tb.width_pt,
                                    tb.height_pt,
                                    tb.dist_left_pt,
                                    tb.dist_right_pt,
                                    tb.dist_top_pt,
                                    tb.dist_bottom_pt,
                                    tb.wrap_mode,
                                    &tb.wrap_polygon,
                                    Some((0.0, avail_w)),
                                    Some(0.0),
                                );
                            }
                        }
                    }
                }

                let joins_prev_bdr = prev_para_borders
                    .is_some_and(|pb| pb == ir.borders && pb != BoxBorders::default());
                let joins_next_bdr = prepared.get(b_idx + 1).is_some_and(|nb| {
                    matches!(nb, PreparedBlock::Paragraph { ir: next_ir, .. } if next_ir.borders == ir.borders && next_ir.borders != BoxBorders::default())
                });
                if joins_prev_bdr {
                    if let Some(bt) = ir.borders.between {
                        y += bt.width_pt + 2.0 * bt.space_pt;
                        emit_paragraph_between_border(&mut ops, ir, 0.0, avail_w, y);
                    }
                } else if let Some(tb) = ir.borders.top {
                    y += tb.space_pt + tb.width_pt;
                }
                let lines_start = y;
                let has_static_para_content = !ir.inlines.is_empty() || ir.list_marker.is_some();
                let wrapped_static_lines = if !static_exclusions.is_empty() && has_static_para_content {
                    Some(layout_paragraph_lines_with_floats(
                        ir,
                        0.0,
                        avail_w,
                        y,
                        f64::INFINITY,
                        &static_exclusions,
                        settings,
                        pool,
                        math_measurer,
                        field_ctx,
                    ))
                } else {
                    None
                };
                let eff_lines: &[LaidOutLine] = wrapped_static_lines.as_deref().unwrap_or(lines.as_slice());
                let hf_any_line_rev = eff_lines.iter().any(|l| l.has_revision);
                for (l_idx, line) in eff_lines.iter().enumerate() {
                    y += line.y_skip_before_pt;
                    if let Some(max_h) = clip_max_h {
                        if (b_idx > 0 || l_idx > 0) && y >= max_h - 0.5 {
                            break;
                        }
                    }
                    for &fid in &line.referenced_footnotes {
                        if !referenced_fns.contains(&fid) {
                            referenced_fns.push(fid);
                        }
                    }
                    if ir.has_change_bar
                        && (ir.has_para_level_change_bar || line.has_revision || !hf_any_line_rev)
                    {
                        if let Some(bar_x) = change_bar_x_rel {
                            ops.push(DrawCmd::FillRect {
                                x: bar_x - 0.375,
                                y,
                                w: 0.75,
                                h: line.height_pt,
                                color: RgbColor::BLACK,
                            });
                        }
                    }
                    if let Some(bg) = ir.bg_color {
                        let bx = ir.ind_left_pt;
                        let bw = (avail_w - ir.ind_left_pt - ir.ind_right_pt).max(1.0);
                        ops.push(DrawCmd::FillRect {
                            x: bx,
                            y,
                            w: bw,
                            h: line.height_pt,
                            color: bg,
                        });
                    }
                    emit_line_draw_cmds(
                        &mut ops,
                        line,
                        0.0,
                        y,
                        settings,
                        pool,
                        math_measurer,
                        field_ctx,
                    );
                    y += line.height_pt;
                }
                if ir.borders != BoxBorders::default() {
                    emit_paragraph_box_decorations(
                        &mut ops,
                        ir,
                        0.0,
                        avail_w,
                        lines_start,
                        y - lines_start,
                        !joins_prev_bdr,
                        !joins_next_bdr,
                    );
                    if !joins_next_bdr {
                        if let Some(bb) = ir.borders.bottom {
                            y += bb.space_pt + bb.width_pt;
                        }
                    }
                }
                prev_meta = Some(meta.clone());
                prev_para_borders = Some(ir.borders);
            }
            PreparedBlock::Table { table, meta, .. } => {
                // Tables containing `<w:framePr>` cells (e.g. positioned title-block stamp frames)
                // and non-text-anchored floating tables inside headers/footers do not occupy
                // vertical flow space in MS Word.
                if skip_floating_frames_in_flow {
                    if table.has_cell_frame_pr {
                        if let (Some(orig), Some(fp)) = (anchor_origin, table.cell_frame_pr) {
                            let local_x = orig.local_x(
                                fp.h_anchor,
                                fp.x_align,
                                table.total_width_pt,
                                fp.x_pt.unwrap_or(if fp.x_align.is_some() {
                                    0.0
                                } else {
                                    table.table_x_offset
                                }),
                                avail_w,
                            );
                            let abs_y = resolve_anchor_y(
                                fp.v_anchor,
                                fp.y_pt.unwrap_or(0.0),
                                fp.y_align,
                                table.total_height_pt,
                                orig.page_height_pt,
                                orig.body_top_y_pt,
                                orig.margin_bottom_pt,
                                orig.body_top_y_pt,
                                (orig.page_height_pt - orig.margin_bottom_pt)
                                    .max(orig.body_top_y_pt + 48.0),
                                orig.origin_y_pt + y,
                            );
                            let _ = emit_static_rows_slice(
                                &mut ops,
                                &table.rows,
                                local_x,
                                abs_y - orig.origin_y_pt,
                                change_bar_x_rel,
                            );
                        }
                        continue;
                    }
                    if let Some(fp) = table.floating {
                        let is_flow_banner =
                            fp.vert_anchor == AnchorRelV::Paragraph && fp.y_spec.is_none();
                        if !is_flow_banner {
                            if let Some(orig) = anchor_origin {
                                let local_x = orig.local_x(
                                    fp.horz_anchor,
                                    fp.x_spec,
                                    table.total_width_pt,
                                    fp.tblp_x_pt.unwrap_or(if fp.x_spec.is_some() {
                                        0.0
                                    } else {
                                        table.table_x_offset
                                    }),
                                    avail_w,
                                );
                                let abs_y = resolve_anchor_y(
                                    fp.vert_anchor,
                                    fp.tblp_y_pt.unwrap_or(0.0),
                                    fp.y_spec,
                                    table.total_height_pt,
                                    orig.page_height_pt,
                                    orig.body_top_y_pt,
                                    orig.margin_bottom_pt,
                                    orig.body_top_y_pt,
                                    (orig.page_height_pt - orig.margin_bottom_pt)
                                        .max(orig.body_top_y_pt + 48.0),
                                    orig.origin_y_pt + y,
                                );
                                let _ = emit_static_table_cmds(
                                    &mut bg_ops,
                                    table,
                                    local_x,
                                    abs_y - orig.origin_y_pt,
                                );
                            }
                            continue;
                        } else if let Some(tblp_y) = fp.tblp_y_pt.filter(|&v| v < -0.5) {
                            let gap = compute_inter_block_gap(
                                prev_meta.as_ref(),
                                meta,
                                settings,
                                prev_meta.is_none(),
                                false,
                            );
                            y += gap;
                            let min_rel_y = if hf_origin_y_pt > 0.0 {
                                -hf_origin_y_pt
                            } else {
                                tblp_y
                            };
                            let draw_y = (y + tblp_y).max(min_rel_y);
                            let rel_x = if let Some(orig) = anchor_origin {
                                orig.local_x(
                                    fp.horz_anchor,
                                    fp.x_spec,
                                    table.total_width_pt,
                                    fp.tblp_x_pt.unwrap_or(if fp.x_spec.is_some() {
                                        0.0
                                    } else {
                                        table.table_x_offset
                                    }),
                                    avail_w,
                                )
                            } else {
                                0.0
                            };
                            for row in &table.rows {
                                for &fid in &row.referenced_footnotes {
                                    if !referenced_fns.contains(&fid) {
                                        referenced_fns.push(fid);
                                    }
                                }
                            }
                            let h = emit_static_rows_slice(&mut ops, &table.rows, rel_x, draw_y, change_bar_x_rel);
                            y = (draw_y + h).max(y);
                            prev_meta = Some(meta.clone());
                            prev_para_borders = None;
                            continue;
                        }
                    }
                }
                let gap = compute_inter_block_gap(prev_meta.as_ref(), meta, settings, prev_meta.is_none(), false);
                y += gap;
                for row in &table.rows {
                    for &fid in &row.referenced_footnotes {
                        if !referenced_fns.contains(&fid) {
                            referenced_fns.push(fid);
                        }
                    }
                }
                // In MS Word, a header/footer flow table's compound outer top and bottom border
                // strokes (`double`/`triple`/`thickThin*`/`thinThick*`) stay inside the header
                // extent rather than bleeding above `header_y` or overlapping the body below.
                let (hf_outer_top_pad, hf_outer_bot_pad) =
                    if skip_floating_frames_in_flow && anchor_origin.is_none() {
                        let first_auto = table.rows.first().is_some_and(|r| {
                            !matches!(r.height_rule, RowHeightRule::Exact(_))
                                && r.cell_spacing_pt <= 0.0
                        });
                        let last_auto = table.rows.last().is_some_and(|r| {
                            !matches!(r.height_rule, RowHeightRule::Exact(_))
                                && r.cell_spacing_pt <= 0.0
                        });
                        (
                            if first_auto && table.outer_top_compound_bdr_pt > 1.0 {
                                0.5 * table.outer_top_compound_bdr_pt
                            } else {
                                0.0
                            },
                            if last_auto && table.outer_bottom_compound_bdr_pt > 1.0 {
                                0.5 * table.outer_bottom_compound_bdr_pt
                            } else {
                                0.0
                            },
                        )
                    } else {
                        (0.0, 0.0)
                    };
                y += hf_outer_top_pad;
                let h = emit_static_rows_slice(
                    &mut ops,
                    &table.rows,
                    table.table_x_offset,
                    y,
                    change_bar_x_rel,
                );
                y += h + hf_outer_bot_pad;
                if skip_floating_frames_in_flow && anchor_origin.is_none() {
                    // In MS Word, a header/footer table with `trHeight hRule="exact"` rows
                    // adds its horizontal border stroke thicknesses to the header's vertical
                    // extent so body text starts below the bottom border ink.
                    let mut exact_bdr_extra = 0.0f64;
                    for (ri, row) in table.rows.iter().enumerate() {
                        if !matches!(row.height_rule, RowHeightRule::Exact(_))
                            || row.cell_spacing_pt > 0.0
                        {
                            continue;
                        }
                        if ri == 0 {
                            let top_b = row
                                .cells
                                .iter()
                                .filter_map(|c| c.borders.top.map(|b| b.width_pt))
                                .fold(0.0_f64, f64::max);
                            exact_bdr_extra += top_b;
                        }
                        let bot_b = row
                            .cells
                            .iter()
                            .filter_map(|c| c.borders.bottom.map(|b| b.width_pt))
                            .fold(0.0_f64, f64::max);
                        exact_bdr_extra += bot_b;
                    }
                    y += exact_bdr_extra;
                }
                prev_meta = Some(meta.clone());
                prev_para_borders = None;
            }
        }
    }
    if let Some(pm) = prev_meta {
        if !pm.after_auto && !pm.contextual_spacing && pm.space_after_pt > 0.0 {
            y += pm.space_after_pt;
        }
    }
    (ops, y.max(max_frame_bottom), bg_ops, referenced_fns)
}

#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_arguments)]
fn resolve_anchor_x(
    rel_h: AnchorRelH,
    offset_x_pt: f64,
    h_align: Option<ParaAlign>,
    obj_w: f64,
    page_w: f64,
    bind_ml: f64,
    bind_mr: f64,
    col_x: f64,
    col_w: f64,
    is_even_mirrored: bool,
) -> f64 {
    let eff_rel = match rel_h {
        AnchorRelH::InsideMargin => {
            if is_even_mirrored {
                AnchorRelH::RightMargin
            } else {
                AnchorRelH::LeftMargin
            }
        }
        AnchorRelH::OutsideMargin => {
            if is_even_mirrored {
                AnchorRelH::LeftMargin
            } else {
                AnchorRelH::RightMargin
            }
        }
        other => other,
    };
    let (origin, ref_w) = match eff_rel {
        AnchorRelH::Page => (0.0, page_w),
        AnchorRelH::Margin => (bind_ml, (page_w - bind_ml - bind_mr).max(36.0)),
        AnchorRelH::LeftMargin | AnchorRelH::InsideMargin => (0.0, bind_ml.max(12.0)),
        AnchorRelH::RightMargin | AnchorRelH::OutsideMargin => (page_w - bind_mr, bind_mr.max(12.0)),
        AnchorRelH::Column => {
            if h_align.is_none()
                && col_x > bind_ml + 1.0
                && col_x + offset_x_pt + obj_w > page_w + 1.0
            {
                (bind_ml, (page_w - bind_ml - bind_mr).max(36.0))
            } else {
                (col_x, col_w)
            }
        }
    };
    if let Some(al) = h_align {
        match al {
            ParaAlign::Center => origin + (ref_w - obj_w) * 0.5 + offset_x_pt,
            ParaAlign::Right => origin + (ref_w - obj_w) + offset_x_pt,
            _ => origin + offset_x_pt,
        }
    } else {
        origin + offset_x_pt
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_anchor_y(
    rel_v: AnchorRelV,
    offset_y_pt: f64,
    v_align: Option<CellVAlign>,
    obj_h: f64,
    page_h: f64,
    mar_top: f64,
    mar_bottom: f64,
    body_top_y: f64,
    body_bottom_y: f64,
    para_start_y: f64,
) -> f64 {
    let (origin, ref_h) = match rel_v {
        AnchorRelV::Page => (0.0, page_h),
        AnchorRelV::TopMargin => (0.0, mar_top.max(12.0)),
        AnchorRelV::BottomMargin => (page_h - mar_bottom, mar_bottom.max(12.0)),
        AnchorRelV::Margin => (body_top_y, (body_bottom_y - body_top_y).max(36.0)),
        AnchorRelV::Paragraph | AnchorRelV::Line => {
            return para_start_y + offset_y_pt;
        }
    };
    if let Some(al) = v_align {
        match al {
            CellVAlign::Center => origin + (ref_h - obj_h) * 0.5 + offset_y_pt,
            CellVAlign::Bottom => origin + (ref_h - obj_h) + offset_y_pt,
            CellVAlign::Top => origin + offset_y_pt,
        }
    } else {
        origin + offset_y_pt
    }
}

enum AnchorFilter<'a> {
    ByBreak(bool),
    ExcludeOverflow { imgs: &'a [usize], tbs: &'a [usize] },
    OnlyOverflow { imgs: &'a [usize], tbs: &'a [usize] },
}

#[allow(clippy::too_many_arguments)]
fn place_paragraph_anchors(
    ir: &ParagraphIR,
    filter: AnchorFilter<'_>,
    sec: &SectionIR,
    bind_ml: f64,
    bind_mr: f64,
    col_x: f64,
    col_w: f64,
    is_even_mirrored: bool,
    body_top_y: f64,
    body_bottom_y: f64,
    para_box_top_y: f64,
    para_start_y: f64,
    cur_page_num: usize,
    page: &mut LaidOutPage,
    page_exclusions: &mut Vec<FloatExclusion>,
    page_anchor_boxes: &mut Vec<(usize, f64, f64, f64, f64, bool)>,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
) {
    enum AnchorItem<'a> {
        Img(&'a AnchoredImageIR),
        Tb(&'a AnchoredTextBoxIR),
    }
    let mut anchor_items: Vec<(u32, usize, AnchorItem<'_>)> = Vec::with_capacity(
        ir.anchored_images.len() + ir.anchored_textboxes.len(),
    );
    for (i, anc) in ir.anchored_images.iter().enumerate() {
        let include = match filter {
            AnchorFilter::ByBreak(only_after) => anc.after_page_break == only_after,
            AnchorFilter::ExcludeOverflow { imgs, .. } => {
                !anc.after_page_break && !imgs.contains(&i)
            }
            AnchorFilter::OnlyOverflow { imgs, .. } => imgs.contains(&i),
        };
        if include {
            anchor_items.push((anc.relative_height, i, AnchorItem::Img(anc)));
        }
    }
    let tb_base = ir.anchored_images.len();
    for (i, tb) in ir.anchored_textboxes.iter().enumerate() {
        let include = match filter {
            AnchorFilter::ByBreak(only_after) => tb.after_page_break == only_after,
            AnchorFilter::ExcludeOverflow { tbs, .. } => {
                !tb.after_page_break && !tbs.contains(&i)
            }
            AnchorFilter::OnlyOverflow { tbs, .. } => tbs.contains(&i),
        };
        if include {
            anchor_items.push((tb.relative_height, tb_base + i, AnchorItem::Tb(tb)));
        }
    }
    anchor_items.sort_by_key(|&(z, idx, _)| (z, idx));

    for (_, _, item) in anchor_items {
        match item {
            AnchorItem::Img(anc) => {
                let is_rotated = anc.rotation_deg.abs() > 0.05
                    && (anc.rotation_deg - 360.0).abs() > 0.05;
                let (vis_w, vis_h) = if is_rotated {
                    let rad = anc.rotation_deg.to_radians();
                    let c = rad.cos().abs();
                    let s = rad.sin().abs();
                    (
                        anc.width_pt * c + anc.height_pt * s,
                        anc.width_pt * s + anc.height_pt * c,
                    )
                } else {
                    (anc.width_pt, anc.height_pt)
                };
                let mut ax = if is_rotated && anc.h_align.is_some() {
                    let vis_x = resolve_anchor_x(
                        anc.rel_h,
                        anc.offset_x_pt,
                        anc.h_align,
                        vis_w,
                        sec.page_width_pt,
                        bind_ml,
                        bind_mr,
                        col_x,
                        col_w,
                        is_even_mirrored,
                    );
                    vis_x - (anc.width_pt - vis_w) * 0.5
                } else {
                    resolve_anchor_x(
                        anc.rel_h,
                        anc.offset_x_pt,
                        anc.h_align,
                        anc.width_pt,
                        sec.page_width_pt,
                        bind_ml,
                        bind_mr,
                        col_x,
                        col_w,
                        is_even_mirrored,
                    )
                };
                let v_origin = if anc.rel_v == AnchorRelV::Paragraph {
                    para_box_top_y
                } else {
                    para_start_y
                };
                let mut ay = if is_rotated && anc.v_align.is_some() {
                    let vis_y = resolve_anchor_y(
                        anc.rel_v,
                        anc.offset_y_pt,
                        anc.v_align,
                        vis_h,
                        sec.page_height_pt,
                        sec.margins.top_pt,
                        sec.margins.bottom_pt,
                        body_top_y,
                        body_bottom_y,
                        v_origin,
                    );
                    vis_y - (anc.height_pt - vis_h) * 0.5
                } else {
                    resolve_anchor_y(
                        anc.rel_v,
                        anc.offset_y_pt,
                        anc.v_align,
                        anc.height_pt,
                        sec.page_height_pt,
                        sec.margins.top_pt,
                        sec.margins.bottom_pt,
                        body_top_y,
                        body_bottom_y,
                        v_origin,
                    )
                };
                if anc.behind_doc
                    && anc.wrap_mode != WrapMode::None
                    && matches!(anc.rel_v, AnchorRelV::Paragraph | AnchorRelV::Line)
                    && anc.offset_y_pt > 0.0
                    && v_origin + anc.height_pt <= body_bottom_y + 1.0
                    && ay + anc.height_pt > body_bottom_y + 1.0
                {
                    ay = (body_bottom_y - anc.height_pt).max(v_origin);
                }
                if anc.wrap_mode == WrapMode::TopAndBottom
                    && !anc.behind_doc
                    && anc.rel_v == AnchorRelV::Paragraph
                    && anc.offset_y_pt < 0.0
                    && anc.height_pt >= (body_bottom_y - body_top_y) * 0.85
                {
                    ay = ay.max(body_top_y);
                }
                if !anc.behind_doc
                    && anc.wrap_mode != WrapMode::None
                    && matches!(anc.rel_v, AnchorRelV::Paragraph | AnchorRelV::Line)
                {
                    let margin_right_edge = sec.page_width_pt - bind_mr;
                    let can_shift_horiz = anc.wrap_mode != WrapMode::TopAndBottom;
                    for _ in 0..8 {
                        let mut pushed = false;
                        let (x0, y0, x1, y1) = anchored_image_visual_aabb(
                            ax,
                            ay,
                            anc.width_pt,
                            anc.height_pt,
                            anc.rotation_deg,
                        );
                        for &(bp, bx0, by0, bx1, by1, b_ov) in page_anchor_boxes.iter() {
                            if bp != cur_page_num || (anc.allow_overlap && b_ov) {
                                continue;
                            }
                            if x0 < bx1 - 0.5
                                && x1 > bx0 + 0.5
                                && y0 < by1 - 0.5
                                && y1 > by0 + 0.5
                            {
                                // ECMA-376 §20.4.2.3: MS Word resolves `allowOverlap="0"`
                                // collisions horizontally to the right of the earlier float when
                                // the object still fits within the margin box, falling back to
                                // downward displacement otherwise.
                                let next_ax = ax + (bx1 - x0);
                                let box_w = x1 - x0;
                                if can_shift_horiz
                                    && next_ax > ax + 0.5
                                    && next_ax + box_w <= margin_right_edge + 0.5
                                {
                                    ax = next_ax;
                                    pushed = true;
                                } else {
                                    let next_ay = ay + (by1 - y0) + anc.dist_top_pt.max(0.5);
                                    if next_ay + anc.height_pt <= sec.page_height_pt {
                                        ay = next_ay;
                                        pushed = true;
                                    }
                                }
                                break;
                            }
                        }
                        if !pushed {
                            break;
                        }
                    }
                    let (x0, y0, x1, y1) = anchored_image_visual_aabb(
                        ax,
                        ay,
                        anc.width_pt,
                        anc.height_pt,
                        anc.rotation_deg,
                    );
                    page_anchor_boxes.push((
                        cur_page_num,
                        x0,
                        y0,
                        x1,
                        y1 + anc.dist_bottom_pt,
                        anc.allow_overlap,
                    ));
                }
                let cmd = build_anchored_image_draw_cmd(anc, ax, ay);
                if anc.behind_doc {
                    page.bg_ops.push(cmd);
                } else {
                    page.fg_ops.push(cmd);
                }
                if anc.wrap_mode != WrapMode::None {
                    let (ex_x0, ex_y0, ex_x1, ex_y1) =
                        anchored_image_visual_aabb(ax, ay, anc.width_pt, anc.height_pt, anc.rotation_deg);
                    let is_full_page_cover = !ir.inlines.is_empty()
                        && (ex_x1 - ex_x0) >= sec.page_width_pt * 0.90
                        && (ex_y1 - ex_y0) >= sec.page_height_pt * 0.95;
                    if !is_full_page_cover {
                        let use_poly = if anc.rotation_deg.abs() > 0.05
                            && (anc.rotation_deg - 360.0).abs() > 0.05
                        {
                            &[][..]
                        } else {
                            &anc.wrap_polygon[..]
                        };
                        push_polygon_float_exclusions(
                            page_exclusions,
                            ex_x0,
                            ex_y0,
                            ex_x1 - ex_x0,
                            ex_y1 - ex_y0,
                            anc.dist_left_pt,
                            anc.dist_right_pt,
                            anc.dist_top_pt,
                            anc.dist_bottom_pt,
                            anc.wrap_mode,
                            use_poly,
                            None,
                            None,
                        );
                    }
                }
            }
            AnchorItem::Tb(tb) => {
                let mut tx = resolve_anchor_x(
                    tb.rel_h,
                    tb.offset_x_pt,
                    tb.h_align,
                    tb.width_pt,
                    sec.page_width_pt,
                    bind_ml,
                    bind_mr,
                    col_x,
                    col_w,
                    is_even_mirrored,
                );
                let v_origin = if tb.rel_v == AnchorRelV::Paragraph {
                    para_box_top_y
                } else {
                    para_start_y
                };
                let mut ty = resolve_anchor_y(
                    tb.rel_v,
                    tb.offset_y_pt,
                    tb.v_anchor_align,
                    tb.height_pt,
                    sec.page_height_pt,
                    sec.margins.top_pt,
                    sec.margins.bottom_pt,
                    body_top_y,
                    body_bottom_y,
                    v_origin,
                );
                if !tb.behind_doc
                    && tb.wrap_mode != WrapMode::None
                    && matches!(tb.rel_v, AnchorRelV::Paragraph | AnchorRelV::Line)
                {
                    let est_tb_h = tb.height_pt.max(12.0);
                    let margin_right_edge = sec.page_width_pt - bind_mr;
                    let can_shift_horiz = tb.wrap_mode != WrapMode::TopAndBottom;
                    for _ in 0..8 {
                        let mut pushed = false;
                        for &(bp, bx0, by0, bx1, by1, b_ov) in page_anchor_boxes.iter() {
                            if bp != cur_page_num || (tb.allow_overlap && b_ov) {
                                continue;
                            }
                            if tx < bx1 - 0.5
                                && tx + tb.width_pt > bx0 + 0.5
                                && ty < by1 - 0.5
                                && ty + est_tb_h > by0 + 0.5
                            {
                                if can_shift_horiz
                                    && bx1 > tx + 0.5
                                    && bx1 + tb.width_pt <= margin_right_edge + 0.5
                                {
                                    tx = bx1;
                                    pushed = true;
                                } else {
                                    let next_ty = by1 + tb.dist_top_pt.max(0.5);
                                    if next_ty + est_tb_h <= sec.page_height_pt {
                                        ty = next_ty;
                                        pushed = true;
                                    }
                                }
                                break;
                            }
                        }
                        if !pushed {
                            break;
                        }
                    }
                }
                let (mut tb_cmds, box_h) = render_anchored_textbox_cmds(
                    tb,
                    tx,
                    ty,
                    settings,
                    pool,
                    math_measurer,
                    None,
                );
                if !tb.behind_doc
                    && tb.wrap_mode != WrapMode::None
                    && matches!(tb.rel_v, AnchorRelV::Paragraph | AnchorRelV::Line)
                {
                    let wrap_h = if tb.height_pt >= 0.45 { tb.height_pt } else { box_h };
                    page_anchor_boxes.push((
                        cur_page_num,
                        tx,
                        ty,
                        tx + tb.width_pt,
                        ty + wrap_h + tb.dist_bottom_pt,
                        tb.allow_overlap,
                    ));
                }
                if tb.behind_doc {
                    let is_full_page_backdrop = tb.blocks.is_empty()
                        && tb.width_pt >= sec.page_width_pt * 0.9
                        && tb.height_pt >= sec.page_height_pt * 0.9;
                    if is_full_page_backdrop {
                        tb_cmds.append(&mut page.bg_ops);
                        page.bg_ops = tb_cmds;
                    } else {
                        page.bg_ops.append(&mut tb_cmds);
                    }
                } else {
                    page.fg_ops.append(&mut tb_cmds);
                }
                if tb.wrap_mode != WrapMode::None {
                    let wrap_h = if tb.height_pt >= 0.45 {
                        tb.height_pt
                    } else {
                        box_h
                    };
                    push_polygon_float_exclusions(
                        page_exclusions,
                        tx,
                        ty,
                        tb.width_pt,
                        wrap_h,
                        tb.dist_left_pt,
                        tb.dist_right_pt,
                        tb.dist_top_pt,
                        tb.dist_bottom_pt,
                        tb.wrap_mode,
                        &tb.wrap_polygon,
                        None,
                        None,
                    );
                }
            }
        }
    }
}

/// Decompose a `<wp:wrapPolygon>` contour for `WrapMode::Tight` / `WrapMode::Through` floats
/// into horizontal `FloatExclusion` strips; falls back to the bounding box for rectangular floats.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_polygon_float_exclusions(
    out: &mut Vec<FloatExclusion>,
    ax: f64,
    ay: f64,
    w: f64,
    h: f64,
    dist_l: f64,
    dist_r: f64,
    dist_t: f64,
    dist_b: f64,
    wrap_mode: WrapMode,
    wrap_polygon: &[(f64, f64)],
    clamp_x: Option<(f64, f64)>,
    clamp_y_min: Option<f64>,
) {
    let push_box = |out: &mut Vec<FloatExclusion>, mut xl: f64, mut xr: f64, mut yt: f64, yb: f64| {
        if let Some((min_x, max_x)) = clamp_x {
            xl = xl.max(min_x);
            xr = xr.min(max_x);
        }
        if let Some(min_y) = clamp_y_min {
            yt = yt.max(min_y);
        }
        if xr > xl + 0.45 && yb > yt + 0.45 {
            out.push(FloatExclusion {
                x_left_pt: xl,
                x_right_pt: xr,
                y_top_pt: yt,
                y_bottom_pt: yb,
                wrap_mode,
            });
        }
    };

    if !matches!(wrap_mode, WrapMode::Tight(_) | WrapMode::Through(_))
        || wrap_polygon.len() < 3
        || w <= 0.5
        || h <= 0.5
    {
        push_box(out, ax - dist_l, ax + w + dist_r, ay - dist_t, ay + h + dist_b);
        return;
    }

    let pts: Vec<(f64, f64)> = wrap_polygon
        .iter()
        .map(|&(ux, uy)| (ax + ux * w, ay + uy * h))
        .collect();
    let mut ys: Vec<f64> = pts.iter().map(|p| p.1).collect();
    ys.sort_by(|a, b| a.total_cmp(b));
    let mut uniq_ys: Vec<f64> = Vec::with_capacity(ys.len() * 2);
    for y in ys {
        if uniq_ys.last().is_none_or(|&prev| (y - prev).abs() > 0.25) {
            uniq_ys.push(y);
        }
    }
    if uniq_ys.len() < 2 {
        push_box(out, ax - dist_l, ax + w + dist_r, ay - dist_t, ay + h + dist_b);
        return;
    }

    // Subdivide tall vertical bands so sloped and concave polygon edges track line-by-line
    // wrapping accurately via even-odd scanline intersection.
    let mut band_ys: Vec<f64> = Vec::with_capacity(uniq_ys.len() * 2);
    band_ys.push(uniq_ys[0]);
    for win in uniq_ys.windows(2) {
        let (y0, y1) = (win[0], win[1]);
        let dy = y1 - y0;
        if dy > 8.0 {
            let steps = (dy / 6.0).ceil() as usize;
            for s in 1..steps {
                band_ys.push(y0 + dy * (s as f64 / steps as f64));
            }
        }
        band_ys.push(y1);
    }

    let n = pts.len();
    let is_through = matches!(wrap_mode, WrapMode::Through(_));
    let mut band_strips: Vec<(f64, f64, Vec<(f64, f64)>)> = Vec::new();
    let mut xs_buf: Vec<f64> = Vec::with_capacity(16);
    for win in band_ys.windows(2) {
        let (y0, y1) = (win[0], win[1]);
        let band_h = y1 - y0;
        if band_h < 0.25 {
            continue;
        }
        let eps = (band_h * 0.05).min(0.05);
        let sample_ys = [y0 + eps, 0.5 * (y0 + y1), y1 - eps];
        let mut raw_spans: Vec<(f64, f64)> = Vec::new();
        let mut odd_crossing = false;
        for &sy in &sample_ys {
            xs_buf.clear();
            for i in 0..n {
                let (x0, py0) = pts[i];
                let (x1, py1) = pts[(i + 1) % n];
                // Half-open vertical crossing test avoids double-counting vertices.
                if (py0 <= sy && sy < py1) || (py1 <= sy && sy < py0) {
                    let t = (sy - py0) / (py1 - py0);
                    xs_buf.push(x0 + (x1 - x0) * t);
                }
            }
            if xs_buf.len() >= 2 && xs_buf.len() % 2 == 0 {
                xs_buf.sort_by(|a, b| a.total_cmp(b));
                for pair in xs_buf.chunks_exact(2) {
                    if pair[1] > pair[0] + 0.05 {
                        raw_spans.push((pair[0] - dist_l, pair[1] + dist_r));
                    }
                }
            } else if xs_buf.len() % 2 == 1 {
                odd_crossing = true;
            }
        }

        let mut merged: Vec<(f64, f64)> = Vec::new();
        if !raw_spans.is_empty() && !odd_crossing {
            raw_spans.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
            for (xl, xr) in raw_spans {
                if let Some(last) = merged.last_mut() {
                    if xl <= last.1 + 0.25 {
                        last.1 = last.1.max(xr);
                        continue;
                    }
                }
                merged.push((xl, xr));
            }
            if !is_through && merged.len() > 1 {
                let lo = merged.first().unwrap().0;
                let hi = merged.last().unwrap().1;
                merged.clear();
                merged.push((lo, hi));
            }
        } else {
            // Fallback envelope for degenerate or self-intersecting polygons.
            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            for i in 0..n {
                let (x0, py0) = pts[i];
                let (x1, py1) = pts[(i + 1) % n];
                let (ey_min, ey_max) = if py0 <= py1 { (py0, py1) } else { (py1, py0) };
                if ey_max < y0 - 1e-4 || ey_min > y1 + 1e-4 {
                    continue;
                }
                if py0 >= y0 - 1e-4 && py0 <= y1 + 1e-4 {
                    min_x = min_x.min(x0);
                    max_x = max_x.max(x0);
                }
                if py1 >= y0 - 1e-4 && py1 <= y1 + 1e-4 {
                    min_x = min_x.min(x1);
                    max_x = max_x.max(x1);
                }
                let dy = py1 - py0;
                if dy.abs() > 1e-6 {
                    for &yc in &[y0, y1] {
                        if yc >= ey_min - 1e-4 && yc <= ey_max + 1e-4 {
                            let t = ((yc - py0) / dy).clamp(0.0, 1.0);
                            let xi = x0 + (x1 - x0) * t;
                            min_x = min_x.min(xi);
                            max_x = max_x.max(xi);
                        }
                    }
                }
            }
            if min_x.is_finite() && max_x.is_finite() && max_x > min_x + 0.1 {
                merged.push((min_x - dist_l, max_x + dist_r));
            }
        }

        if merged.is_empty() {
            continue;
        }
        if let Some(last) = band_strips.last_mut() {
            if (last.1 - y0).abs() < 0.5
                && last.2.len() == merged.len()
                && last
                    .2
                    .iter()
                    .zip(merged.iter())
                    .all(|(a, b)| (a.0 - b.0).abs() < 0.25 && (a.1 - b.1).abs() < 0.25)
            {
                last.1 = y1;
                continue;
            }
        }
        band_strips.push((y0, y1, merged));
    }

    if band_strips.is_empty() {
        push_box(out, ax - dist_l, ax + w + dist_r, ay - dist_t, ay + h + dist_b);
        return;
    }

    let last_idx = band_strips.len() - 1;
    for (idx, (mut yt, mut yb, spans)) in band_strips.into_iter().enumerate() {
        if idx == 0 {
            yt -= dist_t;
        }
        if idx == last_idx {
            yb += dist_b;
        }
        for (xl, xr) in spans {
            push_box(out, xl, xr, yt, yb);
        }
    }
}

fn build_anchored_image_draw_cmd(anc: &AnchoredImageIR, ax: f64, ay: f64) -> DrawCmd {
    let draw_x = ax - anc.svg_pad_x_pt;
    let draw_y = ay - anc.svg_pad_y_pt;
    let draw_w = anc.width_pt + 2.0 * anc.svg_pad_x_pt;
    let draw_h = anc.height_pt + 2.0 * anc.svg_pad_y_pt;
    if anc.rotation_deg.abs() > 0.05 && (anc.rotation_deg - 360.0).abs() > 0.05 {
        let cx = draw_x + draw_w * 0.5;
        let cy = draw_y + draw_h * 0.5;
        DrawCmd::RotatedGroup {
            pivot_x: cx,
            pivot_y: cy,
            angle_deg: anc.rotation_deg,
            ops: vec![DrawCmd::Image {
                x: -draw_w * 0.5,
                y: -draw_h * 0.5,
                w: draw_w,
                h: draw_h,
                image_id: anc.image_id,
                crop: anc.crop,
                flip_h: anc.flip_h,
                flip_v: anc.flip_v,
                opacity: anc.opacity,
            }],
        }
    } else {
        DrawCmd::Image {
            x: draw_x,
            y: draw_y,
            w: draw_w,
            h: draw_h,
            image_id: anc.image_id,
            crop: anc.crop,
            flip_h: anc.flip_h,
            flip_v: anc.flip_v,
            opacity: anc.opacity,
        }
    }
}

fn anchored_image_visual_aabb(
    ax: f64,
    ay: f64,
    w: f64,
    h: f64,
    rotation_deg: f64,
) -> (f64, f64, f64, f64) {
    if rotation_deg.abs() > 0.05 && (rotation_deg - 360.0).abs() > 0.05 {
        let rad = rotation_deg.to_radians();
        let c = rad.cos().abs();
        let s = rad.sin().abs();
        let aabb_w = w * c + h * s;
        let aabb_h = w * s + h * c;
        let cx = ax + w * 0.5;
        let cy = ay + h * 0.5;
        (
            cx - aabb_w * 0.5,
            cy - aabb_h * 0.5,
            cx + aabb_w * 0.5,
            cy + aabb_h * 0.5,
        )
    } else {
        (ax, ay, ax + w, ay + h)
    }
}

fn render_anchored_textbox_cmds(
    tb: &AnchoredTextBoxIR,
    tx: f64,
    ty: f64,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> (Vec<DrawCmd>, f64) {
    let pad_l = tb.inset_left_pt.max(0.0);
    let pad_r = tb.inset_right_pt.max(0.0);
    let pad_t = tb.inset_top_pt.max(0.0);
    let pad_b = tb.inset_bottom_pt.max(0.0);
    let inner_w = (tb.width_pt - pad_l - pad_r).max(12.0);
    let clip_max_h = if tb.clip_vert_overflow && !tb.auto_fit_height && tb.height_pt > 0.5 {
        Some((tb.height_pt - pad_t - pad_b).max(0.0))
    } else {
        None
    };
    let (inner_ops, inner_h, inner_bg, _) = render_static_flow_blocks_inner(
        &tb.blocks,
        inner_w,
        settings,
        pool,
        math_measurer,
        field_ctx,
        None,
        false,
        None,
        0.0,
        clip_max_h,
    );
    let content_h = inner_h + pad_t + pad_b;
    let box_h = if tb.height_pt > 0.05 {
        if tb.auto_fit_height {
            tb.height_pt.max(content_h)
        } else {
            tb.height_pt
        }
    } else {
        content_h
    };
    let avail_inner_h = (box_h - pad_t - pad_b).max(0.0);
    let extra_v = match tb.v_align {
        CellVAlign::Top => 0.0,
        CellVAlign::Center => ((avail_inner_h - inner_h) * 0.5).max(0.0),
        CellVAlign::Bottom => (avail_inner_h - inner_h).max(0.0),
    };
    let mut out = Vec::with_capacity(inner_ops.len() + inner_bg.len() + 6);
    if let Some(fill) = tb.fill_color {
        out.push(DrawCmd::FillRect {
            x: tx,
            y: ty,
            w: tb.width_pt,
            h: box_h,
            color: fill,
        });
    }
    if !inner_bg.is_empty() {
        out.append(&mut translate_cmds(&inner_bg, tx + pad_l, ty + pad_t + extra_v));
    }
    out.append(&mut translate_cmds(&inner_ops, tx + pad_l, ty + pad_t + extra_v));
    if let Some(border) = tb.border {
        let x0 = tx;
        let y0 = ty;
        let x1 = tx + tb.width_pt;
        let y1 = ty + box_h;
        out.push(DrawCmd::StrokeLine {
            x1: x0,
            y1: y0,
            x2: x1,
            y2: y0,
            stroke: border,
        });
        out.push(DrawCmd::StrokeLine {
            x1: x0,
            y1: y1,
            x2: x1,
            y2: y1,
            stroke: border,
        });
        out.push(DrawCmd::StrokeLine {
            x1: x0,
            y1: y0,
            x2: x0,
            y2: y1,
            stroke: border,
        });
        out.push(DrawCmd::StrokeLine {
            x1: x1,
            y1: y0,
            x2: x1,
            y2: y1,
            stroke: border,
        });
    }
    if tb.rotation_deg.abs() > 0.05 && (tb.rotation_deg - 360.0).abs() > 0.05 && !out.is_empty() {
        let cx = tx + tb.width_pt * 0.5;
        let cy = ty + box_h * 0.5;
        let local_ops = translate_cmds(&out, -cx, -cy);
        out = vec![DrawCmd::RotatedGroup {
            pivot_x: cx,
            pivot_y: cy,
            angle_deg: tb.rotation_deg,
            ops: local_ops,
        }];
    }
    (out, box_h)
}

fn measure_story_height(
    blocks: &[BlockIR],
    avail_w: f64,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: FieldEvalContext,
    hf_origin_y_pt: f64,
) -> f64 {
    let (_, h, _, _) = render_static_flow_blocks_inner(
        blocks,
        avail_w,
        settings,
        pool,
        math_measurer,
        Some(field_ctx),
        None,
        true,
        None,
        hf_origin_y_pt,
        None,
    );
    h
}

fn compute_inter_block_gap(
    prev: Option<&BlockSpacingMeta>,
    curr: &BlockSpacingMeta,
    settings: &WordLayoutSettings,
    at_top: bool,
    preserve_top_before: bool,
) -> f64 {
    if at_top {
        if preserve_top_before && !curr.before_auto {
            return curr.space_before_pt.max(0.0);
        }
        return 0.0;
    }
    let Some(pm) = prev else {
        return 0.0;
    };

    // ECMA-376 §17.3.1.9: contextualSpacing suppresses spacing between consecutive paragraphs
    // of the same style (including two default `Normal` paragraphs where both `style_id` are `None`),
    // as well as a paragraph immediately preceding a table whose first cell opens with the same style.
    if !pm.is_table
        && curr.is_table
        && pm.contextual_spacing
        && pm.style_id.is_some()
        && pm.style_id == curr.style_id
    {
        return 0.0;
    }
    if !pm.is_table
        && !curr.is_table
        && pm.style_id == curr.style_id
        && (pm.contextual_spacing || curr.contextual_spacing)
    {
        if pm.contextual_spacing && !curr.contextual_spacing && curr.num_id.is_none() {
            return (pm.space_after_pt.max(curr.space_before_pt) - pm.space_after_pt).max(0.0);
        }
        let eff_after = if pm.contextual_spacing { 0.0 } else { pm.space_after_pt };
        let eff_before = if curr.contextual_spacing { 0.0 } else { curr.space_before_pt };
        return eff_after.max(eff_before).max(0.0);
    }

    // Auto-spacing collapses between items of the same list unless HTML paragraph
    // autospacing is disabled (`<w:doNotUseHTMLParagraphAutoSpacing/>`, ECMA-376 §17.15.3.1).
    let same_list = !pm.is_table && !curr.is_table && curr.num_id.is_some() && curr.num_id == pm.num_id;
    let eff_sa = if same_list && pm.after_auto && !settings.dont_use_html_autospacing {
        0.0
    } else {
        pm.space_after_pt.max(0.0)
    };
    let eff_sb = if same_list && curr.before_auto && !settings.dont_use_html_autospacing {
        0.0
    } else {
        curr.space_before_pt.max(0.0)
    };

    if !pm.is_table
        && !curr.is_table
        && settings.dont_use_html_autospacing
        && eff_sa > 0.05
        && eff_sb > 0.05
    {
        eff_sa + eff_sb
    } else {
        eff_sa.max(eff_sb)
    }
}

#[inline]
fn line_is_visually_empty(line: &LaidOutLine) -> bool {
    line.items
        .iter()
        .all(|(_, it)| matches!(it, PlacedInline::ReviewAnchor(_)))
}

fn lines_visual_span(lines: &[LaidOutLine]) -> f64 {
    if lines.is_empty() {
        return 0.0;
    }
    let init: f64 = lines[..lines.len() - 1].iter().map(|l| l.height_pt).sum();
    init + lines.last().unwrap().visual_height_pt
}

fn para_border_top_extent(prev_borders: Option<&BoxBorders>, cur: &BoxBorders) -> f64 {
    if prev_borders.is_some_and(|pb| *pb == *cur && *cur != BoxBorders::default()) {
        return cur.between.map_or(0.0, |b| b.width_pt + 2.0 * b.space_pt);
    }
    cur.top.map_or(0.0, |b| b.width_pt + b.space_pt)
}

fn para_border_bottom_extent(cur: &BoxBorders, next_borders: Option<&BoxBorders>) -> f64 {
    if next_borders.is_some_and(|nb| *nb == *cur && *cur != BoxBorders::default()) {
        return 0.0;
    }
    cur.bottom.map_or(0.0, |b| b.width_pt + b.space_pt)
}

fn keep_next_chain_requires_break(
    prepared: &[PreparedBlock<'_>],
    start_idx: usize,
    rem_h: f64,
    full_col_h: f64,
    settings: &WordLayoutSettings,
    include_terminal_after: bool,
) -> bool {
    let mut total = 0.0f64;
    let mut idx = start_idx;
    let mut prev: Option<&BlockSpacingMeta> = None;

    while idx < prepared.len() {
        match &prepared[idx] {
            PreparedBlock::Paragraph { ir, lines, meta, .. } => {
                if let Some(pm) = prev {
                    total += compute_inter_block_gap(Some(pm), meta, settings, false, false);
                }
                let prev_bdr = if idx > start_idx {
                    match &prepared[idx - 1] {
                        PreparedBlock::Paragraph { ir: pi, .. } => Some(&pi.borders),
                        _ => None,
                    }
                } else {
                    None
                };
                let next_bdr = prepared.get(idx + 1).and_then(|nb| match nb {
                    PreparedBlock::Paragraph { ir: ni, .. } => Some(&ni.borders),
                    _ => None,
                });
                let top_ext = para_border_top_extent(prev_bdr, &ir.borders);
                let bot_ext = para_border_bottom_extent(&ir.borders, next_bdr);
                let para_has_page_break = lines.iter().any(|l| l.ends_with_page_break);
                if ir.keep_next && !para_has_page_break && idx + 1 < prepared.len() {
                    let splittable = !ir.keep_lines
                        && ((ir.widow_control && lines.len() >= 4)
                            || (!ir.widow_control && lines.len() >= 2));
                    // If a splittable `keepNext` paragraph without `keepLines` fits its opening
                    // lines on the current column but overflows before its end, MS Word allows
                    // the natural line break inside it (keeping its tail together with `idx + 1`)
                    // instead of pushing the entire preceding `keepNext` chain to the next page.
                    if splittable {
                        let open_n = if ir.widow_control { 2 } else { 1 };
                        let open_end = total + top_ext + lines_visual_span(&lines[..open_n]);
                        let full_end = total + top_ext + lines_visual_span(lines);
                        if open_end <= rem_h + 0.05
                            && (settings.compatibility_mode >= 15 || full_end > rem_h + 0.05)
                        {
                            return false;
                        }
                    }
                    total += top_ext + lines.iter().map(|l| l.height_pt).sum::<f64>() + bot_ext;
                    prev = Some(meta);
                    idx += 1;
                    continue;
                }
                break;
            }
            PreparedBlock::Table { .. } => break,
        }
    }

    let chain_h = required_keep_next_height(prepared, start_idx, settings, include_terminal_after);
    chain_h > rem_h + 0.05 && chain_h <= full_col_h
}

fn required_keep_next_height(
    prepared: &[PreparedBlock<'_>],
    start_idx: usize,
    settings: &WordLayoutSettings,
    include_terminal_after: bool,
) -> f64 {
    let mut total = 0.0f64;
    let mut idx = start_idx;
    let mut prev: Option<&BlockSpacingMeta> = None;

    while idx < prepared.len() {
        match &prepared[idx] {
            PreparedBlock::Paragraph { ir, lines, meta, .. } => {
                if let Some(pm) = prev {
                    total += compute_inter_block_gap(Some(pm), meta, settings, false, false);
                }
                let prev_bdr = if idx > start_idx {
                    match &prepared[idx - 1] {
                        PreparedBlock::Paragraph { ir: pi, .. } => Some(&pi.borders),
                        _ => None,
                    }
                } else {
                    None
                };
                let next_bdr = prepared.get(idx + 1).and_then(|nb| match nb {
                    PreparedBlock::Paragraph { ir: ni, .. } => Some(&ni.borders),
                    _ => None,
                });
                let top_ext = para_border_top_extent(prev_bdr, &ir.borders);
                let bot_ext = para_border_bottom_extent(&ir.borders, next_bdr);
                let para_has_page_break = lines.iter().any(|l| l.ends_with_page_break);
                if ir.keep_next && !para_has_page_break && idx + 1 < prepared.len() {
                    total += top_ext + lines.iter().map(|l| l.height_pt).sum::<f64>() + bot_ext;
                    prev = Some(meta);
                    idx += 1;
                    continue;
                }
                // Terminal target of `keep_next` chain: require its opening 1, 2, or 3 (`widow_control`) lines.
                let need_lines = if ir.keep_lines {
                    lines.len()
                } else if ir.widow_control && lines.len() == 3 {
                    3
                } else if ir.widow_control && lines.len() >= 2 {
                    2
                } else {
                    1.min(lines.len())
                };
                total += top_ext + lines_visual_span(&lines[..need_lines]);
                if need_lines == lines.len() {
                    total += bot_ext;
                    if include_terminal_after
                        && settings.use_fe_layout
                        && !ir.after_auto
                        && !ir.bidi
                        && matches!(ir.line_spacing, LineSpacingRule::Exact(_))
                    {
                        total += meta.space_after_pt.max(0.0);
                    }
                }
                break;
            }
            PreparedBlock::Table { table, meta, .. } => {
                if let Some(pm) = prev {
                    total += compute_inter_block_gap(Some(pm), meta, settings, false, false);
                }
                let header_cnt = table.rows.iter().take_while(|r| r.is_header).count();
                let mut r_i = 0usize;
                if header_cnt > 0 && table.rows.len() > header_cnt {
                    total += table.rows[..header_cnt]
                        .iter()
                        .map(|r| r.height_pt)
                        .sum::<f64>();
                    let opening_header_satisfies = settings.compatibility_mode <= 14
                        && table.floating.is_none()
                        && table.rows[..header_cnt]
                            .iter()
                            .all(|r| r.height_rule == RowHeightRule::Auto)
                        && !table.rows[header_cnt - 1].keep_with_next;
                    if opening_header_satisfies {
                        break;
                    }
                    r_i = header_cnt;
                }
                while r_i < table.rows.len() {
                    let row = &table.rows[r_i];
                    if row.keep_with_next && r_i + 1 < table.rows.len() {
                        // When a preceding keep-next paragraph (e.g. a table caption) anchors
                        // onto a splittable multi-line opening row, MS Word allows the row to
                        // start with its first line on the current page while keeping the row's
                        // trailing line together with the following row.
                        if idx > start_idx
                            && r_i == 0
                            && !row.cant_split
                            && !row.is_header
                            && min_row_opening_height(row) < row.height_pt - 1.0
                        {
                            total += min_row_opening_height(row);
                            break;
                        }
                        total += row.height_pt;
                        r_i += 1;
                    } else {
                        total += if row.cant_split
                            || row.is_header
                            || matches!(row.height_rule, RowHeightRule::Exact(_))
                        {
                            row.height_pt
                        } else if let RowHeightRule::AtLeast(min_h) = row.height_rule {
                            min_row_opening_height(row).max(min_h.min(row.height_pt))
                        } else {
                            min_row_opening_height(row)
                        };
                        break;
                    }
                }
                break;
            }
        }
    }
    total
}

#[allow(clippy::too_many_arguments)]
fn emit_line_draw_cmds(
    ops: &mut Vec<DrawCmd>,
    line: &LaidOutLine,
    origin_x: f64,
    line_top_y: f64,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) {
    let baseline_y = line_top_y + line.baseline_offset_pt;

    // Pass 1: emit inline highlight / comment-range shading behind all glyphs on the line,
    // merging contiguous same-color runs so justified spaces and subpixel edges stay seamless.
    {
        let mut active_bg: Option<(RgbColor, f64, f64, f64, f64)> = None;
        let flush_bg = |ops: &mut Vec<DrawCmd>, active: &mut Option<(RgbColor, f64, f64, f64, f64)>| {
            if let Some((color, x0, x1, y0, y1)) = active.take() {
                if x1 > x0 + 0.05 && y1 > y0 + 0.05 {
                    ops.push(DrawCmd::FillRect {
                        x: x0,
                        y: y0,
                        w: x1 - x0,
                        h: y1 - y0,
                        color,
                    });
                }
            }
        };
        for (rel_x, item) in &line.items {
            if let PlacedInline::Text(seg) = item {
                let st = &seg.style;
                if let Some(bg) = st.highlight.or(st.bg_color) {
                    let abs_x = origin_x + *rel_x;
                    let seg_base_y = baseline_y - seg.baseline_shift_pt;
                    let asc_h = (st.win_ascent_ratio.max(st.typo_ascent_ratio) + st.ext_leading_ratio)
                        * seg.render_size_pt;
                    let desc_h = st.win_descent_ratio.max(st.typo_descent_ratio) * seg.render_size_pt;
                    let sy0 = seg_base_y - asc_h;
                    let sy1 = (seg_base_y + desc_h).max(sy0 + seg.render_size_pt);
                    let sx1 = abs_x + seg.width_pt;
                    if let Some((abg, _, ref mut ax1, ref mut ay0, ref mut ay1)) = active_bg {
                        if abg == bg && abs_x <= *ax1 + 1.0 && (sy0 - *ay0).abs() <= 2.0 {
                            *ax1 = (*ax1).max(sx1);
                            *ay0 = (*ay0).min(sy0);
                            *ay1 = (*ay1).max(sy1);
                            continue;
                        }
                    }
                    flush_bg(ops, &mut active_bg);
                    active_bg = Some((bg, abs_x, sx1, sy0, sy1));
                } else {
                    flush_bg(ops, &mut active_bg);
                }
            } else {
                flush_bg(ops, &mut active_bg);
            }
        }
        flush_bg(ops, &mut active_bg);
    }

    // Pass 1b: emit run-level borders (`<w:rPr><w:bdr/>`) merging contiguous segments with equal stroke.
    {
        let mut active: Option<(BorderStroke, f64, f64, f64, f64)> = None;
        let flush_run_bdr = |ops: &mut Vec<DrawCmd>, active: &mut Option<(BorderStroke, f64, f64, f64, f64)>| {
            if let Some((b, x0, x1, y0, y1)) = active.take() {
                if x1 > x0 + 0.1 && y1 > y0 + 0.1 {
                    let pad = b.space_pt.max(0.0);
                    let half = b.width_pt * 0.5;
                    let lx = x0 - pad - half;
                    let rx = x1 + pad + half;
                    let ty = y0 - pad - half;
                    let by = y1 + pad + half;
                    ops.push(DrawCmd::StrokeLine { x1: lx - half, y1: ty, x2: rx + half, y2: ty, stroke: b });
                    ops.push(DrawCmd::StrokeLine { x1: lx - half, y1: by, x2: rx + half, y2: by, stroke: b });
                    ops.push(DrawCmd::StrokeLine { x1: lx, y1: ty, x2: lx, y2: by, stroke: b });
                    ops.push(DrawCmd::StrokeLine { x1: rx, y1: ty, x2: rx, y2: by, stroke: b });
                }
            }
        };
        for (rel_x, item) in &line.items {
            if let PlacedInline::Text(seg) = item {
                if let Some(b) = seg.border {
                    let abs_x = origin_x + *rel_x;
                    let seg_base_y = baseline_y - seg.baseline_shift_pt;
                    let st = &seg.style;
                    let asc_h = (st.win_ascent_ratio.max(st.typo_ascent_ratio) + st.ext_leading_ratio)
                        * seg.render_size_pt;
                    let desc_h = st.win_descent_ratio.max(st.typo_descent_ratio) * seg.render_size_pt;
                    let sy0 = seg_base_y - asc_h;
                    let sy1 = (seg_base_y + desc_h).max(sy0 + seg.render_size_pt);
                    let sx1 = abs_x + seg.width_pt;
                    if let Some((ab, _, ref mut ax1, ref mut ay0, ref mut ay1)) = active {
                        if ab == b && abs_x <= *ax1 + 0.75 {
                            *ax1 = (*ax1).max(sx1);
                            *ay0 = (*ay0).min(sy0);
                            *ay1 = (*ay1).max(sy1);
                            continue;
                        }
                    }
                    flush_run_bdr(ops, &mut active);
                    active = Some((b, abs_x, sx1, sy0, sy1));
                    continue;
                }
            }
            flush_run_bdr(ops, &mut active);
        }
        flush_run_bdr(ops, &mut active);
    }

    // Pass 2: glyphs, decorations, inline images, math, and review anchors.
    for (rel_x, item) in &line.items {
        let abs_x = origin_x + *rel_x;
        match item {
            PlacedInline::Text(seg) => {
                let st = &seg.style;
                let seg_base_y = baseline_y - seg.baseline_shift_pt;

                ops.push(DrawCmd::TextSegment {
                    x: abs_x,
                    baseline_y: seg_base_y,
                    seg: seg.clone(),
                });

                if st.double_underline && seg.width_pt > 0.1 {
                    let stroke = BorderStroke {
                        width_pt: 0.5,
                        color: st.color,
                        dash: DashKind::Solid,
                        space_pt: 0.0,
                    };
                    ops.push(DrawCmd::StrokeLine {
                        x1: abs_x,
                        y1: seg_base_y + 0.9,
                        x2: abs_x + seg.width_pt,
                        y2: seg_base_y + 0.9,
                        stroke,
                    });
                    ops.push(DrawCmd::StrokeLine {
                        x1: abs_x,
                        y1: seg_base_y + 2.3,
                        x2: abs_x + seg.width_pt,
                        y2: seg_base_y + 2.3,
                        stroke,
                    });
                } else if st.underline && seg.width_pt > 0.1 {
                    let uy = seg_base_y + seg.render_size_pt * 0.11;
                    let thick = (seg.render_size_pt * 0.06).clamp(0.4, 2.5);
                    ops.push(DrawCmd::StrokeLine {
                        x1: abs_x,
                        y1: uy,
                        x2: abs_x + seg.width_pt,
                        y2: uy,
                        stroke: BorderStroke {
                            width_pt: thick,
                            color: st.color,
                            dash: DashKind::Solid,
                            space_pt: 0.0,
                        },
                    });
                }

                if st.double_strike && seg.width_pt > 0.1 {
                    let stroke = BorderStroke {
                        width_pt: 0.5,
                        color: st.color,
                        dash: DashKind::Solid,
                        space_pt: 0.0,
                    };
                    let sy1 = seg_base_y - seg.render_size_pt * 0.22;
                    let sy2 = seg_base_y - seg.render_size_pt * 0.40;
                    ops.push(DrawCmd::StrokeLine {
                        x1: abs_x,
                        y1: sy1,
                        x2: abs_x + seg.width_pt,
                        y2: sy1,
                        stroke,
                    });
                    ops.push(DrawCmd::StrokeLine {
                        x1: abs_x,
                        y1: sy2,
                        x2: abs_x + seg.width_pt,
                        y2: sy2,
                        stroke,
                    });
                } else if st.strike && seg.width_pt > 0.1 {
                    let sy = seg_base_y - seg.render_size_pt * 0.28;
                    let thick = (seg.render_size_pt * 0.055).clamp(0.4, 2.2);
                    ops.push(DrawCmd::StrokeLine {
                        x1: abs_x,
                        y1: sy,
                        x2: abs_x + seg.width_pt,
                        y2: sy,
                        stroke: BorderStroke {
                            width_pt: thick,
                            color: st.color,
                            dash: DashKind::Solid,
                            space_pt: 0.0,
                        },
                    });
                }
            }
            PlacedInline::ReviewAnchor(card_id) => {
                ops.push(DrawCmd::ReviewAnchor {
                    x: abs_x,
                    y: baseline_y,
                    card_id: *card_id,
                });
            }
            PlacedInline::KashidaBar(kb) => {
                let seg_base_y = baseline_y - kb.baseline_shift_pt;
                ops.push(DrawCmd::StretchedGlyph {
                    x: abs_x,
                    baseline_y: seg_base_y,
                    font_id: kb.font_id,
                    glyph_id: kb.glyph_id,
                    render_size_pt: kb.render_size_pt,
                    scale_x_per_unit: kb.scale_x_per_unit,
                    x_shift_pt: kb.x_shift_pt,
                    color: kb.color,
                });
            }
            PlacedInline::Image(img) => {
                // Inline graphics sit on the line baseline (shifted by run `<w:position/>`) and
                // extend upward even when `<w:spacing w:lineRule="exact"/>` specifies a shorter advance.
                let img_y = baseline_y - img.height_pt - img.effect_bottom_pt - img.position_pt;
                if img.rotation_deg.abs() > 0.05 && (img.rotation_deg - 360.0).abs() > 0.05 {
                    let cx = abs_x + img.width_pt * 0.5;
                    let cy = img_y + img.height_pt * 0.5;
                    ops.push(DrawCmd::RotatedGroup {
                        pivot_x: cx,
                        pivot_y: cy,
                        angle_deg: img.rotation_deg,
                        ops: vec![DrawCmd::Image {
                            x: -img.orig_width_pt * 0.5,
                            y: -img.orig_height_pt * 0.5,
                            w: img.orig_width_pt,
                            h: img.orig_height_pt,
                            image_id: img.image_id,
                            crop: img.crop,
                            flip_h: img.flip_h,
                            flip_v: img.flip_v,
                            opacity: img.opacity,
                        }],
                    });
                } else {
                    ops.push(DrawCmd::Image {
                        x: abs_x,
                        y: img_y,
                        w: img.width_pt,
                        h: img.height_pt,
                        image_id: img.image_id,
                        crop: img.crop,
                        flip_h: img.flip_h,
                        flip_v: img.flip_v,
                        opacity: img.opacity,
                    });
                }
            }
            PlacedInline::Composite(comp) => {
                let comp_y = baseline_y - comp.height_pt;
                enum CompChild<'a> {
                    Img(&'a AnchoredImageIR),
                    Tb(&'a AnchoredTextBoxIR),
                }
                let mut children: Vec<(u32, usize, CompChild<'_>)> =
                    Vec::with_capacity(comp.images.len() + comp.textboxes.len());
                for (i, img) in comp.images.iter().enumerate() {
                    children.push((img.relative_height, i, CompChild::Img(img)));
                }
                let base_idx = comp.images.len();
                for (i, tb) in comp.textboxes.iter().enumerate() {
                    children.push((tb.relative_height, base_idx + i, CompChild::Tb(tb)));
                }
                children.sort_by_key(|&(z, idx, _)| (z, idx));
                for (_, _, ch) in children {
                    match ch {
                        CompChild::Img(img) => {
                            ops.push(build_anchored_image_draw_cmd(
                                img,
                                abs_x + img.offset_x_pt,
                                comp_y + img.offset_y_pt,
                            ));
                        }
                        CompChild::Tb(tb) => {
                            let (mut tb_cmds, _) = render_anchored_textbox_cmds(
                                tb,
                                abs_x + tb.offset_x_pt,
                                comp_y + tb.offset_y_pt,
                                settings,
                                pool,
                                math_measurer,
                                field_ctx,
                            );
                            ops.append(&mut tb_cmds);
                        }
                    }
                }
            }
            PlacedInline::Ruby(rb) => {
                let mut bx = abs_x + rb.base_x_offset_pt;
                for seg in &rb.base_segments {
                    let st = &seg.style;
                    let seg_base_y = baseline_y - seg.baseline_shift_pt;
                    let asc_h = st.typo_ascent_ratio * seg.render_size_pt;
                    let desc_h = st.typo_descent_ratio * seg.render_size_pt;
                    if let Some(bg) = st.highlight.or(st.bg_color) {
                        ops.push(DrawCmd::FillRect {
                            x: bx,
                            y: seg_base_y - asc_h,
                            w: seg.width_pt,
                            h: (asc_h + desc_h).max(seg.render_size_pt),
                            color: bg,
                        });
                    }
                    ops.push(DrawCmd::TextSegment {
                        x: bx,
                        baseline_y: seg_base_y,
                        seg: seg.clone(),
                    });
                    if st.double_underline && seg.width_pt > 0.1 {
                        let stroke = BorderStroke {
                            width_pt: 0.5,
                            color: st.color,
                            dash: DashKind::Solid,
                            space_pt: 0.0,
                        };
                        ops.push(DrawCmd::StrokeLine {
                            x1: bx,
                            y1: seg_base_y + 0.9,
                            x2: bx + seg.width_pt,
                            y2: seg_base_y + 0.9,
                            stroke,
                        });
                        ops.push(DrawCmd::StrokeLine {
                            x1: bx,
                            y1: seg_base_y + 2.3,
                            x2: bx + seg.width_pt,
                            y2: seg_base_y + 2.3,
                            stroke,
                        });
                    } else if st.underline && seg.width_pt > 0.1 {
                        let uy = seg_base_y + seg.render_size_pt * 0.11;
                        let thick = (seg.render_size_pt * 0.06).clamp(0.4, 2.5);
                        ops.push(DrawCmd::StrokeLine {
                            x1: bx,
                            y1: uy,
                            x2: bx + seg.width_pt,
                            y2: uy,
                            stroke: BorderStroke {
                                width_pt: thick,
                                color: st.color,
                                dash: DashKind::Solid,
                                space_pt: 0.0,
                            },
                        });
                    }
                    if st.double_strike && seg.width_pt > 0.1 {
                        let stroke = BorderStroke {
                            width_pt: 0.5,
                            color: st.color,
                            dash: DashKind::Solid,
                            space_pt: 0.0,
                        };
                        let sy1 = seg_base_y - seg.render_size_pt * 0.22;
                        let sy2 = seg_base_y - seg.render_size_pt * 0.40;
                        ops.push(DrawCmd::StrokeLine {
                            x1: bx,
                            y1: sy1,
                            x2: bx + seg.width_pt,
                            y2: sy1,
                            stroke,
                        });
                        ops.push(DrawCmd::StrokeLine {
                            x1: bx,
                            y1: sy2,
                            x2: bx + seg.width_pt,
                            y2: sy2,
                            stroke,
                        });
                    } else if st.strike && seg.width_pt > 0.1 {
                        let sy = seg_base_y - seg.render_size_pt * 0.28;
                        let thick = (seg.render_size_pt * 0.055).clamp(0.4, 2.2);
                        ops.push(DrawCmd::StrokeLine {
                            x1: bx,
                            y1: sy,
                            x2: bx + seg.width_pt,
                            y2: sy,
                            stroke: BorderStroke {
                                width_pt: thick,
                                color: st.color,
                                dash: DashKind::Solid,
                                space_pt: 0.0,
                            },
                        });
                    }
                    bx += seg.width_pt;
                }
                let mut gx = abs_x + rb.guide_x_offset_pt;
                let guide_base_y = baseline_y - rb.raise_pt;
                for seg in &rb.guide_segments {
                    ops.push(DrawCmd::TextSegment {
                        x: gx,
                        baseline_y: guide_base_y - seg.baseline_shift_pt,
                        seg: seg.clone(),
                    });
                    gx += seg.width_pt;
                }
            }
            PlacedInline::CombinedText(cb) => {
                if let Some(ref open) = cb.open_bracket {
                    ops.push(DrawCmd::TextSegment {
                        x: abs_x,
                        baseline_y: baseline_y - open.baseline_shift_pt,
                        seg: open.clone(),
                    });
                }
                let inner_x = abs_x + cb.inner_x_offset_pt;
                let mut tx = inner_x + cb.top_x_offset_pt;
                let top_y = baseline_y - cb.top_raise_pt;
                for seg in &cb.top_segments {
                    ops.push(DrawCmd::TextSegment {
                        x: tx,
                        baseline_y: top_y - seg.baseline_shift_pt,
                        seg: seg.clone(),
                    });
                    tx += seg.width_pt;
                }
                let mut bx = inner_x + cb.bottom_x_offset_pt;
                let bot_y = baseline_y + cb.bottom_drop_pt;
                for seg in &cb.bottom_segments {
                    ops.push(DrawCmd::TextSegment {
                        x: bx,
                        baseline_y: bot_y - seg.baseline_shift_pt,
                        seg: seg.clone(),
                    });
                    bx += seg.width_pt;
                }
                if let Some(ref close) = cb.close_bracket {
                    ops.push(DrawCmd::TextSegment {
                        x: abs_x + cb.width_pt - close.width_pt,
                        baseline_y: baseline_y - close.baseline_shift_pt,
                        seg: close.clone(),
                    });
                }
            }
            PlacedInline::Math(m) => {
                ops.push(DrawCmd::MathBox {
                    x: abs_x,
                    y: baseline_y - m.baseline_pt,
                    math_id: m.math_id,
                });
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_paragraph_box_decorations(
    ops: &mut Vec<DrawCmd>,
    para: &ParagraphIR,
    col_x: f64,
    col_w: f64,
    top_y: f64,
    height: f64,
    is_start: bool,
    is_end: bool,
) {
    let x0 = col_x + (para.ind_left_pt + para.ind_first_line_pt.min(0.0)).max(0.0);
    let x1 = (col_x + col_w - para.ind_right_pt).max(x0 + 1.0);
    let y0 = top_y;
    let y1 = top_y + height;

    let top_ext = if is_start {
        para.borders.top.map_or(0.0, |b| b.space_pt + b.width_pt * 0.5)
    } else {
        0.0
    };
    let bot_ext = if is_end {
        para.borders.bottom.map_or(0.0, |b| b.space_pt + b.width_pt * 0.5)
    } else {
        0.0
    };
    let left_ext = para.borders.left.map_or(0.0, |b| b.space_pt + b.width_pt * 0.5);
    let right_ext = para.borders.right.map_or(0.0, |b| b.space_pt + b.width_pt * 0.5);

    if is_start {
        if let Some(b) = para.borders.top {
            let yy = y0 - b.space_pt - b.width_pt * 0.5;
            ops.push(DrawCmd::StrokeLine {
                x1: x0 - left_ext,
                y1: yy,
                x2: x1 + right_ext,
                y2: yy,
                stroke: b,
            });
        }
    }
    if is_end {
        if let Some(b) = para.borders.bottom {
            let yy = y1 + b.space_pt + b.width_pt * 0.5;
            ops.push(DrawCmd::StrokeLine {
                x1: x0 - left_ext,
                y1: yy,
                x2: x1 + right_ext,
                y2: yy,
                stroke: b,
            });
        }
    }
    if let Some(b) = para.borders.left {
        let xx = x0 - b.space_pt - b.width_pt * 0.5;
        ops.push(DrawCmd::StrokeLine {
            x1: xx,
            y1: y0 - top_ext,
            x2: xx,
            y2: y1 + bot_ext,
            stroke: b,
        });
    }
    if let Some(b) = para.borders.right {
        let xx = x1 + b.space_pt + b.width_pt * 0.5;
        ops.push(DrawCmd::StrokeLine {
            x1: xx,
            y1: y0 - top_ext,
            x2: xx,
            y2: y1 + bot_ext,
            stroke: b,
        });
    }
    if let Some(b) = para.borders.bar {
        let xx = if para.bidi {
            x1 + b.space_pt + b.width_pt * 0.5
        } else {
            x0 - b.space_pt - b.width_pt * 0.5
        };
        ops.push(DrawCmd::StrokeLine {
            x1: xx,
            y1: y0 - top_ext,
            x2: xx,
            y2: y1 + bot_ext,
            stroke: b,
        });
    }
}

fn emit_paragraph_between_border(
    ops: &mut Vec<DrawCmd>,
    para: &ParagraphIR,
    col_x: f64,
    col_w: f64,
    top_y: f64,
) {
    if let Some(b) = para.borders.between {
        let x0 = col_x + (para.ind_left_pt + para.ind_first_line_pt.min(0.0)).max(0.0);
        let x1 = (col_x + col_w - para.ind_right_pt).max(x0 + 1.0);
        let left_ext = para.borders.left.map_or(0.0, |lb| lb.space_pt + lb.width_pt * 0.5);
        let right_ext = para.borders.right.map_or(0.0, |rb| rb.space_pt + rb.width_pt * 0.5);
        let yy = top_y - b.space_pt - b.width_pt * 0.5;
        ops.push(DrawCmd::StrokeLine {
            x1: x0 - left_ext,
            y1: yy,
            x2: x1 + right_ext,
            y2: yy,
            stroke: b,
        });
    }
}

fn emit_page_borders(
    page: &mut LaidOutPage,
    sec: &SectionIR,
    bind: &PageFurnitureBinding,
    pb: &PageBordersIR,
    settings: &WordLayoutSettings,
    actual_hdr_h: f64,
    actual_ftr_h: f64,
) {
    match pb.display {
        PageBorderDisplay::FirstPage if !bind.is_first_in_sec => return,
        PageBorderDisplay::NotFirstPage if bind.is_first_in_sec => return,
        _ => {}
    }
    let [ref top_e, ref left_e, ref bot_e, ref right_e] = pb.edges;
    if top_e.is_none() && left_e.is_none() && bot_e.is_none() && right_e.is_none() {
        return;
    }

    let (bx0, by0, bx1, by1, inward) = if pb.offset_from_page {
        let l = left_e.as_ref().map_or(0.0, |e| e.space_pt).clamp(0.0, sec.page_width_pt * 0.45);
        let r = right_e.as_ref().map_or(0.0, |e| e.space_pt).clamp(0.0, sec.page_width_pt * 0.45);
        let t = top_e.as_ref().map_or(0.0, |e| e.space_pt).clamp(0.0, sec.page_height_pt * 0.45);
        let b = bot_e.as_ref().map_or(0.0, |e| e.space_pt).clamp(0.0, sec.page_height_pt * 0.45);
        (l, t, (sec.page_width_pt - r).max(l + 2.0), (sec.page_height_pt - b).max(t + 2.0), true)
    } else {
        let text_top = if !settings.borders_do_not_surround_header && actual_hdr_h > 0.5 {
            bind.header_dist_pt.min(bind.body_top_y)
        } else {
            bind.body_top_y
        };
        let text_bot = if !settings.borders_do_not_surround_footer && actual_ftr_h > 0.5 {
            (sec.page_height_pt - bind.footer_dist_pt).max(bind.body_bottom_y)
        } else {
            bind.body_bottom_y
        };
        let l = (bind.margin_left_pt - left_e.as_ref().map_or(0.0, |e| e.space_pt)).max(2.0);
        let r = (sec.page_width_pt - bind.margin_right_pt + right_e.as_ref().map_or(0.0, |e| e.space_pt))
            .min(sec.page_width_pt - 2.0);
        let t = (text_top - top_e.as_ref().map_or(0.0, |e| e.space_pt)).max(2.0);
        let b = (text_bot + bot_e.as_ref().map_or(0.0, |e| e.space_pt))
            .min(sec.page_height_pt - 2.0);
        (l, t, r.max(l + 2.0), b.max(t + 2.0), false)
    };

    let mut cmds = Vec::new();
    let dir = if inward { 1.0 } else { -1.0 };
    let l_thick = left_e.as_ref().map_or(0.0, PageBorderEdgeIR::total_thickness_pt);
    let r_thick = right_e.as_ref().map_or(0.0, PageBorderEdgeIR::total_thickness_pt);
    let t_thick = top_e.as_ref().map_or(0.0, PageBorderEdgeIR::total_thickness_pt);
    let b_thick = bot_e.as_ref().map_or(0.0, PageBorderEdgeIR::total_thickness_pt);

    if let Some(edge) = top_e {
        let hx0 = if inward { bx0 } else { bx0 - l_thick };
        let hx1 = if inward { bx1 } else { bx1 + r_thick };
        for &(off, bw) in &edge.bands {
            let y = by0 + dir * (off + bw * 0.5);
            cmds.push(DrawCmd::StrokeLine {
                x1: hx0,
                y1: y,
                x2: hx1,
                y2: y,
                stroke: BorderStroke {
                    width_pt: bw,
                    color: edge.color,
                    dash: edge.dash,
                    space_pt: 0.0,
                },
            });
        }
    }
    if let Some(edge) = bot_e {
        let hx0 = if inward { bx0 } else { bx0 - l_thick };
        let hx1 = if inward { bx1 } else { bx1 + r_thick };
        for &(off, bw) in &edge.bands {
            let y = by1 - dir * (off + bw * 0.5);
            cmds.push(DrawCmd::StrokeLine {
                x1: hx0,
                y1: y,
                x2: hx1,
                y2: y,
                stroke: BorderStroke {
                    width_pt: bw,
                    color: edge.color,
                    dash: edge.dash,
                    space_pt: 0.0,
                },
            });
        }
    }
    if let Some(edge) = left_e {
        let vy0 = if inward { by0 } else { by0 - t_thick };
        let vy1 = if inward { by1 } else { by1 + b_thick };
        for &(off, bw) in &edge.bands {
            let x = bx0 + dir * (off + bw * 0.5);
            cmds.push(DrawCmd::StrokeLine {
                x1: x,
                y1: vy0,
                x2: x,
                y2: vy1,
                stroke: BorderStroke {
                    width_pt: bw,
                    color: edge.color,
                    dash: edge.dash,
                    space_pt: 0.0,
                },
            });
        }
    }
    if let Some(edge) = right_e {
        let vy0 = if inward { by0 } else { by0 - t_thick };
        let vy1 = if inward { by1 } else { by1 + b_thick };
        for &(off, bw) in &edge.bands {
            let x = bx1 - dir * (off + bw * 0.5);
            cmds.push(DrawCmd::StrokeLine {
                x1: x,
                y1: vy0,
                x2: x,
                y2: vy1,
                stroke: BorderStroke {
                    width_pt: bw,
                    color: edge.color,
                    dash: edge.dash,
                    space_pt: 0.0,
                },
            });
        }
    }

    if pb.behind_doc {
        cmds.append(&mut page.bg_ops);
        page.bg_ops = cmds;
    } else {
        page.fg_ops.extend(cmds);
    }
}

fn draw_cmd_anchor_y(cmd: &DrawCmd) -> f64 {
    match cmd {
        DrawCmd::FillRect { y, .. }
        | DrawCmd::Image { y, .. }
        | DrawCmd::MathBox { y, .. }
        | DrawCmd::RoundedRect { y, .. }
        | DrawCmd::ClipRect { y, .. }
        | DrawCmd::ReviewAnchor { y, .. } => *y,
        DrawCmd::StrokeLine { y1, y2, .. } => y1.min(*y2),
        DrawCmd::TextSegment { baseline_y, .. }
        | DrawCmd::StretchedGlyph { baseline_y, .. } => *baseline_y,
        DrawCmd::RotatedGroup { pivot_y, .. } => *pivot_y,
    }
}

fn translate_cmds(cmds: &[DrawCmd], dx: f64, dy: f64) -> Vec<DrawCmd> {
    cmds.iter()
        .map(|cmd| match cmd {
            DrawCmd::FillRect { x, y, w, h, color } => DrawCmd::FillRect {
                x: *x + dx,
                y: *y + dy,
                w: *w,
                h: *h,
                color: *color,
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
            DrawCmd::TextSegment { x, baseline_y, seg } => DrawCmd::TextSegment {
                x: *x + dx,
                baseline_y: *baseline_y + dy,
                seg: seg.clone(),
            },
            DrawCmd::StretchedGlyph {
                x,
                baseline_y,
                font_id,
                glyph_id,
                render_size_pt,
                scale_x_per_unit,
                x_shift_pt,
                color,
            } => DrawCmd::StretchedGlyph {
                x: *x + dx,
                baseline_y: *baseline_y + dy,
                font_id: *font_id,
                glyph_id: *glyph_id,
                render_size_pt: *render_size_pt,
                scale_x_per_unit: *scale_x_per_unit,
                x_shift_pt: *x_shift_pt,
                color: *color,
            },
            DrawCmd::Image {
                x,
                y,
                w,
                h,
                image_id,
                crop,
                flip_h,
                flip_v,
                opacity,
            } => DrawCmd::Image {
                x: *x + dx,
                y: *y + dy,
                w: *w,
                h: *h,
                image_id: *image_id,
                crop: *crop,
                flip_h: *flip_h,
                flip_v: *flip_v,
                opacity: *opacity,
            },
            DrawCmd::MathBox { x, y, math_id } => DrawCmd::MathBox {
                x: *x + dx,
                y: *y + dy,
                math_id: *math_id,
            },
            DrawCmd::RotatedGroup {
                pivot_x,
                pivot_y,
                angle_deg,
                ops,
            } => DrawCmd::RotatedGroup {
                pivot_x: *pivot_x + dx,
                pivot_y: *pivot_y + dy,
                angle_deg: *angle_deg,
                ops: ops.clone(),
            },
            DrawCmd::RoundedRect {
                x,
                y,
                w,
                h,
                radius,
                fill,
                stroke,
            } => DrawCmd::RoundedRect {
                x: *x + dx,
                y: *y + dy,
                w: *w,
                h: *h,
                radius: *radius,
                fill: *fill,
                stroke: *stroke,
            },
            DrawCmd::ClipRect {
                x,
                y,
                w,
                h,
                radius,
                ops,
            } => DrawCmd::ClipRect {
                x: *x + dx,
                y: *y + dy,
                w: *w,
                h: *h,
                radius: *radius,
                ops: translate_cmds(ops, dx, dy),
            },
            DrawCmd::ReviewAnchor { x, y, card_id } => DrawCmd::ReviewAnchor {
                x: *x + dx,
                y: *y + dy,
                card_id: *card_id,
            },
        })
        .collect()
}

fn extract_paragraph_plain_text(para: &ParagraphIR) -> String {
    let mut out = String::new();
    if let Some(ref lm) = para.list_marker {
        if !lm.text.trim().is_empty() {
            out.push_str(lm.text.trim());
            out.push(' ');
        }
    }
    for inl in &para.inlines {
        match inl {
            InlineIR::Text(t) | InlineIR::BorderedText { run: t, .. } => out.push_str(&t.text),
            InlineIR::Ruby(rb) => {
                for r in &rb.base {
                    out.push_str(&r.text);
                }
            }
            InlineIR::Tab(_)
            | InlineIR::PositionalTab { .. }
            | InlineIR::LineBreak
            | InlineIR::StyledLineBreak(_)
            | InlineIR::ClearBreak(_) => {
                out.push(' ')
            }
            _ => {}
        }
    }
    let mut clean = String::with_capacity(out.len());
    let mut prev_ws = true;
    for ch in out.chars() {
        if ch.is_control() || matches!(ch, '\u{00AD}' | '\u{200B}' | '\u{FEFF}') {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_ws {
                clean.push(' ');
                prev_ws = true;
            }
        } else {
            clean.push(ch);
            prev_ws = false;
        }
    }
    let trimmed = clean.trim();
    if trimmed.chars().count() > 512 {
        let mut s: String = trimmed.chars().take(511).collect();
        s.push('…');
        s
    } else {
        trimmed.to_string()
    }
}

/// Computes the balanced column height `(target_sec_page_idx, target_col_height_pt)` for the
/// final page of a multi-column section preceding a `Continuous` section break (ECMA-376 §17.6.10).
///
/// Uses a fast dry-run pagination pass to isolate the tail page followed by a 24-step binary search
/// for the minimal column height `target_col_h` fitting all remaining prepared blocks within `num_cols`.
#[allow(clippy::too_many_arguments)]
fn compute_balanced_tail_target(
    prepared: &[PreparedBlock<'_>],
    own_prepared: Option<&[PreparedBlock<'_>]>,
    num_cols: usize,
    start_y: f64,
    region_open_y: f64,
    first_page_top_y: f64,
    first_page_bottom_y: f64,
    next_page_top_y: f64,
    next_page_bottom_y: f64,
    mid_page_cont_start: bool,
    sec_carried_after: f64,
    settings: &WordLayoutSettings,
) -> Option<(usize, f64)> {
    if num_cols < 2 || prepared.is_empty() {
        return None;
    }

    // Dry-run full-height pagination to locate where the final page of this section begins.
    let mut sec_page_idx = 0usize;
    let mut cur_col = 0usize;
    let mut cur_y = start_y;
    let mut reg_top = region_open_y;
    let mut cur_top_y = first_page_top_y;
    let mut cur_bot_y = first_page_bottom_y;
    let mut at_top = true;
    let mut prev_meta: Option<BlockSpacingMeta> = None;
    let mut suppress_next_gap = false;

    let mut tail_block_idx = 0usize;
    let mut tail_sub_idx = 0usize;
    let mut tail_reg_top = region_open_y;

    let advance_dry = |sec_page: &mut usize,
                       col: &mut usize,
                       y: &mut f64,
                       rtop: &mut f64,
                       ctop: &mut f64,
                       cbot: &mut f64,
                       top: &mut bool,
                       pm: &mut Option<BlockSpacingMeta>,
                       b_i: usize,
                       sub_i: usize,
                       tb_i: &mut usize,
                       ts_i: &mut usize,
                       trtop: &mut f64| {
        if *col + 1 < num_cols {
            *col += 1;
            *y = *rtop;
            *top = true;
            *pm = None;
        } else {
            *sec_page += 1;
            *col = 0;
            *ctop = next_page_top_y;
            *cbot = next_page_bottom_y;
            *rtop = next_page_top_y;
            *y = next_page_top_y;
            *top = true;
            *pm = None;
            *tb_i = b_i;
            *ts_i = sub_i;
            *trtop = next_page_top_y;
        }
    };

    for b_idx in 0..prepared.len() {
        let active_blocks = if sec_page_idx >= 1 {
            own_prepared.unwrap_or(prepared)
        } else {
            prepared
        };
        match &active_blocks[b_idx] {
            PreparedBlock::Paragraph {
                ir,
                lines,
                meta,
                drop_cap_balance,
            } => {
                if let Some(fp) = ir.frame_pr.filter(|f| f.drop_cap != DropCapKind::None) {
                    let mut dc_gap = if suppress_next_gap {
                        0.0
                    } else if b_idx == 0 && mid_page_cont_start && at_top && meta.before_auto {
                        (meta.space_before_pt.max(0.0) - sec_carried_after).max(0.0)
                    } else {
                        let g = compute_inter_block_gap(
                            prev_meta.as_ref(),
                            meta,
                            settings,
                            at_top,
                            b_idx == 0 || (ir.page_break_before && settings.compatibility_mode <= 14),
                        );
                        if b_idx == 0 && at_top && sec_carried_after > 0.0 {
                            (g - sec_carried_after).max(0.0)
                        } else {
                            g
                        }
                    };
                    let body_lh = active_blocks
                        .get(b_idx + 1)
                        .and_then(|nb| match nb {
                            PreparedBlock::Paragraph { lines: nl, .. } => {
                                nl.first().map(|l| l.height_pt)
                            }
                            _ => None,
                        })
                        .unwrap_or(14.0);
                    let drop_span_h = f64::from(fp.drop_cap_lines.max(1)) * body_lh;
                    let full_col_h = (cur_bot_y - cur_top_y).max(48.0);
                    if !at_top
                        && cur_y + dc_gap + drop_span_h > cur_bot_y + 0.5
                        && drop_span_h <= full_col_h
                    {
                        advance_dry(
                            &mut sec_page_idx,
                            &mut cur_col,
                            &mut cur_y,
                            &mut reg_top,
                            &mut cur_top_y,
                            &mut cur_bot_y,
                            &mut at_top,
                            &mut prev_meta,
                            b_idx,
                            0,
                            &mut tail_block_idx,
                            &mut tail_sub_idx,
                            &mut tail_reg_top,
                        );
                        dc_gap = 0.0;
                    }
                    cur_y += dc_gap;
                    suppress_next_gap = true;
                    prev_meta = None;
                    at_top = false;
                    continue;
                }
                if is_non_advancing_frame(ir.frame_pr) {
                    prev_meta = None;
                    continue;
                }
                let eff_lines = drop_cap_balance
                    .as_ref()
                    .map_or(lines.as_slice(), |(dl, _)| dl.as_slice());
                let dc_min_h = drop_cap_balance.as_ref().map_or(0.0, |&(_, mh)| mh);
                if ir.page_break_before && !(b_idx == 0 && at_top) {
                    sec_page_idx += 1;
                    cur_col = 0;
                    cur_top_y = next_page_top_y;
                    cur_bot_y = next_page_bottom_y;
                    reg_top = next_page_top_y;
                    cur_y = next_page_top_y;
                    at_top = true;
                    prev_meta = None;
                    suppress_next_gap = false;
                    tail_block_idx = b_idx;
                    tail_sub_idx = 0;
                    tail_reg_top = next_page_top_y;
                }
                let preserve_top = b_idx == 0
                    || (ir.page_break_before && settings.compatibility_mode <= 14);
                let starts_with_bare_col = !ir.page_break_before
                    && eff_lines
                        .first()
                        .is_some_and(|l| l.ends_with_column_break && line_is_visually_empty(l));
                let mut gap = if suppress_next_gap {
                    suppress_next_gap = false;
                    0.0
                } else if drop_cap_balance.is_some() || starts_with_bare_col {
                    0.0
                } else if b_idx == 0 && mid_page_cont_start && at_top && meta.before_auto {
                    (meta.space_before_pt.max(0.0) - sec_carried_after).max(0.0)
                } else {
                    let g = compute_inter_block_gap(
                        prev_meta.as_ref(),
                        meta,
                        settings,
                        at_top,
                        preserve_top,
                    );
                    if b_idx == 0 && at_top && sec_carried_after > 0.0 {
                        (g - sec_carried_after).max(0.0)
                    } else {
                        g
                    }
                };
                if !at_top {
                    let full_h = (cur_bot_y - reg_top).max(48.0);
                    let rem_h = cur_bot_y - (cur_y + gap);
                    let para_h = lines_visual_span(eff_lines);
                    let need_kl = ir.keep_lines && para_h > rem_h + 0.25 && para_h <= full_h;
                    let min_open = if ir.widow_control && eff_lines.len() >= 2 {
                        eff_lines[0].height_pt + eff_lines[1].visual_height_pt
                    } else {
                        eff_lines.first().map_or(0.0, |l| l.visual_height_pt)
                    };
                    let need_wo = min_open > rem_h + 0.25 && min_open <= full_h;
                    let need_kn = ir.keep_next
                        && !eff_lines.iter().any(|l| l.ends_with_page_break)
                        && keep_next_chain_requires_break(
                            active_blocks,
                            b_idx,
                            rem_h + 0.20,
                            full_h,
                            settings,
                            false,
                        );
                    if need_kl || need_wo || need_kn {
                        advance_dry(
                            &mut sec_page_idx,
                            &mut cur_col,
                            &mut cur_y,
                            &mut reg_top,
                            &mut cur_top_y,
                            &mut cur_bot_y,
                            &mut at_top,
                            &mut prev_meta,
                            b_idx,
                            0,
                            &mut tail_block_idx,
                            &mut tail_sub_idx,
                            &mut tail_reg_top,
                        );
                        gap = 0.0;
                    }
                }
                cur_y += gap;
                let dc_start_y = cur_y;
                let mut cur_lines = eff_lines;
                let mut l_idx = 0usize;
                let mut lines_on_col = 0usize;
                while l_idx < cur_lines.len() {
                    let total_lines = cur_lines.len();
                    let line = &cur_lines[l_idx];
                    let widow_push = ir.widow_control
                        && total_lines >= 4
                        && lines_on_col >= 1
                        && l_idx + 2 == total_lines
                        && (cur_y + line.visual_height_pt <= cur_bot_y + 0.25)
                        && (cur_y + line.height_pt + cur_lines[l_idx + 1].visual_height_pt
                            > cur_bot_y + 0.25);
                    let overflows = !at_top && (cur_y + line.visual_height_pt > cur_bot_y + 0.25);
                    if overflows || widow_push {
                        let prev_page = sec_page_idx;
                        let resume_tok = if l_idx > 0 { cur_lines[l_idx - 1].token_end } else { 0 };
                        advance_dry(
                            &mut sec_page_idx,
                            &mut cur_col,
                            &mut cur_y,
                            &mut reg_top,
                            &mut cur_top_y,
                            &mut cur_bot_y,
                            &mut at_top,
                            &mut prev_meta,
                            b_idx,
                            l_idx,
                            &mut tail_block_idx,
                            &mut tail_sub_idx,
                            &mut tail_reg_top,
                        );
                        lines_on_col = 0;
                        if prev_page == 0 && sec_page_idx >= 1 {
                            if let Some(own) = own_prepared {
                                if let PreparedBlock::Paragraph { lines: own_lines, .. } = &own[b_idx] {
                                    cur_lines = own_lines;
                                    let mapped = own_lines
                                        .iter()
                                        .position(|ol| ol.token_end > resume_tok)
                                        .unwrap_or(own_lines.len());
                                    l_idx = mapped;
                                    tail_sub_idx = mapped;
                                    continue;
                                }
                            }
                        }
                    }
                    let line = &cur_lines[l_idx];
                    let is_bare_col_brk = line.ends_with_column_break && line_is_visually_empty(line);
                    if !is_bare_col_brk {
                        cur_y += line.height_pt;
                        at_top = false;
                        lines_on_col += 1;
                    }
                    if line.ends_with_page_break {
                        sec_page_idx += 1;
                        cur_col = 0;
                        cur_top_y = next_page_top_y;
                        cur_bot_y = next_page_bottom_y;
                        reg_top = next_page_top_y;
                        cur_y = next_page_top_y;
                        at_top = true;
                        prev_meta = None;
                        lines_on_col = 0;
                        tail_block_idx = b_idx;
                        tail_sub_idx = l_idx + 1;
                        tail_reg_top = next_page_top_y;
                    } else if line.ends_with_column_break {
                        advance_dry(
                            &mut sec_page_idx,
                            &mut cur_col,
                            &mut cur_y,
                            &mut reg_top,
                            &mut cur_top_y,
                            &mut cur_bot_y,
                            &mut at_top,
                            &mut prev_meta,
                            b_idx,
                            l_idx + 1,
                            &mut tail_block_idx,
                            &mut tail_sub_idx,
                            &mut tail_reg_top,
                        );
                        if l_idx == 0
                            && is_bare_col_brk
                            && l_idx + 1 < cur_lines.len()
                            && cur_col > 0
                            && ir.space_before_pt > 0.0
                            && !ir.before_auto
                        {
                            cur_y += ir.space_before_pt;
                        }
                        lines_on_col = 0;
                    }
                    l_idx += 1;
                }
                if dc_min_h > 0.0 && cur_y < dc_start_y + dc_min_h {
                    cur_y = dc_start_y + dc_min_h;
                }
                prev_meta = Some(meta.clone());
            }
            PreparedBlock::Table { table, meta, .. } => {
                if table.rows.is_empty() || table.floating.is_some() {
                    continue;
                }
                let gap = compute_inter_block_gap(prev_meta.as_ref(), meta, settings, at_top, false);
                cur_y += gap;
                let hdr_cnt = table.rows.iter().take_while(|r| r.is_header).count();
                let hdr_h: f64 = table.rows[..hdr_cnt].iter().map(|r| r.height_pt).sum();
                for (r_idx, row) in table.rows.iter().enumerate() {
                    if !at_top && cur_y + row.height_pt > cur_bot_y + 0.25 {
                        advance_dry(
                            &mut sec_page_idx,
                            &mut cur_col,
                            &mut cur_y,
                            &mut reg_top,
                            &mut cur_top_y,
                            &mut cur_bot_y,
                            &mut at_top,
                            &mut prev_meta,
                            b_idx,
                            r_idx,
                            &mut tail_block_idx,
                            &mut tail_sub_idx,
                            &mut tail_reg_top,
                        );
                        if r_idx >= hdr_cnt && hdr_cnt > 0 {
                            cur_y += hdr_h;
                        }
                    }
                    cur_y += row.height_pt;
                    at_top = false;
                }
                prev_meta = Some(meta.clone());
            }
        }
    }

    let tail_blocks = if sec_page_idx >= 1 {
        own_prepared.unwrap_or(prepared)
    } else {
        prepared
    };
    let _ = cur_top_y;

    let avail_h = (cur_bot_y - tail_reg_top).max(24.0);
    let col_slices: Vec<&[PreparedBlock<'_>]> = vec![tail_blocks; num_cols];
    compute_live_balance_height(
        &col_slices,
        tail_block_idx,
        tail_sub_idx,
        avail_h,
        sec_page_idx == 0 && mid_page_cont_start,
        if sec_page_idx == 0 { sec_carried_after } else { 0.0 },
        settings,
    )
    .map(|target_h| (sec_page_idx, target_h))
}

#[allow(clippy::too_many_arguments)]
fn compute_live_balance_height(
    col_blocks: &[&[PreparedBlock<'_>]],
    tail_block_idx: usize,
    tail_sub_idx: usize,
    avail_h: f64,
    mid_page_cont_start: bool,
    sec_carried_after: f64,
    settings: &WordLayoutSettings,
) -> Option<f64> {
    let num_cols = col_blocks.len();
    if num_cols < 2 || col_blocks[0].is_empty() || tail_block_idx >= col_blocks[0].len() {
        return None;
    }
    let has_blocking_tail = col_blocks[0][tail_block_idx..].iter().enumerate().any(|(off, b)| match b {
        PreparedBlock::Paragraph { ir, lines, .. } => {
            (off > 0 && ir.page_break_before)
                || lines.iter().any(|l| l.ends_with_page_break)
                || ir
                    .anchored_images
                    .iter()
                    .any(|a| !a.behind_doc && a.wrap_mode != WrapMode::None)
                || ir
                    .anchored_textboxes
                    .iter()
                    .any(|t| !t.behind_doc && t.wrap_mode != WrapMode::None)
        }
        PreparedBlock::Table { table, .. } => table.floating.is_some(),
    });
    if has_blocking_tail {
        return None;
    }
    if !tail_fits_in_columns(
        col_blocks,
        tail_block_idx,
        tail_sub_idx,
        avail_h,
        mid_page_cont_start,
        sec_carried_after,
        settings,
    ) {
        return None;
    }

    let mut lo = 0.0_f64;
    let mut hi = avail_h;
    for _ in 0..24 {
        let mid = (lo + hi) * 0.5;
        if tail_fits_in_columns(
            col_blocks,
            tail_block_idx,
            tail_sub_idx,
            mid,
            mid_page_cont_start,
            sec_carried_after,
            settings,
        ) {
            hi = mid;
        } else {
            lo = mid;
        }
    }

    let target_h = (hi + 0.5).min(avail_h);
    if target_h >= avail_h - 1.0 {
        return None;
    }
    Some(target_h)
}

fn is_non_advancing_frame(frame_pr: Option<FramePrIR>) -> bool {
    let Some(f) = frame_pr else {
        return false;
    };
    if f.drop_cap != DropCapKind::None {
        return false;
    }
    (matches!(f.v_anchor, AnchorRelV::Page | AnchorRelV::Margin)
        || (!f.wrap_none
            && (f.width_pt.is_some_and(|w| w > 1.0)
                || f.x_pt.is_some()
                || f.x_align.is_some())))
        && (f.x_pt.is_some()
            || f.x_align.is_some()
            || f.y_pt.is_some()
            || f.y_align.is_some())
}

#[allow(clippy::too_many_arguments)]
fn tail_fits_in_columns(
    col_blocks: &[&[PreparedBlock<'_>]],
    start_block_idx: usize,
    start_sub_idx: usize,
    col_limit_h: f64,
    mid_page_cont_start: bool,
    sec_carried_after: f64,
    settings: &WordLayoutSettings,
) -> bool {
    let num_cols = col_blocks.len();
    let total_blocks = col_blocks[0].len();
    let mut col = 0usize;
    let mut y = 0.0_f64;
    let mut at_top = true;
    let mut prev_meta: Option<BlockSpacingMeta> = None;
    let mut suppress_next_gap = false;

    let next_col = |col: &mut usize,
                    y: &mut f64,
                    at_top: &mut bool,
                    prev_meta: &mut Option<BlockSpacingMeta>|
     -> bool {
        *col += 1;
        if *col >= num_cols {
            return false;
        }
        *y = 0.0;
        *at_top = true;
        *prev_meta = None;
        true
    };

    for b_idx in start_block_idx..total_blocks {
        let sub_start = if b_idx == start_block_idx {
            start_sub_idx
        } else {
            0
        };
        let cur_prepared = col_blocks[col];
        match &cur_prepared[b_idx] {
            PreparedBlock::Paragraph {
                ir,
                lines,
                meta,
                drop_cap_balance,
            } => {
                if let Some(fp) = ir.frame_pr.filter(|f| f.drop_cap != DropCapKind::None) {
                    let mut dc_gap = if suppress_next_gap {
                        0.0
                    } else if b_idx == 0 && mid_page_cont_start && at_top && meta.before_auto {
                        (meta.space_before_pt.max(0.0) - sec_carried_after).max(0.0)
                    } else {
                        let g = compute_inter_block_gap(
                            prev_meta.as_ref(),
                            meta,
                            settings,
                            at_top,
                            b_idx == 0 || (ir.page_break_before && settings.compatibility_mode <= 14),
                        );
                        if b_idx == 0 && at_top && sec_carried_after > 0.0 {
                            (g - sec_carried_after).max(0.0)
                        } else {
                            g
                        }
                    };
                    let body_lh = cur_prepared
                        .get(b_idx + 1)
                        .and_then(|nb| match nb {
                            PreparedBlock::Paragraph { lines: nl, .. } => {
                                nl.first().map(|l| l.height_pt)
                            }
                            _ => None,
                        })
                        .unwrap_or(14.0);
                    let drop_span_h = f64::from(fp.drop_cap_lines.max(1)) * body_lh;
                    if !at_top
                        && y + dc_gap + drop_span_h > col_limit_h + 0.5
                        && drop_span_h <= col_limit_h
                    {
                        if !next_col(&mut col, &mut y, &mut at_top, &mut prev_meta) {
                            return false;
                        }
                        dc_gap = 0.0;
                    }
                    y += dc_gap;
                    suppress_next_gap = true;
                    prev_meta = None;
                    at_top = false;
                    continue;
                }
                if is_non_advancing_frame(ir.frame_pr) {
                    prev_meta = None;
                    continue;
                }
                let eff_lines = drop_cap_balance
                    .as_ref()
                    .map_or(lines.as_slice(), |(dl, _)| dl.as_slice());
                let dc_min_h = drop_cap_balance.as_ref().map_or(0.0, |&(_, mh)| mh);
                if sub_start >= eff_lines.len() {
                    continue;
                }
                let prev_bdr: Option<&BoxBorders> = if b_idx > 0 && !at_top {
                    match &cur_prepared[b_idx - 1] {
                        PreparedBlock::Paragraph { ir: pi, .. } => Some(&pi.borders),
                        _ => None,
                    }
                } else {
                    None
                };
                let next_bdr: Option<&BoxBorders> = cur_prepared.get(b_idx + 1).and_then(|nb| {
                    match nb {
                        PreparedBlock::Paragraph { ir: ni, .. } => Some(&ni.borders),
                        _ => None,
                    }
                });
                let mut pbdr_top = para_border_top_extent(prev_bdr, &ir.borders);
                let pbdr_bot = para_border_bottom_extent(&ir.borders, next_bdr);
                let starts_with_bare_col = !ir.page_break_before
                    && eff_lines
                        .first()
                        .is_some_and(|l| l.ends_with_column_break && line_is_visually_empty(l));
                let gap = if sub_start == 0 {
                    if suppress_next_gap {
                        suppress_next_gap = false;
                        0.0
                    } else if drop_cap_balance.is_some() || starts_with_bare_col {
                        0.0
                    } else if b_idx == 0 && mid_page_cont_start && at_top && meta.before_auto {
                        (meta.space_before_pt.max(0.0) - sec_carried_after).max(0.0)
                    } else {
                        let preserve_top = b_idx == 0
                            || (ir.page_break_before && settings.compatibility_mode <= 14);
                        let g = compute_inter_block_gap(
                            prev_meta.as_ref(),
                            meta,
                            settings,
                            at_top,
                            preserve_top,
                        );
                        if b_idx == 0 && at_top && sec_carried_after > 0.0 {
                            (g - sec_carried_after).max(0.0)
                        } else {
                            g
                        }
                    }
                } else {
                    0.0
                };
                if !at_top && sub_start == 0 {
                    let rem_h = col_limit_h - (y + gap);
                    let para_h = pbdr_top + lines_visual_span(eff_lines) + pbdr_bot;
                    let need_kl = ir.keep_lines && para_h > rem_h + 0.05 && para_h <= col_limit_h;
                    let min_open = if starts_with_bare_col {
                        0.0
                    } else if ir.widow_control && (eff_lines.len() == 2 || eff_lines.len() == 3) {
                        para_h
                    } else if ir.widow_control && eff_lines.len() >= 4 {
                        pbdr_top + eff_lines[0].height_pt + eff_lines[1].visual_height_pt
                    } else {
                        pbdr_top + eff_lines.first().map_or(0.0, |l| l.visual_height_pt)
                    };
                    let need_wo = !starts_with_bare_col
                        && min_open > rem_h + 0.05
                        && min_open <= col_limit_h;
                    let is_balanced_col_break_empty = num_cols >= 3
                        && col + 1 < num_cols
                        && b_idx + 1 < total_blocks
                        && ir.inlines.iter().all(|inl| matches!(inl, InlineIR::ReviewAnchor(_)))
                        && ir.list_marker.is_none()
                        && ir.anchored_images.is_empty()
                        && ir.anchored_textboxes.is_empty()
                        && ir.bg_color.is_none()
                        && ir.borders == BoxBorders::default()
                        && ir.endnote_separator.is_none()
                        && !ir.page_break_before
                        && !eff_lines
                            .iter()
                            .any(|l| l.ends_with_page_break || l.ends_with_column_break);
                    if is_balanced_col_break_empty && min_open > rem_h + 0.05 {
                        prev_meta = Some(meta.clone());
                        continue;
                    }
                    let need_kn = !starts_with_bare_col
                        && ir.keep_next
                        && !eff_lines.iter().any(|l| l.ends_with_page_break)
                        && keep_next_chain_requires_break(
                            cur_prepared,
                            b_idx,
                            rem_h,
                            col_limit_h,
                            settings,
                            false,
                        );
                    if need_kl || need_wo || need_kn {
                        if !next_col(&mut col, &mut y, &mut at_top, &mut prev_meta) {
                            return false;
                        }
                        pbdr_top = para_border_top_extent(None, &ir.borders);
                    } else {
                        y += gap;
                    }
                } else {
                    y += gap;
                }
                y += pbdr_top;
                let dc_start_y = y;
                let behind_wrap_extra_h: f64 = ir
                    .anchored_textboxes
                    .iter()
                    .filter(|t| {
                        t.behind_doc
                            && t.wrap_mode != WrapMode::None
                            && matches!(t.rel_v, AnchorRelV::Paragraph | AnchorRelV::Line)
                    })
                    .map(|t| t.height_pt)
                    .fold(0.0, f64::max);
                if behind_wrap_extra_h > 1.0 && sub_start == 0 {
                    y += behind_wrap_extra_h;
                }

                let mut active_lines = match &col_blocks[col][b_idx] {
                    PreparedBlock::Paragraph {
                        lines: ls,
                        drop_cap_balance: dcb,
                        ..
                    } => dcb.as_ref().map_or(ls.as_slice(), |(dl, _)| dl.as_slice()),
                    _ => eff_lines,
                };
                let mut l_idx = sub_start;
                let mut lines_on_col = 0usize;
                while l_idx < active_lines.len() {
                    let total_lines = active_lines.len();
                    let line = &active_lines[l_idx];
                    let widow_push = ir.widow_control
                        && total_lines >= 4
                        && lines_on_col >= 1
                        && l_idx + 2 == total_lines
                        && (y + line.visual_height_pt <= col_limit_h + 0.05)
                        && (y + line.height_pt + active_lines[l_idx + 1].visual_height_pt
                            > col_limit_h + 0.05);
                    let overflows = !at_top && (y + line.visual_height_pt > col_limit_h + 0.05);
                    if overflows || widow_push {
                        let resume_tok = if l_idx > 0 { active_lines[l_idx - 1].token_end } else { 0 };
                        if !next_col(&mut col, &mut y, &mut at_top, &mut prev_meta) {
                            return false;
                        }
                        lines_on_col = 0;
                        if let PreparedBlock::Paragraph {
                            lines: next_ls,
                            drop_cap_balance: next_dcb,
                            ..
                        } = &col_blocks[col][b_idx]
                        {
                            let next_slice = next_dcb
                                .as_ref()
                                .map_or(next_ls.as_slice(), |(dl, _)| dl.as_slice());
                            if !std::ptr::eq(active_lines.as_ptr(), next_slice.as_ptr()) {
                                active_lines = next_slice;
                                l_idx = if resume_tok == 0 {
                                    0
                                } else {
                                    active_lines
                                        .iter()
                                        .position(|ol| ol.token_end > resume_tok)
                                        .unwrap_or(active_lines.len())
                                };
                                continue;
                            }
                        }
                    }
                    let line = &active_lines[l_idx];
                    let is_bare_col_brk = line.ends_with_column_break && line_is_visually_empty(line);
                    if !is_bare_col_brk {
                        if y + line.visual_height_pt > col_limit_h + 0.05 {
                            return false;
                        }
                        y += line.height_pt;
                        at_top = false;
                        lines_on_col += 1;
                    }
                    if line.ends_with_column_break {
                        if l_idx + 1 < active_lines.len() || b_idx + 1 < total_blocks {
                            let resume_tok = line.token_end;
                            let apply_lead_before = l_idx == 0
                                && is_bare_col_brk
                                && l_idx + 1 < active_lines.len()
                                && ir.space_before_pt > 0.0
                                && !ir.before_auto;
                            if !next_col(&mut col, &mut y, &mut at_top, &mut prev_meta) {
                                return false;
                            }
                            if apply_lead_before {
                                y += ir.space_before_pt;
                            }
                            lines_on_col = 0;
                            if let PreparedBlock::Paragraph {
                                lines: next_ls,
                                drop_cap_balance: next_dcb,
                                ..
                            } = &col_blocks[col][b_idx]
                            {
                                let next_slice = next_dcb
                                    .as_ref()
                                    .map_or(next_ls.as_slice(), |(dl, _)| dl.as_slice());
                                if !std::ptr::eq(active_lines.as_ptr(), next_slice.as_ptr()) {
                                    active_lines = next_slice;
                                    l_idx = active_lines
                                        .iter()
                                        .position(|ol| ol.token_end > resume_tok)
                                        .unwrap_or(active_lines.len());
                                    continue;
                                }
                            }
                        }
                    }
                    l_idx += 1;
                }
                if dc_min_h > 0.0 && y < dc_start_y + dc_min_h {
                    if dc_start_y + dc_min_h > col_limit_h + 0.05 {
                        return false;
                    }
                    y = dc_start_y + dc_min_h;
                }
                y += pbdr_bot;
                prev_meta = Some(meta.clone());
            }
            PreparedBlock::Table { table, meta, .. } => {
                if sub_start >= table.rows.len() || table.floating.is_some() {
                    continue;
                }
                if sub_start == 0 {
                    let gap = compute_inter_block_gap(prev_meta.as_ref(), meta, settings, at_top, false);
                    y += gap;
                }
                let hdr_cnt = table.rows.iter().take_while(|r| r.is_header).count();
                let hdr_h: f64 = table.rows[..hdr_cnt].iter().map(|r| r.height_pt).sum();
                for (r_idx, row) in table.rows.iter().enumerate().skip(sub_start) {
                    if !at_top && y + row.height_pt > col_limit_h + 0.25 {
                        if !next_col(&mut col, &mut y, &mut at_top, &mut prev_meta) {
                            return false;
                        }
                        if r_idx >= hdr_cnt && hdr_cnt > 0 {
                            y += hdr_h;
                        }
                    }
                    if y + row.height_pt > col_limit_h + 0.25 {
                        return false;
                    }
                    y += row.height_pt;
                    at_top = false;
                }
                prev_meta = Some(meta.clone());
            }
        }
    }

    true
}
