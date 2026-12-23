//! Native Microsoft Word table column sizing & AutoFit engine (ECMA-376 §17.4.53–54).
//!
//! Computes exact intrinsic cell bounds (`min_word_width` and `max_line_width`) using
//! the real `FontPool` + `rustybuzz` shaper (including images, math boxes, list markers,
//! nested tables, cell margins, horizontal borders, `noWrap`, and `textDirection`), and
//! resolves final column track widths for both `tblLayout="autofit"` and `tblLayout="fixed"`.

use super::font_pool::FontPool;
use super::ir::*;
use super::linebreak::{FieldEvalContext, MathMeasurer};
use super::shaper::shape_text_run;

/// Final resolved horizontal geometry of a table.
#[derive(Debug, Clone)]
pub struct ResolvedTableGrid {
    pub col_widths_pt: Vec<f64>,
    /// Cumulative x-offsets of length `col_widths_pt.len() + 1` (in points, relative to table origin).
    pub col_x_offsets_pt: Vec<f64>,
    /// Horizontal offset of the table's left edge relative to the containing column origin.
    pub table_x_offset_pt: f64,
    pub total_width_pt: f64,
    /// Effective table cell half-spacing in points (`<w:tblCellSpacing>`).
    pub cell_spacing_pt: f64,
}

impl ResolvedTableGrid {
    /// Returns `(x_offset_pt, width_pt)` of logical column span `[c0..c1)`, mirroring visually
    /// right-to-left when `<w:bidiVisual/>` is enabled on the table.
    pub fn cell_bounds(&self, c0: usize, c1: usize, bidi_visual: bool) -> (f64, f64) {
        let x0 = self.col_x_offsets_pt.get(c0).copied().unwrap_or(0.0);
        let x1 = self.col_x_offsets_pt.get(c1).copied().unwrap_or(self.total_width_pt);
        let w = (x1 - x0).max(4.0);
        if bidi_visual {
            ((self.total_width_pt - x1).max(0.0), w)
        } else {
            (x0, w)
        }
    }
}

/// Intrinsic horizontal width bounds of a single table cell (including cell margins and borders).
#[derive(Debug, Clone, Copy, Default)]
pub struct CellIntrinsicWidths {
    /// Minimum width required without breaking an unbreakable word, image, math box, or nested block.
    pub min_word_pt: f64,
    /// Natural unwrapped width of the widest paragraph line or nested table inside the cell.
    pub max_line_pt: f64,
}

/// Resolves exact column widths, x-offsets, and table alignment offset for `tbl` within `avail_w`.
pub fn resolve_table_grid(
    tbl: &TableIR,
    avail_w: f64,
    is_nested: bool,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> ResolvedTableGrid {
    let eff_cs = effective_table_cell_spacing(tbl);
    let n_cols = compute_effective_column_count(tbl);
    if n_cols == 0 || tbl.rows.is_empty() {
        return ResolvedTableGrid {
            col_widths_pt: Vec::new(),
            col_x_offsets_pt: vec![0.0],
            table_x_offset_pt: tbl.indent_pt,
            total_width_pt: 0.0,
            cell_spacing_pt: eff_cs,
        };
    }

    let base_avail_w = avail_w.max(36.0);
    let eff_align = effective_table_align(tbl);
    // Inline visual RTL tables start at the right text edge. An anchored
    // table gets its physical origin from the floating positioning rules.
    let rtl_start = tbl.bidi_visual && tbl.floating.is_none();
    let center_autofit_overflows_col = eff_align == TableAlign::Center
        && !tbl.is_fixed_layout
        && matches!(tbl.tbl_width, TableWidthSpec::Auto)
        && tbl.rows.first().is_some_and(|r| {
            let tcw_sum: f64 = r
                .cells
                .iter()
                .filter_map(|c| match c.tc_width {
                    TableWidthSpec::Dxa(w) if w > 0.0 => Some(w),
                    _ => None,
                })
                .sum();
            tcw_sum > base_avail_w + 1.0
        });
    // Word 2007/2010 aligns the first cell's leading text edge with the
    // text margin. AutoFit can use both outer insets, including for a
    // centered grid whose explicit widths overflow a narrow column.
    let (legacy_start_overhang, legacy_end_overhang) = if !is_nested
        && settings.compatibility_mode <= 14
        && settings.has_settings_xml
        && (eff_align == TableAlign::Left || center_autofit_overflows_col)
    {
        let first_margin = tbl
            .rows
            .first()
            .and_then(|r| r.cells.first())
            .filter(|c| c.grid_col == 0)
            .map_or(0.0, |c| {
                let start_border = if rtl_start { tbl.tbl_borders.right } else { tbl.tbl_borders.left };
                let leading = if rtl_start {
                    c.margins.right_pt
                } else if tbl.legacy_start_only_left_overhang {
                    tbl.default_cell_margins.left_pt.max(5.4)
                } else {
                    c.margins.left_pt
                };
                leading + if eff_cs > 0.0 && start_border.is_none() {
                    eff_cs
                } else {
                    0.0
                }
            });
        let last_margin = tbl
            .rows
            .first()
            .and_then(|r| r.cells.last())
            .filter(|c| c.grid_col + c.col_span >= n_cols)
            .map_or(0.0, |c| {
                if rtl_start { c.margins.left_pt } else { c.margins.right_pt }
            });
        (first_margin, last_margin)
    } else {
        (0.0, 0.0)
    };

    let legacy_overhang = if tbl.indent_pt.abs() < 0.1
        && (legacy_start_overhang > 0.0 || legacy_end_overhang > 0.0)
    {
        legacy_start_overhang + legacy_end_overhang
    } else {
        0.0
    };
    let eff_avail_w = if !tbl.is_fixed_layout && matches!(tbl.tbl_width, TableWidthSpec::Auto) {
        base_avail_w + legacy_overhang
    } else {
        base_avail_w
    };
    let pct_overhang = if tbl.indent_pt <= legacy_start_overhang + 0.5
        && (legacy_start_overhang > 0.0 || legacy_end_overhang > 0.0)
    {
        legacy_start_overhang + legacy_end_overhang
    } else if !is_nested
        && !settings.has_settings_xml
        && matches!(tbl.tbl_width, TableWidthSpec::Pct(_))
        && eff_align == TableAlign::Left
        && tbl.indent_pt.abs() < 0.1
    {
        let first_l = tbl
            .rows
            .first()
            .and_then(|r| r.cells.first())
            .filter(|c| c.grid_col == 0)
            .map_or(0.0, |c| c.margins.left_pt);
        let last_r = tbl
            .rows
            .first()
            .and_then(|r| r.cells.last())
            .filter(|c| c.grid_col + c.col_span >= n_cols)
            .map_or(0.0, |c| c.margins.right_pt);
        first_l + last_r
    } else {
        legacy_overhang
    };
    let pct_basis_w = if matches!(tbl.tbl_width, TableWidthSpec::Pct(_)) {
        base_avail_w + pct_overhang
    } else {
        base_avail_w
    };
    let explicit_tbl_w = tbl.tbl_width.resolve(pct_basis_w);
    let is_tbl_pct = matches!(tbl.tbl_width, TableWidthSpec::Pct(_));
    let is_tbl_dxa = matches!(tbl.tbl_width, TableWidthSpec::Dxa(_));
    let budget_w = explicit_tbl_w.unwrap_or(eff_avail_w).max(36.0);

    // Measure intrinsic widths of every cell and gather per-column `tcW` declarations.
    let mut col_min = vec![0.0f64; n_cols];
    let mut col_max = vec![0.0f64; n_cols];
    let mut col_has_content = vec![false; n_cols];
    let mut col_dxa_vals: Vec<Vec<f64>> = vec![Vec::new(); n_cols];
    let mut col_pct_vals: Vec<Vec<f64>> = vec![Vec::new(); n_cols];
    let mut col_auto_cnt = vec![0usize; n_cols];
    let mut col_single_cnt = vec![0usize; n_cols];
    let mut col_spanned = vec![false; n_cols];
    let mut col_auto_unwrapped = vec![0.0f64; n_cols];

    let mut spanned_intrinsics: Vec<(usize, usize, CellIntrinsicWidths)> = Vec::new();
    let mut spanned_tcw: Vec<(usize, usize, TableWidthSpec)> = Vec::new();
    let mut edge_specs: Vec<(usize, usize, f64)> = Vec::new();

    for row in &tbl.rows {
        if row.grid_before > 0 {
            if let Some(wb) = row.w_before.resolve(budget_w) {
                edge_specs.push((0, row.grid_before.min(n_cols), wb));
            }
        }
        let mut last_end = row.grid_before.min(n_cols);
        for cell in &row.cells {
            if cell.grid_col >= n_cols {
                continue;
            }
            let c0 = cell.grid_col;
            let sp = cell.col_span.max(1).min(n_cols - c0);
            let c1 = c0 + sp;
            last_end = last_end.max(c1);

            let intr = if tbl.is_fixed_layout && !tbl.grid_cols_pt.is_empty() {
                // Fixed tables with a complete grid do not need expensive shaping unless grid entries are missing.
                let needs_measure = tbl.grid_cols_pt.len() < n_cols
                    || tbl.grid_cols_pt[..n_cols].iter().any(|&w| w < 0.04);
                if needs_measure {
                    measure_cell_intrinsic_widths(cell, eff_cs, settings, pool, math_measurer, field_ctx)
                } else {
                    CellIntrinsicWidths::default()
                }
            } else {
                measure_cell_intrinsic_widths(cell, eff_cs, settings, pool, math_measurer, field_ctx)
            };

            let has_vis = cell_has_visible_content(cell);
            if sp == 1 {
                col_single_cnt[c0] += 1;
                if has_vis {
                    col_has_content[c0] = true;
                }
                col_min[c0] = col_min[c0].max(intr.min_word_pt);
                col_max[c0] = col_max[c0].max(intr.max_line_pt);
                match cell.tc_width {
                    TableWidthSpec::Dxa(w) if w > 0.0 => col_dxa_vals[c0].push(w),
                    TableWidthSpec::Pct(p) if p > 0.0 => col_pct_vals[c0].push(p),
                    _ => {
                        col_auto_cnt[c0] += 1;
                        if !cell.no_wrap {
                            col_auto_unwrapped[c0] = col_auto_unwrapped[c0].max(intr.max_line_pt);
                        }
                    }
                }
            } else {
                for flag in &mut col_spanned[c0..c1] {
                    *flag = true;
                }
                if has_vis {
                    for flag in &mut col_has_content[c0..c1] {
                        *flag = true;
                    }
                }
                if intr.min_word_pt > 0.0 || intr.max_line_pt > 0.0 {
                    spanned_intrinsics.push((c0, c1, intr));
                }
                if !matches!(cell.tc_width, TableWidthSpec::Auto) {
                    spanned_tcw.push((c0, c1, cell.tc_width));
                }
            }
        }
        if row.grid_after > 0 && last_end < n_cols {
            let after_end = (last_end + row.grid_after).min(n_cols);
            if let Some(wa) = row.w_after.resolve(budget_w) {
                edge_specs.push((last_end, after_end, wa));
            }
        }
    }

    let single_col_min = col_min.clone();
    // Distribute spanning cells' intrinsic min/max deficits across their covered columns.
    for (c0, c1, intr) in &spanned_intrinsics {
        distribute_span_floor(&mut col_min[*c0..*c1], intr.min_word_pt, &col_max[*c0..*c1]);
        distribute_span_floor(&mut col_max[*c0..*c1], intr.max_line_pt, &col_min[*c0..*c1]);
    }
    for c in 0..n_cols {
        col_max[c] = col_max[c].max(col_min[c]);
    }

    // Prepare raw grid baseline from `<w:tblGrid>`.
    let mut grid_base = vec![0.0f64; n_cols];
    for (i, &w) in tbl.grid_cols_pt.iter().take(n_cols).enumerate() {
        if w > 0.0 {
            grid_base[i] = w;
        }
    }

    // Determine single-column explicit preference per track (median of dxa / pct declarations).
    let mut pref_dxa: Vec<Option<f64>> = vec![None; n_cols];
    let mut pref_pct: Vec<Option<f64>> = vec![None; n_cols];
    for c in 0..n_cols {
        if !col_dxa_vals[c].is_empty() {
            pref_dxa[c] = Some(median_f64(&col_dxa_vals[c]));
        }
        if !col_pct_vals[c].is_empty() {
            pref_pct[c] = Some(median_f64(&col_pct_vals[c]));
        }
    }

    let col_widths_pt = if tbl.is_fixed_layout {
        resolve_fixed_columns(
            tbl,
            n_cols,
            &grid_base,
            &pref_dxa,
            &pref_pct,
            &spanned_tcw,
            &edge_specs,
            &col_min,
            &col_max,
            explicit_tbl_w,
            is_tbl_pct,
            is_tbl_dxa,
            eff_avail_w,
        )
    } else {
        resolve_autofit_columns(
            tbl,
            n_cols,
            &grid_base,
            &pref_dxa,
            &pref_pct,
            &col_auto_cnt,
            &col_single_cnt,
            &col_spanned,
            &col_auto_unwrapped,
            &col_has_content,
            &spanned_tcw,
            &edge_specs,
            &col_min,
            &single_col_min,
            &col_max,
            explicit_tbl_w,
            is_tbl_pct,
            is_tbl_dxa,
            eff_avail_w,
        )
    };

    let mut col_x_offsets_pt = Vec::with_capacity(n_cols + 1);
    let mut acc = 0.0f64;
    for &w in &col_widths_pt {
        col_x_offsets_pt.push(acc);
        acc += w;
    }
    col_x_offsets_pt.push(acc);
    let total_width_pt = acc;

    let start_inset = tbl.indent_pt - legacy_start_overhang.max(0.0);
    let table_x_offset_pt = match eff_align {
        TableAlign::Left if rtl_start => {
            // Preserve a full-width grid when rounding of the stored widths
            // and borders leaves the two origins within half a point.
            let mirrored = base_avail_w - total_width_pt - start_inset;
            if (mirrored - start_inset).abs() <= 0.5 {
                start_inset
            } else {
                mirrored
            }
        }
        TableAlign::Left => start_inset,
        TableAlign::Center => (base_avail_w - total_width_pt) * 0.5,
        TableAlign::Right if rtl_start => 0.0,
        TableAlign::Right => base_avail_w - total_width_pt,
    };

    ResolvedTableGrid {
        col_widths_pt,
        col_x_offsets_pt,
        table_x_offset_pt,
        total_width_pt,
        cell_spacing_pt: eff_cs,
    }
}

/// Measures a cell's intrinsic `(min_word_pt, max_line_pt)` including cell margins, borders,
/// `noWrap`, `textDirection`, images, math formulas, list markers, and nested tables.
pub fn measure_cell_intrinsic_widths(
    cell: &TableCellIR,
    cell_spacing_pt: f64,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> CellIntrinsicWidths {
    let margins_lr = cell.margins.left_pt + cell.margins.right_pt;
    let border_lr = cell.borders.left.map_or(0.0, |b| b.width_pt * 0.5)
        + cell.borders.right.map_or(0.0, |b| b.width_pt * 0.5);
    let chrome_lr = margins_lr + border_lr + cell_spacing_pt * 2.0;

    if cell.v_merge == VMergeKind::Continue {
        return CellIntrinsicWidths {
            min_word_pt: chrome_lr,
            max_line_pt: chrome_lr,
        };
    }

    // Vertical text advances along row height rather than horizontal column width.
    if cell.text_direction.is_vertical() {
        let mut line_h_min = 0.0f64;
        let mut total_h = 0.0f64;
        for block in &cell.blocks {
            if let BlockIR::Paragraph(p) = block {
                let lh = (p.p_mark_style.word_single_ratio * p.p_mark_style.size_pt).max(10.0);
                line_h_min = line_h_min.max(lh);
                total_h += lh;
            }
        }
        let min_w = (line_h_min + chrome_lr).max(chrome_lr);
        let max_w = (total_h.max(line_h_min) + chrome_lr).max(min_w);
        return CellIntrinsicWidths {
            min_word_pt: min_w,
            max_line_pt: max_w,
        };
    }

    let mut min_w = chrome_lr;
    let mut max_w = chrome_lr;

    for block in &cell.blocks {
        match block {
            BlockIR::Paragraph(p) => {
                let (p_min, p_max) =
                    measure_paragraph_intrinsic_widths(p, settings, pool, math_measurer, field_ctx);
                if p_min > 0.0 {
                    min_w = min_w.max(p_min + chrome_lr + 0.25);
                }
                if p_max > 0.0 {
                    max_w = max_w.max(p_max + chrome_lr + 0.25);
                }
            }
            BlockIR::Table(nested) => {
                let (n_min, n_max) =
                    measure_nested_table_intrinsic_bounds(nested, settings, pool, math_measurer, field_ctx);
                min_w = min_w.max(n_min + chrome_lr);
                max_w = max_w.max(n_max + chrome_lr);
            }
        }
    }

    if cell.no_wrap {
        min_w = max_w;
    }

    CellIntrinsicWidths {
        min_word_pt: min_w,
        max_line_pt: max_w.max(min_w),
    }
}

fn measure_nested_table_intrinsic_bounds(
    tbl: &TableIR,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> (f64, f64) {
    let n_cols = compute_effective_column_count(tbl);
    if n_cols == 0 {
        return (0.0, 0.0);
    }
    if let TableWidthSpec::Dxa(w) = tbl.tbl_width {
        if tbl.is_fixed_layout {
            return (w, w);
        }
    }
    let cs = effective_table_cell_spacing(tbl);
    let mut c_min = vec![0.0f64; n_cols];
    let mut c_max = vec![0.0f64; n_cols];
    for (ci, &gw) in tbl.grid_cols_pt.iter().take(n_cols).enumerate() {
        if gw > 0.5 {
            c_max[ci] = c_max[ci].max(gw);
        }
    }
    for row in &tbl.rows {
        for cell in &row.cells {
            if cell.grid_col >= n_cols {
                continue;
            }
            let c0 = cell.grid_col;
            let sp = cell.col_span.max(1).min(n_cols - c0);
            let intr = measure_cell_intrinsic_widths(cell, cs, settings, pool, math_measurer, field_ctx);
            let pref_dxa = match cell.tc_width {
                TableWidthSpec::Dxa(w) if w > 0.5 => Some(w),
                _ => None,
            };
            let cell_max = pref_dxa.map_or(intr.max_line_pt, |w| intr.max_line_pt.max(w));
            let cell_min = if intr.min_word_pt <= 0.5 {
                pref_dxa.unwrap_or(0.0)
            } else {
                intr.min_word_pt
            };
            if sp == 1 {
                c_min[c0] = c_min[c0].max(cell_min);
                c_max[c0] = c_max[c0].max(cell_max);
            } else {
                distribute_span_floor(&mut c_min[c0..c0 + sp], cell_min, &c_max[c0..c0 + sp]);
                distribute_span_floor(&mut c_max[c0..c0 + sp], cell_max, &c_min[c0..c0 + sp]);
            }
        }
    }
    let indent_pad = tbl.indent_pt.max(0.0);
    let s_min: f64 = c_min.iter().sum::<f64>() + indent_pad;
    let s_max: f64 = c_max.iter().sum::<f64>() + indent_pad;
    if let TableWidthSpec::Dxa(w) = tbl.tbl_width {
        let w_tot = w + indent_pad;
        (s_min.max(w_tot.min(s_max)), s_max.max(w_tot))
    } else {
        (s_min, s_max.max(s_min))
    }
}

fn measure_paragraph_intrinsic_widths(
    para: &ParagraphIR,
    settings: &WordLayoutSettings,
    pool: &mut FontPool,
    math_measurer: &mut dyn MathMeasurer,
    field_ctx: Option<FieldEvalContext>,
) -> (f64, f64) {
    let base_ind = para.ind_left_pt.max(0.0) + para.ind_right_pt.max(0.0);
    let first_ind = (para.ind_left_pt + para.ind_first_line_pt).max(0.0) + para.ind_right_pt.max(0.0);

    let mut min_word = 0.0f64;
    let mut max_line = 0.0f64;

    let mut cur_line_w = 0.0f64;
    let mut cur_word_w = 0.0f64;
    let mut trailing_space_w = 0.0f64;
    let mut line_idx = 0usize;
    let mut word_idx = 0usize;
    let mut seen_visible_on_line = false;

    if let Some(ref lm) = para.list_marker {
        if !lm.text.is_empty() {
            let segs = shape_text_run(pool, &lm.text, &lm.style, para.bidi || lm.style.rtl);
            let mw: f64 = segs.iter().map(|s| s.width_pt).sum();
            let gap = match lm.suffix {
                MarkerSuffixKind::Tab => (para.ind_left_pt - (para.ind_left_pt + para.ind_first_line_pt + mw))
                    .max(lm.style.size_pt * 0.4),
                MarkerSuffixKind::Space => lm.style.size_pt * 0.25,
                MarkerSuffixKind::Nothing => 0.0,
            };
            cur_line_w += mw + gap;
            min_word = min_word.max(mw + gap + first_ind);
        }
    }

    let flush_word = |cur_w: &mut f64, min_w: &mut f64, w_idx: &mut usize| {
        if *cur_w > 0.0 {
            let ind = if *w_idx == 0 { first_ind } else { base_ind };
            *min_w = min_w.max(*cur_w + ind);
            *cur_w = 0.0;
            *w_idx += 1;
        }
    };

    let flush_line = |cur_l: &mut f64,
                      trail_sp: &mut f64,
                      max_l: &mut f64,
                      l_idx: &mut usize,
                      seen_vis: &mut bool| {
        let vis_w = (*cur_l - *trail_sp).max(0.0);
        if vis_w > 0.0 {
            let ind = if *l_idx == 0 { first_ind } else { base_ind };
            *max_l = max_l.max(vis_w + ind);
        }
        *cur_l = 0.0;
        *trail_sp = 0.0;
        *l_idx += 1;
        *seen_vis = false;
    };

    for inl in &para.inlines {
        match inl {
            InlineIR::Text(run) | InlineIR::BorderedText { run, .. } => {
                measure_text_into_bounds(
                    &run.text,
                    &run.style,
                    para.bidi || run.style.rtl,
                    pool,
                    &mut cur_line_w,
                    &mut cur_word_w,
                    &mut trailing_space_w,
                    &mut min_word,
                    &mut max_line,
                    &mut line_idx,
                    &mut word_idx,
                    &mut seen_visible_on_line,
                    first_ind,
                    base_ind,
                );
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
                measure_text_into_bounds(
                    &resolved,
                    style,
                    para.bidi || style.rtl,
                    pool,
                    &mut cur_line_w,
                    &mut cur_word_w,
                    &mut trailing_space_w,
                    &mut min_word,
                    &mut max_line,
                    &mut line_idx,
                    &mut word_idx,
                    &mut seen_visible_on_line,
                    first_ind,
                    base_ind,
                );
            }
            InlineIR::FootnoteRef {
                mark_text, style, ..
            } => {
                if !mark_text.is_empty() {
                    let segs = shape_text_run(pool, mark_text, style, false);
                    let w: f64 = segs.iter().map(|s| s.width_pt).sum();
                    cur_word_w += w;
                    cur_line_w += w;
                    trailing_space_w = 0.0;
                    seen_visible_on_line = true;
                }
            }
            InlineIR::Tab(_) | InlineIR::PositionalTab { .. } => {
                flush_word(&mut cur_word_w, &mut min_word, &mut word_idx);
                let step = settings.default_tab_stop_pt.clamp(12.0, 36.0);
                cur_line_w += step;
                trailing_space_w = 0.0;
            }
            InlineIR::LineBreak
            | InlineIR::StyledLineBreak(_)
            | InlineIR::ClearBreak(_)
            | InlineIR::ColumnBreak
            | InlineIR::PageBreak => {
                flush_word(&mut cur_word_w, &mut min_word, &mut word_idx);
                flush_line(
                    &mut cur_line_w,
                    &mut trailing_space_w,
                    &mut max_line,
                    &mut line_idx,
                    &mut seen_visible_on_line,
                );
            }
            InlineIR::InlineImage(img) => {
                flush_word(&mut cur_word_w, &mut min_word, &mut word_idx);
                let ind = if word_idx == 0 { first_ind } else { base_ind };
                min_word = min_word.max(img.width_pt + ind);
                word_idx += 1;
                cur_line_w += img.width_pt;
                trailing_space_w = 0.0;
                seen_visible_on_line = true;
            }
            InlineIR::InlineComposite(comp) => {
                flush_word(&mut cur_word_w, &mut min_word, &mut word_idx);
                let ind = if word_idx == 0 { first_ind } else { base_ind };
                min_word = min_word.max(comp.width_pt + ind);
                word_idx += 1;
                cur_line_w += comp.width_pt;
                trailing_space_w = 0.0;
                seen_visible_on_line = true;
            }
            InlineIR::Ruby(rb) => {
                flush_word(&mut cur_word_w, &mut min_word, &mut word_idx);
                let measure_runs = |runs: &[TextRunIR], pool: &mut FontPool| -> f64 {
                    runs.iter()
                        .map(|r| {
                            super::shaper::shape_text_run(pool, &r.text, &r.style, false)
                                .iter()
                                .map(|s| s.width_pt)
                                .sum::<f64>()
                        })
                        .sum()
                };
                let bw = measure_runs(&rb.base, pool);
                let gw = measure_runs(&rb.guide, pool);
                let rw = bw.max(gw).max(0.5);
                let ind = if word_idx == 0 { first_ind } else { base_ind };
                min_word = min_word.max(rw + ind);
                word_idx += 1;
                cur_line_w += rw;
                trailing_space_w = 0.0;
                seen_visible_on_line = true;
            }
            InlineIR::Math(math) => {
                if let Some(m) = math_measurer.measure_native_math(math, pool) {
                    flush_word(&mut cur_word_w, &mut min_word, &mut word_idx);
                    let ind = if word_idx == 0 { first_ind } else { base_ind };
                    let effective_min_w = if m.width_pt > 54.0 && !math.nodes.is_empty() {
                        let chunks =
                            super::linebreak::split_oversized_math_nodes(&math.nodes, math.display);
                        if chunks.len() > 1 {
                            chunks
                                .into_iter()
                                .filter_map(|cn| {
                                    let sub = super::math_layout::MathIR {
                                        nodes: cn,
                                        display: math.display,
                                        size_pt: math.size_pt,
                                        para_size_pt: math.para_size_pt,
                                        color: math.color,
                                        left_pad_em: 0.0,
                                        right_pad_em: 0.0,
                                        has_revision: math.has_revision,
                                    };
                                    math_measurer
                                        .measure_native_math(&sub, pool)
                                        .map(|sm| sm.width_pt)
                                })
                                .fold(0.0f64, f64::max)
                                .min(m.width_pt)
                        } else {
                            m.width_pt
                        }
                    } else {
                        m.width_pt
                    };
                    min_word = min_word.max(effective_min_w + ind);
                    word_idx += 1;
                    cur_line_w += m.width_pt;
                    trailing_space_w = 0.0;
                    seen_visible_on_line = true;
                }
            }
            InlineIR::MathFallback(math) => {
                if let Some(m) = math_measurer.measure_math(math) {
                    flush_word(&mut cur_word_w, &mut min_word, &mut word_idx);
                    let ind = if word_idx == 0 { first_ind } else { base_ind };
                    min_word = min_word.max(m.width_pt + ind);
                    word_idx += 1;
                    cur_line_w += m.width_pt;
                    trailing_space_w = 0.0;
                    seen_visible_on_line = true;
                }
            }
            InlineIR::CombinedText(cb) => {
                let top_w: f64 = cb
                    .top
                    .iter()
                    .flat_map(|r| shape_text_run(pool, &r.text, &r.style, false))
                    .map(|s| s.width_pt)
                    .sum();
                let bot_w: f64 = cb
                    .bottom
                    .iter()
                    .flat_map(|r| shape_text_run(pool, &r.text, &r.style, false))
                    .map(|s| s.width_pt)
                    .sum();
                let br_w = if cb.brackets == CombineBracketsKind::None {
                    0.0
                } else {
                    cb.base_style.size_pt * 0.8
                };
                let w = top_w.max(bot_w) + br_w;
                flush_word(&mut cur_word_w, &mut min_word, &mut word_idx);
                let ind = if word_idx == 0 { first_ind } else { base_ind };
                min_word = min_word.max(w + ind);
                word_idx += 1;
                cur_line_w += w;
                trailing_space_w = 0.0;
                seen_visible_on_line = true;
            }
            InlineIR::ReviewAnchor(_) => {}
        }
    }

    flush_word(&mut cur_word_w, &mut min_word, &mut word_idx);
    flush_line(
        &mut cur_line_w,
        &mut trailing_space_w,
        &mut max_line,
        &mut line_idx,
        &mut seen_visible_on_line,
    );

    (min_word, max_line.max(min_word))
}

#[allow(clippy::too_many_arguments)]
fn measure_text_into_bounds(
    text: &str,
    style: &ResolvedRunStyle,
    rtl: bool,
    pool: &mut FontPool,
    cur_line_w: &mut f64,
    cur_word_w: &mut f64,
    trailing_space_w: &mut f64,
    min_word: &mut f64,
    max_line: &mut f64,
    line_idx: &mut usize,
    word_idx: &mut usize,
    seen_visible_on_line: &mut bool,
    first_ind: f64,
    base_ind: f64,
) {
    let mut idx = 0usize;
    while idx < text.len() {
        let rest = &text[idx..];
        let first_ch = rest.chars().next().unwrap();

        if first_ch == '\n' {
            if *cur_word_w > 0.0 {
                let ind = if *word_idx == 0 { first_ind } else { base_ind };
                *min_word = min_word.max(*cur_word_w + ind);
                *cur_word_w = 0.0;
                *word_idx += 1;
            }
            let vis_w = (*cur_line_w - *trailing_space_w).max(0.0);
            if vis_w > 0.0 {
                let ind = if *line_idx == 0 { first_ind } else { base_ind };
                *max_line = max_line.max(vis_w + ind);
            }
            *cur_line_w = 0.0;
            *trailing_space_w = 0.0;
            *line_idx += 1;
            *seen_visible_on_line = false;
            idx += 1;
            continue;
        }
        if first_ch == '\r' {
            idx += 1;
            continue;
        }
        if first_ch == '\t' {
            if *cur_word_w > 0.0 {
                let ind = if *word_idx == 0 { first_ind } else { base_ind };
                *min_word = min_word.max(*cur_word_w + ind);
                *cur_word_w = 0.0;
                *word_idx += 1;
            }
            *cur_line_w += 18.0;
            *trailing_space_w = 0.0;
            idx += 1;
            continue;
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
            if *cur_word_w > 0.0 {
                let ind = if *word_idx == 0 { first_ind } else { base_ind };
                *min_word = min_word.max(*cur_word_w + ind);
                *cur_word_w = 0.0;
                *word_idx += 1;
            }
            if *seen_visible_on_line {
                let segs = shape_text_run(pool, &rest[..len], style, rtl);
                let sp_w: f64 = segs.iter().map(|s| s.width_pt).sum();
                *cur_line_w += sp_w;
                *trailing_space_w += sp_w;
            }
            idx += len;
            continue;
        }

        if is_breakable_cjk(first_ch) {
            let mut len = first_ch.len_utf8();
            for ch in rest[len..].chars() {
                if is_cjk_no_start_punct(ch) {
                    len += ch.len_utf8();
                } else {
                    break;
                }
            }
            let segs = shape_text_run(pool, &rest[..len], style, rtl);
            let w: f64 = segs.iter().map(|s| s.width_pt).sum();
            *cur_word_w += w;
            let ind = if *word_idx == 0 { first_ind } else { base_ind };
            *min_word = min_word.max(*cur_word_w + ind);
            *cur_word_w = 0.0;
            *word_idx += 1;
            *cur_line_w += w;
            *trailing_space_w = 0.0;
            *seen_visible_on_line = true;
            idx += len;
            continue;
        }

        let mut len = 0usize;
        let mut ended_at_hyphen = false;
        for ch in rest.chars() {
            if ch == '\n' || ch == '\r' || ch == '\t' || is_breakable_space(ch) {
                break;
            }
            if len > 0 && is_breakable_cjk(ch) {
                break;
            }
            len += ch.len_utf8();
            if matches!(
                ch,
                '-' | '\u{2010}' | '\u{2013}' | '\u{2014}' | '\u{00AD}' | '\u{200B}'
            ) {
                ended_at_hyphen = true;
                break;
            }
        }
        let segs = shape_text_run(pool, &rest[..len], style, rtl);
        let w: f64 = segs.iter().map(|s| s.width_pt).sum();
        *cur_word_w += w;
        *cur_line_w += w;
        *trailing_space_w = 0.0;
        *seen_visible_on_line = true;
        if ended_at_hyphen {
            let ind = if *word_idx == 0 { first_ind } else { base_ind };
            *min_word = min_word.max(*cur_word_w + ind);
            *cur_word_w = 0.0;
            *word_idx += 1;
        }
        idx += len;
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_fixed_columns(
    tbl: &TableIR,
    n_cols: usize,
    grid_base: &[f64],
    pref_dxa: &[Option<f64>],
    pref_pct: &[Option<f64>],
    spanned_tcw: &[(usize, usize, TableWidthSpec)],
    edge_specs: &[(usize, usize, f64)],
    col_min: &[f64],
    col_max: &[f64],
    explicit_tbl_w: Option<f64>,
    is_tbl_pct: bool,
    is_tbl_dxa: bool,
    avail_w: f64,
) -> Vec<f64> {
    let target_w = explicit_tbl_w.unwrap_or(avail_w).max(36.0);
    let mut widths = grid_base.to_vec();

    // Fill missing/zero grid tracks from single-column `tcW`.
    for c in 0..n_cols {
        if widths[c] < 0.04 {
            if let Some(d) = pref_dxa[c] {
                widths[c] = d;
            } else if let Some(p) = pref_pct[c] {
                widths[c] = p * target_w;
            }
        }
    }

    // Apply edge (`wBefore` / `wAfter`) and spanning `tcW` constraints to missing tracks.
    apply_span_and_edge_preferences(&mut widths, spanned_tcw, edge_specs, target_w);

    // Replace uniform placeholder grids when explicit single-column `tcW` values diverge.
    if n_cols >= 2 && widths.iter().all(|&w| w >= 0.04) {
        let g_min = widths.iter().copied().fold(f64::INFINITY, f64::min);
        let g_max = widths.iter().copied().fold(0.0f64, f64::max);
        if (g_max - g_min) < 2.0 {
            let cand: Option<Vec<f64>> = (0..n_cols)
                .map(|c| pref_dxa[c].or_else(|| pref_pct[c].map(|p| p * target_w)))
                .collect();
            if let Some(c_vec) = cand {
                let c_min = c_vec.iter().copied().fold(f64::INFINITY, f64::min);
                let c_max = c_vec.iter().copied().fold(0.0f64, f64::max);
                if (c_max - c_min) > 4.0 {
                    widths = c_vec;
                }
            }
        }
    }

    // For auto-width fixed tables (including nested tables) whose stale `<w:tblGrid>` overflows
    // the container by >15%, prefer explicit single-column `dxa` `<w:tcW>` widths when all
    // columns specify them and their sum fits cleanly within `avail_w`.
    if !is_tbl_dxa && !is_tbl_pct && n_cols >= 2 {
        let grid_sum: f64 = widths.iter().sum();
        if grid_sum > avail_w * 1.15 {
            if let Some(c_vec) = (0..n_cols)
                .map(|c| pref_dxa[c])
                .collect::<Option<Vec<f64>>>()
            {
                let c_sum: f64 = c_vec.iter().sum();
                if c_sum >= 36.0 && c_sum <= avail_w * 1.05 {
                    widths = c_vec;
                }
            }
        }
    }

    // ECMA-376 §17.4.72: in a fixed-layout table with an explicit `<w:tblW type="dxa">` where
    // every row declares identical single-column `<w:tcW type="dxa">` widths whose `tblW`-scaled
    // proportions diverge from a stale `<w:tblGrid>` cache, MS Word scales the `<w:tcW>` widths
    // proportionally to `tblW`.
    if is_tbl_dxa && n_cols >= 2 && !tbl.rows.is_empty() {
        if let Some(ew) = explicit_tbl_w.filter(|&w| w > 36.0) {
            let mut uniform_dxa: Option<Vec<f64>> = None;
            let mut all_ok = true;
            for row in &tbl.rows {
                if row.grid_before > 0 || row.grid_after > 0 || row.cells.len() != n_cols {
                    all_ok = false;
                    break;
                }
                let mut rw: Vec<f64> = Vec::with_capacity(n_cols);
                for cell in &row.cells {
                    if cell.col_span != 1 {
                        all_ok = false;
                        break;
                    }
                    if let TableWidthSpec::Dxa(w) = cell.tc_width {
                        if w > 0.0 {
                            rw.push(w);
                        } else {
                            all_ok = false;
                            break;
                        }
                    } else {
                        all_ok = false;
                        break;
                    }
                }
                if !all_ok || rw.len() != n_cols {
                    all_ok = false;
                    break;
                }
                match &uniform_dxa {
                    None => uniform_dxa = Some(rw),
                    Some(prev)
                        if prev.len() == rw.len()
                            && prev.iter().zip(rw.iter()).all(|(a, b)| (a - b).abs() < 0.05) => {}
                    Some(_) => {
                        all_ok = false;
                        break;
                    }
                }
            }
            if all_ok {
                if let Some(tcw_pt) = uniform_dxa {
                    let sum_tcw: f64 = tcw_pt.iter().sum();
                    if sum_tcw > 1.0 {
                        let scale = ew / sum_tcw;
                        let scaled: Vec<f64> = tcw_pt.iter().map(|w| *w * scale).collect();
                        if scaled
                            .iter()
                            .zip(widths.iter())
                            .any(|(s, g)| (*s - *g).abs() > 2.0)
                        {
                            widths = scaled;
                        }
                    }
                }
            }
        }
    }

    // Fill any still-missing tracks using intrinsic content bounds or equal remainder.
    fill_remaining_zero_tracks(&mut widths, col_min, col_max, target_w, explicit_tbl_w.is_some());

    let sum_w: f64 = widths.iter().sum();
    if is_tbl_pct && sum_w > 1.0 {
        // Under fixed layout with `<w:tblW type="pct">`, when all cells lack explicit `dxa`
        // (or use percentage widths), scale the grid tracks to match the percentage table width,
        // preserving MS Word's cached complete `<w:tblGrid>` when it already sits within border
        // stroke tolerance of `target_w` (e.g. `avail_w - 0.5*(left_bdr + right_bdr)`).
        let any_dxa = pref_dxa.iter().any(Option::is_some);
        let complete_grid = tbl.grid_cols_pt.len() == n_cols
            && tbl.grid_cols_pt.iter().all(|&w| w >= 0.04);
        let pct_tol = if complete_grid { 2.5 } else { 1.0 };
        if (!any_dxa && (sum_w - target_w).abs() > pct_tol) || sum_w > target_w * 1.01 {
            let scale = target_w / sum_w;
            for w in &mut widths {
                *w *= scale;
            }
        }
    } else if is_tbl_dxa
        && sum_w > 1.0
        && (tbl.grid_cols_pt.len() < n_cols || tbl.grid_cols_pt.iter().any(|&w| w <= 0.5))
    {
        let scale = target_w / sum_w;
        for w in &mut widths {
            *w *= scale;
        }
    } else if explicit_tbl_w.is_none() && sum_w > avail_w * 1.02 && tbl.indent_pt >= -0.5 {
        // Only clamp an unspecified-width table when it overflows the text column without negative indent.
        let grid_sum: f64 = tbl.grid_cols_pt.iter().sum();
        let grid_authoritative = tbl.grid_cols_pt.len() == n_cols
            && tbl.grid_cols_pt.iter().all(|&w| w >= 0.04)
            && grid_sum <= avail_w * 1.15;
        if !grid_authoritative {
            let scale = avail_w / sum_w;
            for w in &mut widths {
                *w *= scale;
            }
        }
    }

    widths
}

#[allow(clippy::too_many_arguments)]
fn resolve_autofit_columns(
    tbl: &TableIR,
    n_cols: usize,
    grid_base: &[f64],
    pref_dxa: &[Option<f64>],
    pref_pct: &[Option<f64>],
    col_auto_cnt: &[usize],
    col_single_cnt: &[usize],
    col_spanned: &[bool],
    col_auto_unwrapped: &[f64],
    col_has_content: &[bool],
    spanned_tcw: &[(usize, usize, TableWidthSpec)],
    edge_specs: &[(usize, usize, f64)],
    col_min: &[f64],
    single_col_min: &[f64],
    col_max: &[f64],
    explicit_tbl_w: Option<f64>,
    is_tbl_pct: bool,
    is_tbl_dxa: bool,
    avail_w: f64,
) -> Vec<f64> {
    let target_w = explicit_tbl_w.unwrap_or(avail_w).max(36.0);
    let has_explicit_tbl_w = explicit_tbl_w.is_some();

    let mut is_auto_col = vec![false; n_cols];
    let mut has_pref_dxa = vec![false; n_cols];
    let mut has_pref_pct = vec![false; n_cols];

    for c in 0..n_cols {
        let total_single = col_single_cnt[c];
        if pref_dxa[c].is_some() && col_auto_cnt[c] * 2 <= total_single {
            has_pref_dxa[c] = true;
        } else if pref_pct[c].is_some() && col_auto_cnt[c] * 2 <= total_single {
            has_pref_pct[c] = true;
        } else {
            is_auto_col[c] = true;
        }
    }

    let all_auto = is_auto_col.iter().all(|&a| a);
    let any_auto = is_auto_col.iter().any(|&a| a);
    let all_pct = !any_auto && has_pref_pct.iter().all(|&p| p);

    // Case 1: Pure AutoFit (no explicit `tcW` dxa/pct on columns) — ECMA-376 §17.4.53–54.
    if all_auto {
        // When a merged (`gridSpan > 1` / `vMerge`) table carries a complete, non-uniform
        // `<w:tblGrid>` cached by MS Word, preserve those grid track proportions rather than
        // re-solving pure AutoFit from scratch.
        let has_merges = tbl.rows.iter().any(|r| {
            r.cells
                .iter()
                .any(|c| c.col_span > 1 || c.v_merge != VMergeKind::None)
        });
        let grid_complete = grid_base.iter().all(|&w| w > 0.5);
        if has_merges && grid_complete {
            let g_min = grid_base.iter().copied().fold(f64::INFINITY, f64::min);
            let g_max = grid_base.iter().copied().fold(0.0f64, f64::max);
            let grid_sum: f64 = grid_base.iter().sum();
            if (g_max - g_min) > 4.0 && grid_sum <= avail_w * 1.06 {
                let mut widths = grid_base.to_vec();
                if let Some(ew) = explicit_tbl_w {
                    if (grid_sum - ew).abs() > 2.0 {
                        let scale = ew / grid_sum;
                        for w in &mut widths {
                            *w *= scale;
                        }
                    }
                }
                return widths;
            }
        }
        let mut eff_min = col_min.to_vec();
        let mut eff_max = col_max.to_vec();
        // Preserve reasonable share for completely empty columns.
        let empty_cnt = (0..n_cols).filter(|&c| !col_has_content[c] && eff_max[c] <= 12.0).count();
        let non_empty_max: f64 = (0..n_cols)
            .filter(|&c| col_has_content[c] || eff_max[c] > 12.0)
            .map(|c| eff_max[c])
            .sum();
        if empty_cnt > 0 {
            let empty_share = ((target_w - non_empty_max).max(empty_cnt as f64 * 18.0) / empty_cnt as f64)
                .clamp(14.0, target_w / n_cols as f64);
            for c in 0..n_cols {
                if !col_has_content[c] && eff_max[c] <= 12.0 {
                    eff_min[c] = eff_min[c].max(12.0);
                    eff_max[c] = eff_max[c].max(empty_share);
                }
            }
        }
        // Apply any edge (`wBefore`/`wAfter`) minimums before interpolation.
        for &(c0, c1, w) in edge_specs {
            distribute_span_floor(&mut eff_min[c0..c1], w, &eff_max[c0..c1]);
            distribute_span_floor(&mut eff_max[c0..c1], w, &eff_min[c0..c1]);
        }

        return interpolate_autofit_tracks(&eff_min, &eff_max, target_w, has_explicit_tbl_w, avail_w);
    }

    // Case 2: All-percentage `tcW` columns under AutoFit.
    if all_pct {
        let pct_sum: f64 = pref_pct.iter().filter_map(|&p| p).sum();
        let norm_fracs: Vec<f64> = pref_pct
            .iter()
            .map(|&p| p.unwrap_or(1.0 / n_cols as f64) / pct_sum.max(1e-6))
            .collect();
        let total_target = if has_explicit_tbl_w {
            target_w
        } else {
            // For `tblW="auto"` with percentage columns, Word sizes the table to the largest
            // `max_line[c] / frac[c]` capped at `avail_w`.
            let demand = (0..n_cols)
                .map(|c| {
                    if norm_fracs[c] > 1e-4 {
                        col_max[c] / norm_fracs[c]
                    } else {
                        0.0
                    }
                })
                .fold(0.0f64, f64::max);
            if demand > 1.0 {
                demand.min(avail_w)
            } else {
                avail_w
            }
        };
        let mut widths: Vec<f64> = norm_fracs.iter().map(|&f| (f * total_target).max(8.0)).collect();
        let pct_deficit: f64 = (0..n_cols)
            .map(|c| (col_min[c] - widths[c]).max(0.0))
            .sum();
        let grid_complete = grid_base.iter().all(|&w| w > 0.5);
        let grid_sum: f64 = grid_base.iter().sum();
        let grid_matches_target = (grid_sum - total_target).abs() <= 2.5;
        let grid_deficit: f64 = (0..n_cols)
            .map(|c| (col_min[c] - grid_base[c]).max(0.0))
            .sum();
        if pct_deficit > 0.5
            && grid_complete
            && grid_matches_target
            && grid_deficit + 0.5 < pct_deficit
        {
            widths.copy_from_slice(grid_base);
        } else {
            expand_unbreakable_deficits(&mut widths, col_min, total_target.max(avail_w));
        }
        return widths;
    }

    // Case 3: Mixed `auto` + explicit `dxa`/`pct` columns under AutoFit.
    if any_auto {
        let mut widths = vec![0.0f64; n_cols];
        // If `tblGrid` is complete and already fits `avail_w` (common in Word-saved files where
        // Word cached the exact AutoFit solution into `tblGrid`), check whether all explicit `tcW`
        // and unbreakable words are satisfied by `tblGrid`.
        let grid_complete = grid_base.iter().all(|&w| w > 0.5);
        let grid_sum: f64 = grid_base.iter().sum();
        let grid_matches_tbl_w = match explicit_tbl_w {
            Some(ew) => (grid_sum - ew).abs() <= 2.0,
            None => grid_sum <= avail_w * 1.01,
        };
        let grid_respects_dxa = (0..n_cols).all(|c| {
            pref_dxa[c].is_none_or(|d| grid_base[c] + 1.0 >= d)
        });
        if grid_complete && grid_matches_tbl_w && grid_respects_dxa {
            widths.copy_from_slice(grid_base);
            // Under AutoFit with an explicit `tblW="dxa"` and mixed `tcW="dxa"` / `tcW="auto"`
            // columns, tracks occupied exclusively by horizontally merged (`gridSpan > 1`) cells
            // yield excess width down to their minimum cell track floor (`mar_lr + 4.35pt`) when
            // a single-column auto track's unwrapped text clearly exceeds its cached grid width.
            if is_tbl_dxa
                && !tbl.bidi_visual
                && !crate::metrics::has_active_embedded_fonts()
                && has_pref_dxa.iter().any(|&x| x)
            {
                let mar_lr = tbl.default_cell_margins.left_pt + tbl.default_cell_margins.right_pt;
                let span_floor = mar_lr + 4.35;
                let over_cols: Vec<(usize, f64)> = (0..n_cols)
                    .filter_map(|c| {
                        if is_auto_col[c] && col_single_cnt[c] > 0 {
                            let need = col_auto_unwrapped[c];
                            if need > widths[c] * 1.25 {
                                return Some((c, need - widths[c]));
                            }
                        }
                        None
                    })
                    .collect();
                let span_only_cols: Vec<(usize, f64)> = (0..n_cols)
                    .filter_map(|c| {
                        if col_spanned[c] && col_single_cnt[c] == 0 {
                            let spare = (widths[c] - span_floor).max(0.0);
                            (spare > 0.5).then_some((c, spare))
                        } else {
                            None
                        }
                    })
                    .collect();
                let total_deficit: f64 = over_cols.iter().map(|(_, d)| *d).sum();
                let total_spare: f64 = span_only_cols.iter().map(|(_, s)| *s).sum();
                let transfer = total_deficit.min(total_spare);
                if transfer > 1.0 && total_deficit > 0.0 && total_spare > 0.0 {
                    for (c, spare) in span_only_cols {
                        widths[c] -= transfer * (spare / total_spare);
                    }
                    for (c, deficit) in over_cols {
                        widths[c] += transfer * (deficit / total_deficit);
                    }
                }
            }
            expand_unbreakable_deficits(&mut widths, single_col_min, avail_w.max(grid_sum));
            return widths;
        }

        let mut fixed_sum = 0.0f64;
        for c in 0..n_cols {
            if has_pref_dxa[c] {
                let w = pref_dxa[c].unwrap().max(col_min[c]);
                widths[c] = w;
                fixed_sum += w;
            } else if has_pref_pct[c] {
                let w = (pref_pct[c].unwrap() * target_w).max(col_min[c]);
                widths[c] = w;
                fixed_sum += w;
            }
        }
        // Apply `wBefore` / `wAfter` on omitted auto tracks.
        for &(c0, c1, w) in edge_specs {
            let auto_in_span: Vec<usize> = (c0..c1).filter(|&c| is_auto_col[c] && widths[c] <= 0.5).collect();
            if !auto_in_span.is_empty() {
                let share = w / auto_in_span.len() as f64;
                for c in auto_in_span {
                    widths[c] = share;
                    fixed_sum += share;
                    is_auto_col[c] = false;
                }
            }
        }

        let auto_indices: Vec<usize> = (0..n_cols).filter(|&c| is_auto_col[c]).collect();
        if !auto_indices.is_empty() {
            let rem_budget = (target_w - fixed_sum).max(auto_indices.len() as f64 * 14.0);
            let a_min: Vec<f64> = auto_indices
                .iter()
                .map(|&c| col_min[c].max(12.0))
                .collect();
            let a_max: Vec<f64> = auto_indices
                .iter()
                .map(|&c| {
                    let m = col_max[c];
                    if m > 12.0 {
                        m
                    } else if grid_base[c] > 1.0 {
                        grid_base[c]
                    } else {
                        rem_budget / auto_indices.len() as f64
                    }
                })
                .collect();
            let solved = interpolate_autofit_tracks(
                &a_min,
                &a_max,
                rem_budget,
                has_explicit_tbl_w,
                rem_budget,
            );
            for (idx, &c) in auto_indices.iter().enumerate() {
                widths[c] = solved[idx];
            }
        }

        let total: f64 = widths.iter().sum();
        let cap = if has_explicit_tbl_w {
            target_w
        } else {
            avail_w
        };
        if total > cap * 1.01 {
            shrink_by_slack(&mut widths, col_min, cap);
        }
        return widths;
    }

    // Case 4: All columns have explicit `tcW` (`dxa`, possibly mixed with `pct`) under AutoFit.
    let mut widths = vec![0.0f64; n_cols];
    let grid_complete = grid_base.iter().all(|&w| w > 0.5);
    let grid_sum: f64 = grid_base.iter().sum();
    let dxa_all: Option<Vec<f64>> = (0..n_cols)
        .map(|c| pref_dxa[c].or_else(|| pref_pct[c].map(|p| p * target_w)))
        .collect();
    let mut preserve_overwide_grid = false;

    if let Some(pref_vec) = dxa_all {
        let pref_sum: f64 = pref_vec.iter().sum();
        // Prefer explicit `tcW` when `tblGrid` is absent, uniform placeholder, or disagrees with `tcW`
        // while `tcW` fits the requested table width.
        let grid_uniform = grid_complete && {
            let mn = grid_base.iter().copied().fold(f64::INFINITY, f64::min);
            let mx = grid_base.iter().copied().fold(0.0f64, f64::max);
            (mx - mn) < 2.0
        };
        let pref_diverse = {
            let mn = pref_vec.iter().copied().fold(f64::INFINITY, f64::min);
            let mx = pref_vec.iter().copied().fold(0.0f64, f64::max);
            (mx - mn) > 4.0
        };

        let grid_close_to_pref =
            pref_sum > 1.0 && (grid_sum - pref_sum).abs() <= pref_sum * 0.12;
        let grid_expanded_for_unbreakable = grid_complete
            && is_tbl_dxa
            && (pref_sum - target_w).abs() <= 2.0
            && grid_sum > target_w + 2.0
            && (((0..n_cols).all(|c| grid_base[c] + 0.5 >= pref_vec[c])
                && (0..n_cols).any(|c| col_min[c] > pref_vec[c] + 0.5))
                || (grid_sum <= target_w * 1.12
                    && grid_sum > avail_w * 1.02
                    && (0..n_cols).any(|c| grid_base[c] > pref_vec[c] + 1.0)));
        if !grid_complete || (grid_uniform && pref_diverse) {
            widths = pref_vec;
        } else if grid_expanded_for_unbreakable {
            // MS Word expands an AutoFit `tblW="dxa"` table past `tblW` when unbreakable cell
            // tokens exceed explicit `tcW`, caching the expanded column tracks in `tblGrid`.
            widths.copy_from_slice(grid_base);
            preserve_overwide_grid = true;
        } else if grid_close_to_pref {
            // Word caches resolved AutoFit track widths into `tblGrid`; prefer it over raw `tcW`.
            widths.copy_from_slice(grid_base);
        } else if is_tbl_dxa
            && (grid_sum - target_w).abs() <= 2.0
            && pref_sum < target_w * 0.95
        {
            // Explicit `<w:tblW type="dxa">` matching `<w:tblGrid>` overrides undersized stale `<w:tcW>` cells.
            widths.copy_from_slice(grid_base);
        } else if !has_explicit_tbl_w && grid_sum <= avail_w * 1.02 {
            widths.copy_from_slice(grid_base);
        } else {
            widths = pref_vec;
        }
    } else {
        widths.copy_from_slice(grid_base);
        apply_span_and_edge_preferences(&mut widths, spanned_tcw, edge_specs, target_w);
        fill_remaining_zero_tracks(&mut widths, col_min, col_max, target_w, has_explicit_tbl_w);
    }

    // Apply target table width scaling (`pct`, `dxa`, or `avail_w` clamp) preserving unbreakable floors.
    let cur_sum: f64 = widths.iter().sum();
    if cur_sum > 1.0 {
        if is_tbl_pct && (cur_sum - target_w).abs() > 1.0 {
            if cur_sum > target_w {
                shrink_by_slack(&mut widths, col_min, target_w);
            } else {
                let scale = target_w / cur_sum;
                for w in &mut widths {
                    *w *= scale;
                }
            }
        } else if is_tbl_dxa && !preserve_overwide_grid && cur_sum > target_w * 1.01 {
            // Do not compress below unbreakable word minimums unless needed to fit `avail_w`.
            let min_sum: f64 = widths
                .iter()
                .zip(col_min.iter())
                .map(|(&w, &m)| m.min(w))
                .sum();
            let eff_target = target_w.max(min_sum.min(cur_sum));
            shrink_by_slack(&mut widths, col_min, eff_target);
        } else if !has_explicit_tbl_w && cur_sum > avail_w * 1.02 && tbl.indent_pt >= -0.5 {
            let min_sum: f64 = widths
                .iter()
                .zip(col_min.iter())
                .map(|(&w, &m)| m.min(w))
                .sum();
            let eff_target = avail_w.max(min_sum.min(cur_sum));
            shrink_by_slack(&mut widths, col_min, eff_target);
        }
    }

    // Finally expand any column whose unbreakable word/image exceeds its track width by borrowing
    // slack from wider donor columns (ECMA-376 §17.4.52), except when rows carry strongly
    // conflicting `tcW` caches (where `tblGrid` already stores Word's resolved layout) or when an
    // overwide vertically-merged grid already matches every row's explicit track widths.
    let conflicting_row_tcw = tbl.rows.len() >= 2 && {
        let row_dxa = |row: &TableRowIR| -> Option<Vec<f64>> {
            if row.grid_before > 0 || row.grid_after > 0 || row.cells.len() != n_cols {
                return None;
            }
            let mut ws = Vec::with_capacity(n_cols);
            for cell in &row.cells {
                if cell.col_span != 1 {
                    return None;
                }
                match cell.tc_width {
                    TableWidthSpec::Dxa(w) if w > 0.0 => ws.push(w),
                    _ => return None,
                }
            }
            (ws.len() == n_cols).then_some(ws)
        };
        if let (Some(w0), Some(w1)) = (row_dxa(&tbl.rows[0]), row_dxa(&tbl.rows[1])) {
            let w_sum: f64 = widths.iter().sum();
            let diff_sum: f64 = w0.iter().zip(w1.iter()).map(|(a, b)| (a - b).abs()).sum();
            w_sum > 1.0 && diff_sum > w_sum * 0.20
        } else {
            false
        }
    };
    let resolved_overwide_grid = tbl.rows.len() > 1
        && explicit_tbl_w.is_some_and(|ew| {
            let w_sum: f64 = widths.iter().sum();
            ew > avail_w && (ew - w_sum).abs() < 0.05
        })
        && tbl.rows.iter().all(|row| {
            if row.grid_before > 0 || row.grid_after > 0 {
                return false;
            }
            let mut col = 0usize;
            for cell in &row.cells {
                let end = col + cell.col_span.max(1);
                if end > widths.len() {
                    return false;
                }
                let span_sum: f64 = widths[col..end].iter().sum();
                match cell.tc_width {
                    TableWidthSpec::Dxa(w) if (w - span_sum).abs() < 0.05 => {}
                    _ => return false,
                }
                col = end;
            }
            col == widths.len()
        })
        && tbl
            .rows
            .iter()
            .any(|r| r.cells.iter().any(|c| c.v_merge == VMergeKind::Restart));
    if !conflicting_row_tcw && !resolved_overwide_grid {
        expand_unbreakable_deficits(&mut widths, col_min, avail_w.max(target_w));
    }

    widths
}

/// Core ECMA-376 §17.4.53–54 AutoFit interpolation between column minimum and maximum widths.
fn interpolate_autofit_tracks(
    col_min: &[f64],
    col_max: &[f64],
    budget_w: f64,
    expand_to_budget: bool,
    avail_w: f64,
) -> Vec<f64> {
    let n = col_min.len();
    if n == 0 {
        return Vec::new();
    }
    let min_sum: f64 = col_min.iter().sum();
    let max_sum: f64 = col_max.iter().sum();

    if max_sum <= 1e-3 {
        return vec![(budget_w / n as f64).max(8.0); n];
    }

    if max_sum <= budget_w {
        if expand_to_budget && budget_w > max_sum {
            let scale = budget_w / max_sum;
            return col_max.iter().map(|&m| (m * scale).max(8.0)).collect();
        }
        return col_max.iter().map(|&m| m.max(8.0)).collect();
    }

    if budget_w > min_sum && max_sum > min_sum + 1e-4 {
        let ratio = (budget_w - min_sum) / (max_sum - min_sum);
        return col_min
            .iter()
            .zip(col_max.iter())
            .map(|(&mn, &mx)| (mn + (mx - mn) * ratio).max(8.0))
            .collect();
    }

    // Budget is tighter than `sum(col_min)`: start from `col_min`, then compress only if exceeding `avail_w`.
    let mut out: Vec<f64> = col_min.iter().map(|&mn| mn.max(8.0)).collect();
    let out_sum: f64 = out.iter().sum();
    let cap = budget_w.max(avail_w);
    if out_sum > cap * 1.01 && cap > 16.0 {
        let scale = cap / out_sum;
        for w in &mut out {
            *w = (*w * scale).max(6.0);
        }
    }
    out
}

/// Compresses `widths` down to `target_w` preferentially taking slack above `col_min[c]` so narrow
/// unbreakable columns do not break mid-word.
fn shrink_by_slack(widths: &mut [f64], col_min: &[f64], target_w: f64) {
    let cur_sum: f64 = widths.iter().sum();
    if cur_sum <= target_w + 0.05 || cur_sum <= 1.0 {
        return;
    }
    let clamped_mins: Vec<f64> = widths
        .iter()
        .zip(col_min.iter())
        .map(|(&w, &m)| m.min(w).max(6.0))
        .collect();
    let min_sum: f64 = clamped_mins.iter().sum();
    if target_w >= min_sum && cur_sum > min_sum + 1e-3 {
        let ratio = (target_w - min_sum) / (cur_sum - min_sum);
        for (w, &m) in widths.iter_mut().zip(clamped_mins.iter()) {
            *w = m + (*w - m) * ratio;
        }
    } else {
        let scale = target_w / cur_sum;
        for w in widths.iter_mut() {
            *w = (*w * scale).max(6.0);
        }
    }
}

/// Expands columns whose unbreakable token width exceeds their allocated width by borrowing slack
/// from wider donor columns while preserving the table's total width.
fn expand_unbreakable_deficits(widths: &mut [f64], col_min: &[f64], max_table_w: f64) {
    let n = widths.len();
    if n < 2 {
        if n == 1 && col_min[0] > widths[0] + 0.5 && col_min[0] <= max_table_w {
            widths[0] = col_min[0];
        }
        return;
    }
    let mut deficits: Vec<(usize, f64)> = Vec::new();
    for i in 0..n {
        let delta = col_min[i] - widths[i];
        if delta > 0.5 && delta <= 48.0 {
            deficits.push((i, delta));
        }
    }
    if deficits.is_empty() {
        return;
    }
    let total_need: f64 = deficits.iter().map(|&(_, d)| d).sum();
    let donors: Vec<(usize, f64)> = (0..n)
        .filter(|&j| !deficits.iter().any(|&(i, _)| i == j))
        .filter_map(|j| {
            let floor = col_min[j].max(36.0);
            let slack = widths[j] - floor;
            (widths[j] >= 60.0 && slack > 4.0).then_some((j, slack))
        })
        .collect();
    let total_slack: f64 = donors.iter().map(|&(_, s)| s).sum();
    if total_slack >= total_need + 2.0 {
        for (i, d) in deficits {
            widths[i] += d;
        }
        for (j, slack) in donors {
            widths[j] -= total_need * (slack / total_slack);
        }
    }
}

fn apply_span_and_edge_preferences(
    widths: &mut [f64],
    spanned_tcw: &[(usize, usize, TableWidthSpec)],
    edge_specs: &[(usize, usize, f64)],
    target_w: f64,
) {
    let missing: Vec<bool> = widths.iter().map(|&w| w < 0.04).collect();
    let mut assign = |c0: usize, c1: usize, pref_w: f64, is_edge: bool| {
        let end = c1.min(widths.len());
        if c0 >= end || pref_w <= 0.0 {
            return;
        }
        let unspec = missing[c0..end].iter().filter(|&&m| m).count();
        let cur: f64 = widths[c0..end].iter().sum();
        let excess = pref_w - cur;
        if excess <= 0.05 || (!is_edge && unspec == 0) {
            return;
        }
        if unspec == 0 {
            widths[end - 1] += excess;
        } else {
            let share = excess / unspec as f64;
            for i in c0..end {
                if missing[i] {
                    widths[i] += share;
                }
            }
        }
    };

    for &(c0, c1, w) in edge_specs {
        assign(c0, c1, w, true);
    }
    for &(c0, c1, spec) in spanned_tcw {
        if let Some(w) = spec.resolve(target_w) {
            assign(c0, c1, w, false);
        }
    }
}

fn fill_remaining_zero_tracks(
    widths: &mut [f64],
    col_min: &[f64],
    col_max: &[f64],
    target_w: f64,
    expand_to_budget: bool,
) {
    let zero_idx: Vec<usize> = widths
        .iter()
        .enumerate()
        .filter_map(|(i, &w)| (w < 0.04).then_some(i))
        .collect();
    if zero_idx.is_empty() {
        return;
    }
    let known: f64 = widths.iter().copied().filter(|&w| w >= 0.04).sum();
    let rem = (target_w - known).max(zero_idx.len() as f64 * 18.0);
    let z_min: Vec<f64> = zero_idx.iter().map(|&i| col_min[i].max(12.0)).collect();
    let z_max: Vec<f64> = zero_idx
        .iter()
        .map(|&i| {
            if col_max[i] > 12.0 {
                col_max[i]
            } else {
                rem / zero_idx.len() as f64
            }
        })
        .collect();
    let solved = interpolate_autofit_tracks(&z_min, &z_max, rem, expand_to_budget, rem);
    for (idx, &col) in zero_idx.iter().enumerate() {
        widths[col] = solved[idx];
    }
}

fn distribute_span_floor(target: &mut [f64], needed: f64, weight_hint: &[f64]) {
    if target.is_empty() || needed <= 0.0 {
        return;
    }
    let cur_sum: f64 = target.iter().sum();
    if cur_sum >= needed {
        return;
    }
    let deficit = needed - cur_sum;
    let w_sum: f64 = weight_hint.iter().sum();
    if w_sum > 1e-3 {
        for (t, &wh) in target.iter_mut().zip(weight_hint.iter()) {
            *t += deficit * (wh / w_sum);
        }
    } else {
        let share = deficit / target.len() as f64;
        for t in target.iter_mut() {
            *t += share;
        }
    }
}

fn compute_effective_column_count(tbl: &TableIR) -> usize {
    let mut max_used = 0usize;
    for row in &tbl.rows {
        let mut cell_end = row.grid_before;
        for cell in &row.cells {
            cell_end = cell_end.max(cell.grid_col + cell.col_span.max(1));
        }
        max_used = max_used.max(cell_end + row.grid_after);
    }
    if max_used > 0 {
        max_used
    } else {
        tbl.grid_cols_pt.len().max(tbl.col_widths_pt.len())
    }
}

fn effective_table_cell_spacing(tbl: &TableIR) -> f64 {
    if tbl.cell_spacing_pt > 0.0 {
        return tbl.cell_spacing_pt;
    }
    tbl.rows
        .iter()
        .filter_map(|r| r.cell_spacing_pt)
        .fold(0.0f64, f64::max)
}

fn effective_table_align(tbl: &TableIR) -> TableAlign {
    if tbl.align != TableAlign::Left {
        return tbl.align;
    }
    let mut common: Option<TableAlign> = None;
    for row in &tbl.rows {
        match (common, row.row_align) {
            (_, None) => return TableAlign::Left,
            (None, Some(a)) => common = Some(a),
            (Some(prev), Some(a)) if prev == a => {}
            _ => return TableAlign::Left,
        }
    }
    common.unwrap_or(TableAlign::Left)
}

fn cell_has_visible_content(cell: &TableCellIR) -> bool {
    cell.blocks.iter().any(|b| match b {
        BlockIR::Table(_) => true,
        BlockIR::Paragraph(p) => {
            p.list_marker.is_some()
                || !p.anchored_images.is_empty()
                || !p.anchored_textboxes.is_empty()
                || p.inlines.iter().any(|inl| match inl {
                    InlineIR::Text(t) | InlineIR::BorderedText { run: t, .. } => {
                        !t.text.trim().is_empty()
                    }
                    InlineIR::InlineImage(_)
                    | InlineIR::InlineComposite(_)
                    | InlineIR::Ruby(_)
                    | InlineIR::Math(_)
                    | InlineIR::MathFallback(_)
                    | InlineIR::Field { .. }
                    | InlineIR::FootnoteRef { .. } => true,
                    _ => false,
                })
        }
    })
}

fn median_f64(vals: &[f64]) -> f64 {
    let mut s = vals.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    s[s.len() / 2]
}

fn is_breakable_space(ch: char) -> bool {
    matches!(ch, ' ' | '\u{1680}' | '\u{2000}'..='\u{200A}' | '\u{205F}' | '\u{3000}')
}

fn is_breakable_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0x30FF
            | 0x3400..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFF10..=0xFF19
            | 0xFF21..=0xFF3A
            | 0xFF41..=0xFF5A
            | 0x20000..=0x2FA1F
    ) && !is_cjk_no_start_punct(ch)
}

fn is_cjk_no_start_punct(ch: char) -> bool {
    matches!(
        ch,
        '，' | '。' | '．' | '、' | '：' | '；' | '？' | '！' | '”' | '’' | '）' | '】' | '》'
            | '」' | '』' | '〕' | '〉' | '］' | '｝'
    )
}
