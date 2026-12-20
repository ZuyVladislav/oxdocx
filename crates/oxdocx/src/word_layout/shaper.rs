//! Direct OpenType shaping (`rustybuzz` + `ttf-parser` + `unicode-bidi`) with
//! cross-platform Metric-Matched Shaping for Open-Fonts substitutes.

use std::ops::Range;

use rustybuzz::{Direction, Feature, UnicodeBuffer};
use ttf_parser::Tag;

use super::font_pool::{FontPool, ResolvedFace, ShapeCacheKey};
use super::ir::ResolvedRunStyle;

/// A single positioned glyph inside a shaped run segment, with metrics in `em` units
/// relative to `ShapedSegment::render_size_pt` (matching `krilla::text::KrillaGlyph`).
#[derive(Debug, Clone)]
pub struct PositionedGlyph {
    pub glyph_id: u32,
    /// Byte range within `ShapedSegment::text` for PDF `/ToUnicode` mapping.
    pub text_range: Range<usize>,
    /// Normalized horizontal advance (`advance_units / upem`, already scaled by tracking/h_scale).
    pub x_advance_em: f64,
    pub x_offset_em: f64,
    pub y_offset_em: f64,
    pub is_space: bool,
}

/// A homogeneous shaped run segment bound to a single font face and visual render size.
#[derive(Debug, Clone)]
pub struct ShapedSegment {
    pub face: ResolvedFace,
    pub text: String,
    pub render_size_pt: f64,
    pub baseline_shift_pt: f64,
    pub rtl: bool,
    pub style: ResolvedRunStyle,
    pub glyphs: Vec<PositionedGlyph>,
    pub width_pt: f64,
    pub face_win_ascent_ratio: f64,
    pub face_win_descent_ratio: f64,
    pub face_word_single_ratio: f64,
    pub face_east_asian_family: Option<&'static str>,
    pub is_fallback_face: bool,
}

impl ShapedSegment {
    pub fn space_count(&self) -> usize {
        self.glyphs.iter().filter(|g| g.is_space).count()
    }

    pub fn space_width_pt(&self) -> f64 {
        self.glyphs
            .iter()
            .filter(|g| g.is_space)
            .map(|g| g.x_advance_em * self.render_size_pt)
            .sum()
    }
}

/// Shapes a text slice with `style` and explicit BiDi direction `rtl`, automatically
/// splitting by `smallCaps` and per-character font fallback.
pub fn shape_text_run(
    pool: &mut FontPool,
    text: &str,
    style: &ResolvedRunStyle,
    rtl: bool,
) -> Vec<ShapedSegment> {
    if text.is_empty() {
        return Vec::new();
    }

    if style.small_caps {
        let mut out = Vec::new();
        let mut buf = String::new();
        let mut cur_is_small: Option<bool> = None;
        for ch in text.chars() {
            let is_lower = ch.is_lowercase();
            if cur_is_small != Some(is_lower) && !buf.is_empty() {
                let scale = if cur_is_small == Some(true) { 0.80 } else { 1.0 };
                out.extend(shape_uniform_case_run(pool, &buf, style, rtl, scale));
                buf.clear();
            }
            cur_is_small = Some(is_lower);
            if is_lower {
                for up in ch.to_uppercase() {
                    buf.push(up);
                }
            } else {
                buf.push(ch);
            }
        }
        if !buf.is_empty() {
            let scale = if cur_is_small == Some(true) { 0.80 } else { 1.0 };
            out.extend(shape_uniform_case_run(pool, &buf, style, rtl, scale));
        }
        return out;
    }

    shape_uniform_case_run(pool, text, style, rtl, 1.0)
}

fn is_cjk_wide_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x11FF
            | 0x2E80..=0x2EFF
            | 0x2F00..=0x2FDF
            | 0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3130..=0x318F
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
    )
}

fn is_cjk_letter_char(ch: char) -> bool {
    if ch == '\u{30FB}' {
        return false;
    }
    matches!(
        ch as u32,
        0x1100..=0x11FF
            | 0x3040..=0x30FF
            | 0x3130..=0x318F
            | 0x31F0..=0x31FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
    )
}

fn shape_uniform_case_run(
    pool: &mut FontPool,
    text: &str,
    style: &ResolvedRunStyle,
    rtl: bool,
    size_mult: f64,
) -> Vec<ShapedSegment> {
    // Track `(face, req_fam, is_fb, opt_scale_milli, cjk_tofu_kind, byte_range)`
    // where `cjk_tofu_kind`: 0 = normal, 1 = CJK punct/symbol tofu (keep 1.0x), 2 = CJK letter tofu.
    // Optical baseline y-shift is applied per cluster inside `shape_single_face_piece` so spaces
    // and punctuation never fragment RTL contextual shaping / kerning across word boundaries.
    let mut pieces: Vec<(ResolvedFace, String, bool, u16, u8, Range<usize>)> = Vec::new();

    for (byte_idx, ch) in text.char_indices() {
        let end_idx = byte_idx + ch.len_utf8();
        // Keep combining marks and zero-width joiners/format controls attached to the preceding
        // base character's font face so ZWNJ/ZWJ never split Arabic/Indic runs onto a Latin face.
        if is_combining_mark(ch)
            || matches!(ch, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{00AD}')
        {
            if let Some(last) = pieces.last_mut() {
                last.5.end = end_idx;
                continue;
            }
        }
        let query_family = if style.requested_family.is_empty() {
            style.resolved_family.as_str()
        } else {
            style.requested_family.as_str()
        };
        let Some((face, req_fam, is_fb)) = pool.resolve_for_char(
            query_family,
            style.east_asia_family.as_deref(),
            style.east_asia_lang.as_deref(),
            style.bold,
            style.italic,
            ch,
        ) else {
            continue;
        };
        // Keep regular spaces attached to the active face to avoid splitting word runs unnecessarily.
        if (ch == ' ' || ch == '\u{00A0}') && !pieces.is_empty() {
            let last = pieces.last_mut().unwrap();
            if last.4 == 0 && pool.get(last.0.font_id).has_char(' ') {
                last.5.end = end_idx;
                continue;
            }
        }
        let loaded = pool.get(face.font_id);
        let cjk_tofu_kind = if is_cjk_wide_char(ch) && !loaded.has_char(ch) {
            if is_cjk_letter_char(ch) { 2u8 } else { 1u8 }
        } else {
            0u8
        };
        let opt_scale_milli = if cjk_tofu_kind != 0 {
            1000u16
        } else {
            let rprof = super::rtl_metrics::profile(query_family, &loaded.actual_family);
            let sc = super::rtl_metrics::optical_scale(
                rprof,
                query_family,
                &loaded.actual_family,
                ch,
                rtl,
            );
            (sc * 1000.0).round() as u16
        };
        if let Some(last) = pieces.last_mut() {
            if last.0 == face
                && last.1 == req_fam
                && last.2 == is_fb
                && last.3 == opt_scale_milli
                && last.4 == cjk_tofu_kind
            {
                last.5.end = end_idx;
                continue;
            }
        }
        pieces.push((
            face,
            req_fam,
            is_fb,
            opt_scale_milli,
            cjk_tofu_kind,
            byte_idx..end_idx,
        ));
    }

    if rtl && pieces.len() > 1 {
        pieces.reverse();
    }

    let mut segments = Vec::with_capacity(pieces.len());
    for (face, effective_req_fam, is_fallback_face, opt_scale_milli, cjk_tofu_kind, range) in
        pieces
    {
        if let Some(seg) = shape_single_face_piece(
            pool,
            face,
            &effective_req_fam,
            is_fallback_face,
            opt_scale_milli,
            cjk_tofu_kind,
            text,
            range,
            style,
            rtl,
            size_mult,
        ) {
            segments.push(seg);
        }
    }
    segments
}

#[allow(clippy::too_many_arguments)]
fn shape_single_face_piece(
    pool: &mut FontPool,
    face: ResolvedFace,
    effective_req_fam: &str,
    is_fallback_face: bool,
    opt_scale_milli: u16,
    cjk_tofu_kind: u8,
    full_text: &str,
    piece_range: Range<usize>,
    style: &ResolvedRunStyle,
    rtl: bool,
    size_mult: f64,
) -> Option<ShapedSegment> {
    let piece_base = piece_range.start;
    let piece_text = &full_text[piece_range];
    let is_cjk_tofu = cjk_tofu_kind != 0;
    let base_render_size_pt = (style.render_size_pt() * size_mult).max(1.0);
    let baseline_shift_pt = style.baseline_shift_pt();
    let h_scale_pct = style.text_scale_pct.clamp(10, 600);
    let h_scale = f64::from(h_scale_pct) / 100.0;
    let tracking_em = if base_render_size_pt > 0.0 {
        style.tracking_pt / base_render_size_pt
    } else {
        0.0
    };
    let cjk_extra_tracking_em =
        if base_render_size_pt > 0.0 && style.cjk_extra_tracking_pt.abs() > 1e-6 {
            style.cjk_extra_tracking_pt / base_render_size_pt
        } else {
            0.0
        };
    let tracking_milli_em = (tracking_em * 1000.0).round() as i32;

    let kern_enabled = style.kern_pt > 0.0 && base_render_size_pt >= style.kern_pt;
    let ligatures_mask = style.ligatures_mask;

    let actual_family = pool.get(face.font_id).actual_family.clone();
    let query_family = if style.requested_family.is_empty() {
        style.resolved_family.as_str()
    } else {
        style.requested_family.as_str()
    };
    let has_rtl_chars = rtl || piece_text.chars().any(super::rtl_metrics::is_rtl_block_char);
    let rtl_prof = if size_mult == 1.0 {
        super::rtl_metrics::profile(query_family, &actual_family)
            .filter(|&p| p < 8 || has_rtl_chars)
    } else {
        None
    };
    let use_metric_match = size_mult == 1.0
        && !style.requested_family.eq_ignore_ascii_case(&actual_family)
        && effective_req_fam.eq_ignore_ascii_case(&style.requested_family);
    let is_open_cjk_req = crate::metrics::is_pure_rust()
        && size_mult == 1.0
        && (super::linebreak::canonical_east_asian_declared_font(&style.requested_family)
            .is_some_and(|ea| !ea.eq_ignore_ascii_case(&actual_family))
            || style
                .east_asia_family
                .as_deref()
                .and_then(super::linebreak::canonical_east_asian_declared_font)
                .is_some_and(|ea| !ea.eq_ignore_ascii_case(&actual_family)));
    let can_cache = piece_text.len() <= 64
        && opt_scale_milli == 1000
        && !is_cjk_tofu
        && !is_open_cjk_req
        && rtl_prof.is_none()
        && style.cjk_extra_tracking_pt.abs() < 1e-6
        && !actual_family.eq_ignore_ascii_case("Noto Sans KR");

    let cache_key = if can_cache {
        let key = ShapeCacheKey {
            font_id: face.font_id,
            rtl,
            metric_match_family: use_metric_match.then(|| style.requested_family.clone()),
            bold: style.bold,
            italic: style.italic,
            h_scale_pct,
            tracking_milli_em,
            kern_enabled,
            ligatures_mask,
            text: piece_text.to_string(),
        };
        if let Some(cached_glyphs) = pool.shape_cache.get(&key) {
            let loaded = pool.get(face.font_id);
            let width_pt: f64 = cached_glyphs
                .iter()
                .map(|g| g.x_advance_em * base_render_size_pt)
                .sum();
            let (face_win_ascent_ratio, face_win_descent_ratio, face_word_single_ratio) =
                resolve_segment_vertical_ratios(
                    loaded,
                    query_family,
                    style,
                    piece_text,
                    rtl,
                    rtl_prof,
                    is_cjk_tofu,
                );
            let face_east_asian_family = resolve_segment_east_asian_family(
                &loaded.actual_family,
                effective_req_fam,
                query_family,
                style,
                piece_text,
            );
            return Some(ShapedSegment {
                face,
                text: piece_text.to_string(),
                render_size_pt: base_render_size_pt,
                baseline_shift_pt,
                rtl,
                style: style.clone(),
                glyphs: cached_glyphs.clone(),
                width_pt,
                face_win_ascent_ratio,
                face_win_descent_ratio,
                face_word_single_ratio,
                face_east_asian_family,
                is_fallback_face,
            });
        }
        Some(key)
    } else {
        None
    };

    let loaded = pool.get(face.font_id);
    let rb_face = rustybuzz::Face::from_slice(&loaded.bytes, loaded.face_index)?;
    let ttf_face = ttf_parser::Face::parse(&loaded.bytes, loaded.face_index).ok();
    let upem = f64::from(loaded.upem.max(1));

    // When a narrow Latin `.notdef` box represents missing CJK ideographs/kana/hangul
    // (Open 53 without CJK fonts), measure `.notdef` bbox so we can center and optically
    // fit it inside a 1.0em CJK cell without inflating line height.
    let notdef_bbox_em: Option<(f64, f64, f64, f64)> = if is_cjk_tofu {
        ttf_face
            .as_ref()
            .and_then(|tf| tf.glyph_bounding_box(ttf_parser::GlyphId(0)))
            .and_then(|b| {
                let w = f64::from(b.x_max - b.x_min) / upem;
                let h = f64::from(b.y_max - b.y_min) / upem;
                (w > 0.05 && h > 0.1).then(|| {
                    let xmin = f64::from(b.x_min) / upem;
                    let ymid = f64::from(b.y_min + b.y_max) * 0.5 / upem;
                    (xmin, w, h, ymid)
                })
            })
    } else {
        None
    };
    let (opt_scale, opt_y_shift_em) = if cjk_tofu_kind == 2 {
        if let Some((_, _, h, ymid)) = notdef_bbox_em {
            let sc = (0.82 / h).clamp(1.0, 1.25);
            let ysh = (0.35 / sc - ymid).clamp(-0.12, 0.12);
            (sc, ysh * sc)
        } else {
            (1.0, 0.0)
        }
    } else if is_cjk_tofu {
        (1.0, 0.0)
    } else {
        (f64::from(opt_scale_milli) / 1000.0, 0.0)
    };
    let eff_render_size_pt = (base_render_size_pt * opt_scale).max(1.0);
    let align_traditional_ink = rtl_prof == Some(1) && base_render_size_pt >= 16.0;
    let face_cache_key = (loaded.bytes.as_ptr() as usize, loaded.face_index);

    // Map symbol-cmap codepoints if needed while maintaining exact byte mapping to `piece_text`.
    let mut shaped_input = String::with_capacity(piece_text.len() + 8);
    let mut shaped_to_orig_byte: Vec<(usize, usize)> = Vec::new();
    let mut char_boundaries_orig: Vec<usize> = Vec::new();

    for (orig_off, ch) in piece_text.char_indices() {
        char_boundaries_orig.push(orig_off);
        let mapped = if ch == '\u{00A0}' {
            // MS Word shapes non-breaking space using the regular ASCII space glyph/advance
            // (non-breaking behaviour is already enforced by the tokenizer), avoiding legacy TTF
            // fonts whose `U+00A0` cmap entry carries an oversized advance.
            ' '
        } else if matches!(ch, '\u{00AD}' | '\u{200B}') {
            // Zero-width soft hyphen / ZWSP inside a line (visible hyphen is shaped separately on break).
            ch
        } else if !loaded.has_char(ch) && crate::metrics::is_pure_rust() {
            // Decompose Quranic letters/marks missing from minimal Open Arabic faces (`DejaVu Sans`)
            // to their canonical Arabic equivalents so Arabic shaping stays joined with zero extra width.
            match ch {
                '\u{0671}' if loaded.has_char('\u{0627}') => '\u{0627}',
                '\u{06E1}' if loaded.has_char('\u{0652}') => '\u{0652}',
                '\u{0656}' if loaded.has_char('\u{0650}') => '\u{0650}',
                '\u{0657}' if loaded.has_char('\u{064F}') => '\u{064F}',
                '\u{0670}' if loaded.has_char('\u{064E}') => '\u{064E}',
                '\u{FD3E}' | '\u{FD5E}' if loaded.has_char('(') => '(',
                '\u{FD3F}' | '\u{FD5F}' if loaded.has_char(')') => ')',
                c if matches!(c as u32, 0x0658..=0x065F | 0x06D6..=0x06ED) => continue,
                _ => loaded.map_char_for_cmap(ch),
            }
        } else {
            loaded.map_char_for_cmap(ch)
        };
        let shaped_off = shaped_input.len();
        shaped_input.push(mapped);
        shaped_to_orig_byte.push((shaped_off, orig_off));
    }
    char_boundaries_orig.push(piece_text.len());
    shaped_to_orig_byte.push((shaped_input.len(), piece_text.len()));

    let map_offset_to_orig = |shaped_byte: usize| -> usize {
        match shaped_to_orig_byte.binary_search_by_key(&shaped_byte, |&(sb, _)| sb) {
            Ok(idx) => shaped_to_orig_byte[idx].1,
            Err(idx) => shaped_to_orig_byte
                .get(idx.saturating_sub(1))
                .map_or(0, |&(_, ob)| ob),
        }
    };

    let mut buffer = UnicodeBuffer::new();
    buffer.push_str(&shaped_input);
    buffer.set_direction(if rtl {
        Direction::RightToLeft
    } else {
        Direction::LeftToRight
    });
    // Populate the OpenType script tag (`latn`, `cyrl`, `grek`, `arab`, ...) without
    // overriding our explicit BiDi direction; otherwise fonts whose `GPOS` has a `DFLT`
    // script without `kern` (e.g. Liberation Serif/Sans, DejaVu) silently disable kerning.
    buffer.guess_segment_properties();

    let has_arabic = shaped_input.chars().any(|c| {
        matches!(
            c as u32,
            0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF
        )
    });

    let mut features: Vec<Feature> = Vec::with_capacity(6);
    // In MS Word, Arabic GPOS pair positioning (`kern`) and joining ligatures are always active
    // regardless of the Latin `<w:kern>` threshold; disabling `kern` on faces such as Traditional
    // Arabic breaks contextual glyph spacing.
    if kern_enabled || has_arabic {
        features.push(Feature::new(Tag::from_bytes(b"kern"), 1, ..));
    } else if rtl && rb_face.tables().kern.is_some() {
        // Work around rustybuzz 0.20.1 buffer-order reversal when disabling a global legacy `kern`
        // subtable on RTL faces by binding the disabled feature via an explicit range mask.
        features.push(Feature::new(
            Tag::from_bytes(b"kern"),
            0,
            ..u32::MAX as usize,
        ));
    } else {
        features.push(Feature::new(Tag::from_bytes(b"kern"), 0, ..));
    }

    // Word disables optional Latin ligatures (`liga`/`clig`/`hlig`/`dlig`) unless opted in via
    // `<w14:ligatures>`. Never suppress ligatures on Arabic/RTL runs where shaping relies on them.
    if !has_arabic && !rtl {
        for (bit, tag_bytes) in [b"liga", b"clig", b"hlig", b"dlig"].into_iter().enumerate() {
            let val = u32::from((ligatures_mask >> bit) & 1);
            features.push(Feature::new(Tag::from_bytes(tag_bytes), val, ..));
        }
    }

    let output = rustybuzz::shape(&rb_face, &features, buffer);
    let infos = output.glyph_infos();
    let positions = output.glyph_positions();

    // Collect unique sorted cluster start offsets in `piece_text` so every cluster gets a clean byte range.
    let mut unique_clusters: Vec<usize> = infos
        .iter()
        .map(|info| map_offset_to_orig(info.cluster as usize))
        .collect();
    unique_clusters.sort_unstable();
    unique_clusters.dedup();

    let cluster_end_for = |orig_start: usize| -> usize {
        match unique_clusters.binary_search(&orig_start) {
            Ok(i) => unique_clusters
                .get(i + 1)
                .copied()
                .unwrap_or(piece_text.len()),
            Err(_) => piece_text.len(),
        }
    };

    let mut cluster_spans: Vec<(usize, usize, usize, usize, u32, usize)> = Vec::new();
    {
        let mut ci = 0usize;
        while ci < infos.len() {
            let cluster_raw = infos[ci].cluster;
            let mut cj = ci + 1;
            while cj < infos.len() && infos[cj].cluster == cluster_raw {
                cj += 1;
            }
            let orig_start = map_offset_to_orig(cluster_raw as usize);
            let orig_end = cluster_end_for(orig_start).max(orig_start);
            let mut adv_count = 0usize;
            let mut primary_adv_gid = 0u32;
            for k in ci..cj {
                if infos[k].glyph_id != 0 && positions[k].x_advance > 0 {
                    if adv_count == 0 {
                        primary_adv_gid = infos[k].glyph_id;
                    }
                    adv_count += 1;
                }
            }
            if primary_adv_gid == 0 {
                primary_adv_gid = (ci..cj)
                    .find(|&k| infos[k].glyph_id != 0)
                    .map_or(0, |k| infos[k].glyph_id);
            }
            cluster_spans.push((ci, cj, orig_start, orig_end, primary_adv_gid, adv_count));
            ci = cj;
        }
    }

    let req_ea_canon = super::linebreak::canonical_east_asian_declared_font(&style.requested_family);
    let style_ea_canon = style
        .east_asia_family
        .as_deref()
        .and_then(super::linebreak::canonical_east_asian_declared_font);

    let mut glyphs = Vec::with_capacity(infos.len());
    let mut pending_lam_advance: Option<(usize, f64)> = None;

    for (cidx, &(i, j, orig_start, orig_end, primary_adv_gid, adv_count)) in
        cluster_spans.iter().enumerate()
    {
        let full_start = piece_base + orig_start;
        let full_end = piece_base + orig_end;
        let cluster_slice = &piece_text[orig_start..orig_end];
        let is_zero_width_ctrl = cluster_slice
            .chars()
            .all(|c| matches!(c, '\u{00AD}' | '\u{200B}' | '\u{FEFF}'));
        let is_space_cluster = !cluster_slice.is_empty()
            && cluster_slice.chars().all(|c| matches!(c, ' ' | '\u{00A0}'));

        let mut raw_sum_em = 0.0f64;
        for pos in &positions[i..j] {
            raw_sum_em += f64::from(pos.x_advance) / upem;
        }

        let is_hangul_noto_kr = actual_family.eq_ignore_ascii_case("Noto Sans KR")
            && !query_family.eq_ignore_ascii_case("Noto Sans KR")
            && !cluster_slice.is_empty()
            && cluster_slice.chars().all(|c| ('\u{AC00}'..='\u{D7AF}').contains(&c))
            && raw_sum_em >= 0.78
            && raw_sum_em < 0.99;

        let mut metric_matched_latin = false;
        let mut rtl_matched_cluster = false;
        let mut target_cluster_em = if is_zero_width_ctrl {
            Some(0.0)
        } else if is_cjk_tofu && !cluster_slice.is_empty() && infos[i].glyph_id == 0 {
            let ea_hit = style.east_asia_family.as_deref().and_then(|ea| {
                lookup_cluster_metric_advance_em(ea, &actual_family, style.bold, style.italic, cluster_slice)
                    .or_else(|| {
                        crate::metrics::lookup_profile_text_advance(
                            ea,
                            style.bold,
                            style.italic,
                            cluster_slice,
                        )
                    })
            });
            Some(ea_hit.unwrap_or_else(|| {
                cluster_slice
                    .chars()
                    .map(|c| if is_cjk_wide_char(c) { 1.0 } else { 0.5 })
                    .sum()
            }))
        } else if is_hangul_noto_kr {
            Some(cluster_slice.chars().count() as f64)
        } else if !actual_family.eq_ignore_ascii_case(&style.requested_family)
            && actual_family.to_ascii_lowercase().contains("noto")
            && !cluster_slice.is_empty()
            && cluster_slice.chars().all(|c| {
                matches!(c, '\u{FD3E}' | '\u{FD3F}' | '\u{FD50}'..='\u{FDC7}')
            })
            && raw_sum_em > 0.90
        {
            Some(0.7778 * cluster_slice.chars().count() as f64)
        } else if let Some(prof) = rtl_prof {
            if primary_adv_gid == 0 {
                cluster_slice.chars().next().and_then(|c| {
                    super::rtl_metrics::tofu_advance_em(
                        prof,
                        style.bold,
                        full_text,
                        full_start..full_end,
                        c,
                    )
                })
            } else if let Some((lam_start, lam_adv)) = pending_lam_advance
                .filter(|&(ls, _)| ls == full_start && adv_count == 1)
            {
                let _ = lam_start;
                pending_lam_advance = None;
                rtl_matched_cluster = true;
                Some(lam_adv)
            } else {
                let decomposed = if rtl && adv_count == 1 {
                    let first_vis = cluster_slice.chars().find(|&c| {
                        !matches!(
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
                    });
                    if let (Some(alef @ ('\u{0622}' | '\u{0623}' | '\u{0625}' | '\u{0627}')), Some(tf)) =
                        (first_vis, ttf_face.as_ref())
                    {
                        full_text[..full_start]
                            .char_indices()
                            .rev()
                            .find(|&(_, ch)| {
                                prof != 8
                                    || !(super::rtl_metrics::is_rtl_block_char(ch)
                                        && unicode_bidi::bidi_class(ch)
                                            == unicode_bidi::BidiClass::NSM)
                            })
                            .filter(|&(_, ch)| ch == '\u{0644}')
                            .and_then(|(lam_full_start, _)| {
                                cluster_spans[cidx + 1..]
                                    .iter()
                                    .take_while(|s| piece_base + s.2 >= lam_full_start)
                                    .find(|s| {
                                        piece_base + s.2 == lam_full_start
                                            && s.4 != 0
                                            && s.5 == 1
                                    })
                                    .and_then(|lam_span| {
                                        super::rtl_metrics::decomposed_lam_alef(
                                            prof,
                                            tf,
                                            style.bold,
                                            &full_text[..lam_full_start],
                                            alef,
                                            ttf_parser::GlyphId(lam_span.4 as u16),
                                            ttf_parser::GlyphId(primary_adv_gid as u16),
                                        )
                                        .map(|(lam_em, alef_em)| {
                                            pending_lam_advance = Some((lam_full_start, lam_em));
                                            alef_em
                                        })
                                    })
                            })
                    } else {
                        None
                    }
                } else {
                    None
                };
                let rtl_adv = decomposed.or_else(|| {
                    ttf_face.as_ref().and_then(|tf| {
                        super::rtl_metrics::cluster_advance_em(
                            prof,
                            style.bold,
                            &actual_family,
                            tf,
                            &rb_face,
                            face_cache_key,
                            full_text,
                            full_start..full_end,
                            primary_adv_gid,
                        )
                    })
                });
                if rtl_adv.is_some() {
                    rtl_matched_cluster = true;
                    rtl_adv
                } else if (use_metric_match || matches!(prof, 8 | 9))
                    && !cluster_slice.is_empty()
                    && size_mult == 1.0
                {
                    let hit = lookup_cluster_metric_advance_em(
                        &style.requested_family,
                        &actual_family,
                        style.bold,
                        style.italic,
                        cluster_slice,
                    )
                    .or_else(|| {
                        crate::metrics::lookup_profile_text_advance(
                            &style.requested_family,
                            style.bold,
                            style.italic,
                            cluster_slice,
                        )
                    })
                    .or_else(|| {
                        let fallback_fam = match prof {
                            8 => Some("Times New Roman"),
                            9 => Some("Arial"),
                            _ => None,
                        }?;
                        lookup_cluster_metric_advance_em(
                            fallback_fam,
                            &actual_family,
                            style.bold,
                            style.italic,
                            cluster_slice,
                        )
                        .or_else(|| {
                            crate::metrics::lookup_profile_text_advance(
                                fallback_fam,
                                style.bold,
                                style.italic,
                                cluster_slice,
                            )
                        })
                    });
                    metric_matched_latin = hit.is_some();
                    hit
                } else {
                    None
                }
            }
        } else if style.requested_family.eq_ignore_ascii_case("Wingdings 3")
            && !actual_family.eq_ignore_ascii_case("Wingdings 3")
            && !cluster_slice.is_empty()
            && cluster_slice
                .chars()
                .all(|c| matches!(c, '\u{F033}' | '\u{F034}' | '\u{F035}' | '\u{F036}'))
        {
            // Wingdings 3 small directional arrows share a 1135/2048 em advance.
            Some((1135.0 / 2048.0) * cluster_slice.chars().count() as f64)
        } else if is_open_cjk_req
            && !cluster_slice.is_empty()
            && (req_ea_canon.is_some()
                || cluster_slice.chars().any(|c| {
                    c == '\u{3000}'
                        || matches!(c as u32, 0x2460..=0x2487 | 0x203B | 0x25CB)
                        || is_cjk_wide_char(c)
                }))
        {
            let target_ea = if req_ea_canon.is_some() {
                req_ea_canon
            } else {
                style_ea_canon
            };
            target_ea.and_then(|ea| {
                if actual_family.eq_ignore_ascii_case(ea) {
                    return None;
                }
                lookup_cluster_metric_advance_em(ea, &actual_family, style.bold, style.italic, cluster_slice)
                    .or_else(|| {
                        crate::metrics::lookup_profile_text_advance(
                            ea,
                            style.bold,
                            style.italic,
                            cluster_slice,
                        )
                    })
                    .or_else(|| {
                        if cluster_slice == "\u{3000}" {
                            return Some(1.0);
                        }
                        if matches!(
                            ea,
                            "MS Gothic" | "MS Mincho" | "SimSun" | "NSimSun" | "MingLiU"
                        ) {
                            let mut sum = 0.0f64;
                            for c in cluster_slice.chars() {
                                if matches!(c as u32, 0x20..=0x7E | 0xFF61..=0xFF9F) {
                                    sum += 0.5;
                                } else if is_cjk_wide_char(c)
                                    || matches!(c as u32, 0x2460..=0x2487 | 0x203B | 0x25CB | 0x3000)
                                {
                                    sum += 1.0;
                                } else {
                                    return None;
                                }
                            }
                            Some(sum)
                        } else {
                            None
                        }
                    })
            })
        } else if use_metric_match && !cluster_slice.is_empty() && size_mult == 1.0 {
            let hit = lookup_cluster_metric_advance_em(
                &style.requested_family,
                &actual_family,
                style.bold,
                style.italic,
                cluster_slice,
            )
            .or_else(|| {
                crate::metrics::lookup_profile_text_advance(
                    &style.requested_family,
                    style.bold,
                    style.italic,
                    cluster_slice,
                )
            });
            metric_matched_latin = hit.is_some();
            hit
        } else {
            None
        };

        // Apply MS calligraphic Arabic pair kerning and 2/3-glyph GSUB ligature deltas
        // (`Simplified Arabic`, `Traditional Arabic`, `Arabic Typesetting`, `Sakkal Majalla`).
        if rtl && rtl_matched_cluster && adv_count == 1 && cidx > 0 {
            if let (Some(prof), Some(tf), Some(target_em)) =
                (rtl_prof, ttf_face.as_ref(), target_cluster_em.as_mut())
            {
                let (_, _, next_start, next_end, next_gid, next_adv_count) =
                    cluster_spans[cidx - 1];
                if next_start == orig_end
                    && next_end > next_start
                    && next_gid != 0
                    && next_adv_count == 1
                    && primary_adv_gid != 0
                {
                    if let Some(delta) = super::rtl_metrics::arabic_kern_advance_em(
                        prof,
                        tf,
                        &rb_face,
                        face_cache_key,
                        style.bold,
                        full_text,
                        full_start,
                        piece_base + next_start,
                        piece_base + next_end,
                        ttf_parser::GlyphId(primary_adv_gid as u16),
                        ttf_parser::GlyphId(next_gid as u16),
                    ) {
                        if *target_em + delta >= -0.15 {
                            *target_em += delta;
                        }
                    }
                }
            }
        }

        // Preserve pair kerning when metric-matching Latin substitutes (`Times New Roman` ->
        // `Liberation Serif`, `Aptos` -> `Carlito`, etc.) under `<w:kern>`.
        if kern_enabled && metric_matched_latin {
            if let Some(ref mut target_em) = target_cluster_em {
                let cur_ch = cluster_slice.chars().last();
                let next_ch = piece_text[orig_end..].chars().next();
                let explicit_kern = match (cur_ch, next_ch) {
                    (Some(l), Some(r)) => oxdocx_metrics::lookup_text_kern_em(
                        &style.requested_family,
                        &actual_family,
                        style.bold,
                        style.italic,
                        l,
                        r,
                    ),
                    _ => None,
                };
                if let Some(k) = explicit_kern {
                    *target_em = (*target_em + k).max(0.0);
                } else if is_metric_compatible_kern_substitute(&style.requested_family, &actual_family)
                {
                    if let Some(tf) = ttf_face.as_ref() {
                        let mut hmtx_sum_em = 0.0f64;
                        let mut all_ok = true;
                        for info in &infos[i..j] {
                            if let Some(adv) =
                                tf.glyph_hor_advance(ttf_parser::GlyphId(info.glyph_id as u16))
                            {
                                hmtx_sum_em += f64::from(adv) / upem;
                            } else {
                                all_ok = false;
                                break;
                            }
                        }
                        if all_ok {
                            let kern_delta = raw_sum_em - hmtx_sum_em;
                            if kern_delta.abs() > 1e-5 && kern_delta.abs() < 0.35 {
                                *target_em = (*target_em + kern_delta).max(0.0);
                            }
                        }
                    }
                }
            }
        }

        // Shift overflowing open Arabic substitute glyphs left inside narrow calligraphic slots
        // (`Traditional Arabic`, `Arabic Typesetting`, `Sakkal Majalla`) so ink stays in bounds.
        let rtl_align_shift_em = if rtl
            && matches!(rtl_prof, Some(1..=3))
            && adv_count == 1
            && target_cluster_em.is_some()
        {
            let target_em = target_cluster_em.unwrap();
            let native_adv_base = raw_sum_em * opt_scale;
            let overflow = native_adv_base - target_em;
            if overflow > 0.01 {
                let has_left_neighbor = cidx > 0
                    && piece_text
                        .get(cluster_spans[cidx - 1].2..cluster_spans[cidx - 1].3)
                        .and_then(|s| s.chars().next())
                        .is_some_and(|ch| !ch.is_whitespace());
                let factor = if has_left_neighbor { 1.0 } else { 0.5 };
                -overflow * factor
            } else {
                0.0
            }
        } else {
            0.0
        };

        let cluster_opt_y_em = if is_cjk_tofu {
            opt_y_shift_em
        } else {
            cluster_slice.chars().next().map_or(0.0, |c| {
                super::rtl_metrics::optical_y_shift_em(
                    rtl_prof,
                    query_family,
                    &actual_family,
                    c,
                    align_traditional_ink,
                )
            })
        };

        for k in i..j {
            let info = &infos[k];
            let pos = &positions[k];
            let mut adv_em = if is_zero_width_ctrl {
                0.0
            } else if let Some(target_em) = target_cluster_em {
                if adv_count == 1 && rtl_matched_cluster {
                    if info.glyph_id != 0 && pos.x_advance > 0 {
                        target_em
                    } else {
                        0.0
                    }
                } else if raw_sum_em > 1e-6 {
                    (f64::from(pos.x_advance) / upem) * (target_em / raw_sum_em)
                } else if k == i {
                    target_em
                } else {
                    0.0
                }
            } else {
                f64::from(pos.x_advance) / upem
            };

            adv_em *= h_scale;
            if k + 1 == j && !is_zero_width_ctrl {
                let extra_cjk_em = if cjk_extra_tracking_em.abs() > 1e-6
                    && !cluster_slice.is_empty()
                    && cluster_slice.chars().all(is_cjk_wide_char)
                {
                    cjk_extra_tracking_em
                } else {
                    0.0
                };
                let eff_tracking_em = tracking_em + extra_cjk_em;
                if rtl_matched_cluster {
                    adv_em += eff_tracking_em;
                } else {
                    adv_em = (adv_em + eff_tracking_em).max(0.0);
                }
            }

            let mut x_off_em = (f64::from(pos.x_offset) / upem) * h_scale;
            let mut y_off_em = f64::from(pos.y_offset) / upem;

            // Center narrow Latin `.notdef` box inside a 1.0em CJK cell, or center slightly
            // narrower Noto Sans KR Hangul glyphs inside their 1.0em MS Korean cell.
            if is_cjk_tofu && info.glyph_id == 0 && k == i {
                if let Some((xmin, bw, _, _)) = notdef_bbox_em {
                    let scaled_adv = adv_em / opt_scale;
                    x_off_em = ((scaled_adv - bw) * 0.5 - xmin).max(0.0) * opt_scale;
                }
            } else if is_hangul_noto_kr && k == i {
                x_off_em += ((1.0 - raw_sum_em) * 0.5) * h_scale;
            }

            // Compensate glyph advances and offsets when optical size scaling is active.
            if (opt_scale - 1.0).abs() > 1e-4 {
                adv_em /= opt_scale;
                x_off_em = (x_off_em + rtl_align_shift_em) / opt_scale;
                y_off_em = (y_off_em + cluster_opt_y_em) / opt_scale;
            } else {
                if rtl_align_shift_em.abs() > 1e-4 {
                    x_off_em += rtl_align_shift_em;
                }
                if cluster_opt_y_em.abs() > 1e-4 {
                    y_off_em += cluster_opt_y_em;
                }
            }

            // Assign the full cluster text range to every glyph in the cluster so `krilla`
            // emits a single coherent `/ActualText` span for multi-glyph shaping (ligatures,
            // Arabic combining marks) without splitting or reordering glyphs.
            let range = orig_start..orig_end;

            let mut gid = if is_zero_width_ctrl {
                // Avoid `.notdef` boxes for soft hyphens and zero-width spaces.
                ttf_face
                    .as_ref()
                    .and_then(|f| f.glyph_index(' '))
                    .map_or(0, |g| u32::from(g.0))
            } else {
                info.glyph_id
            };
            // `rustybuzz` may return `.notdef` (0) for Windows Symbol (plat=3, enc=0) PUA codepoints
            // in legacy symbol faces (`Symbol`, `Wingdings`); resolve the exact glyph ID & advance directly.
            if !is_zero_width_ctrl && gid == 0 && loaded.is_symbol_cmap && k == i {
                if let Some(orig_ch) = cluster_slice.chars().next() {
                    let mapped_ch = loaded.map_char_for_cmap(orig_ch);
                    if let Some(tf) = ttf_face.as_ref() {
                        if let Some(sgid) = super::font_pool::face_glyph_index(tf, mapped_ch) {
                            gid = u32::from(sgid.0);
                            if let Some(hor_adv) = tf.glyph_hor_advance(sgid) {
                                adv_em = ((f64::from(hor_adv) / upem) * h_scale + tracking_em).max(0.0);
                            }
                        }
                    }
                }
            }

            glyphs.push(PositionedGlyph {
                glyph_id: gid,
                text_range: range,
                x_advance_em: adv_em,
                x_offset_em: x_off_em,
                y_offset_em: y_off_em,
                is_space: is_space_cluster && k == i,
            });
        }
    }

    let width_pt: f64 = glyphs
        .iter()
        .map(|g| g.x_advance_em * eff_render_size_pt)
        .sum();
    let (face_win_ascent_ratio, face_win_descent_ratio, face_word_single_ratio) =
        resolve_segment_vertical_ratios(
            loaded,
            query_family,
            style,
            piece_text,
            rtl,
            rtl_prof,
            is_cjk_tofu,
        );
    let face_east_asian_family = resolve_segment_east_asian_family(
        &loaded.actual_family,
        effective_req_fam,
        query_family,
        style,
        piece_text,
    );

    if let Some(key) = cache_key {
        if pool.shape_cache.len() < 32_768 {
            pool.shape_cache.insert(key, glyphs.clone());
        }
    }

    Some(ShapedSegment {
        face,
        text: piece_text.to_string(),
        render_size_pt: eff_render_size_pt,
        baseline_shift_pt,
        rtl,
        style: style.clone(),
        glyphs,
        width_pt,
        face_win_ascent_ratio,
        face_win_descent_ratio,
        face_word_single_ratio,
        face_east_asian_family,
        is_fallback_face,
    })
}

fn lookup_cluster_metric_advance_em(
    requested: &str,
    actual: &str,
    bold: bool,
    italic: bool,
    slice: &str,
) -> Option<f64> {
    if slice.is_empty() {
        return None;
    }
    let mut sum = 0.0f64;
    for ch in slice.chars() {
        sum += oxdocx_metrics::lookup_text_advance_em(requested, actual, bold, italic, ch)?;
    }
    Some(sum)
}

fn is_metric_compatible_kern_substitute(requested: &str, actual: &str) -> bool {
    let req = requested.trim().to_ascii_lowercase();
    let act = actual.trim().to_ascii_lowercase();
    matches!(
        (req.as_str(), act.as_str()),
        ("times new roman", "liberation serif")
            | ("arial", "liberation sans")
            | ("arial narrow", "liberation sans narrow")
            | ("courier new", "liberation mono")
            | ("calibri" | "calibri light", "carlito")
            | ("cambria", "caladea")
            | (
                "aptos"
                    | "aptos display"
                    | "aptos narrow"
                    | "aptos light"
                    | "aptos semibold"
                    | "aptos extrabold",
                "intos" | "intos display" | "intos narrow"
            )
    )
}

fn resolve_segment_east_asian_family(
    actual_family: &str,
    effective_req_fam: &str,
    query_family: &str,
    style: &ResolvedRunStyle,
    piece_text: &str,
) -> Option<&'static str> {
    if let Some(fe) = super::linebreak::canonical_east_asian_declared_font(actual_family) {
        return Some(fe);
    }
    if !crate::metrics::is_pure_rust() {
        return None;
    }
    if !piece_text.chars().any(is_cjk_wide_char) {
        return None;
    }
    super::linebreak::canonical_east_asian_declared_font(effective_req_fam)
        .or_else(|| {
            style
                .east_asia_family
                .as_deref()
                .and_then(super::linebreak::canonical_east_asian_declared_font)
        })
        .or_else(|| super::linebreak::canonical_east_asian_declared_font(query_family))
        .or_else(|| {
            let act_low = actual_family.trim().to_ascii_lowercase();
            if act_low.contains("noto") && act_low.contains("jp") {
                Some("MS Mincho")
            } else if act_low.contains("noto") && act_low.contains("kr") {
                Some("Malgun Gothic")
            } else if act_low.contains("noto")
                && (act_low.contains("sc") || act_low.contains("tc"))
            {
                Some("SimSun")
            } else if piece_text
                .chars()
                .any(|c| matches!(c as u32, 0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF))
                || style
                    .east_asia_lang
                    .as_deref()
                    .is_some_and(|l| l.to_ascii_lowercase().starts_with("ko"))
            {
                Some("Malgun Gothic")
            } else if piece_text
                .chars()
                .any(|c| matches!(c as u32, 0x3040..=0x30FF | 0x31F0..=0x31FF))
                || style
                    .east_asia_lang
                    .as_deref()
                    .is_some_and(|l| l.to_ascii_lowercase().starts_with("ja"))
            {
                Some("MS Mincho")
            } else {
                Some("SimSun")
            }
        })
}

fn resolve_segment_vertical_ratios(
    loaded: &super::font_pool::LoadedFont,
    query_family: &str,
    style: &ResolvedRunStyle,
    piece_text: &str,
    rtl: bool,
    rtl_prof: Option<usize>,
    is_cjk_tofu: bool,
) -> (f64, f64, f64) {
    let is_open = crate::metrics::is_pure_rust();
    let is_sub = !loaded.actual_family.eq_ignore_ascii_case(query_family);

    // Preserve Windows Segoe UI Symbol vertical box (2210/514/2724 at 2048 upem) when ballot
    // checkboxes (`☐`/`☑`/`☒`) fall back to DejaVu Sans in Open font sets.
    if is_open
        && !loaded.actual_family.eq_ignore_ascii_case("Segoe UI Symbol")
        && piece_text
            .chars()
            .any(|c| matches!(c, '☐' | '☑' | '☒' | '✓' | '✔' | '✕' | '✖' | '✗' | '✘'))
    {
        return (2210.0 / 2048.0, 514.0 / 2048.0, 2724.0 / 2048.0);
    }

    // Preserve reference MS RTL face vertical metrics (`David`, `Sakkal Majalla`, `Simplified
    // Arabic`, `Traditional Arabic`, `Arabic Typesetting`, `Times New Roman`, `Arial`) when
    // rendered through an Open substitute (`Liberation Serif`, `DejaVu Sans`, `Noto Sans Arabic`).
    let has_rtl_script = rtl || piece_text.chars().any(super::rtl_metrics::is_rtl_block_char);
    if is_sub && (rtl_prof.is_some() || (is_open && has_rtl_script)) {
        if let Some((win_asc, win_desc)) = crate::bidi::line_metrics(query_family, style.bold) {
            let dcmm_single = oxdocx_metrics::lookup_vertical_metrics(
                query_family,
                style.bold,
                style.italic,
            )
            .map_or(0.0, |vm| vm.word_single_ratio);
            return (win_asc, win_desc, (win_asc + win_desc).max(dcmm_single));
        }
        return (
            style.win_ascent_ratio,
            style.win_descent_ratio,
            style.word_single_ratio,
        );
    }

    // Preserve MS CJK face vertical metrics instead of tall Open substitutes (`Noto Sans JP`
    // 1.448em vs `MS Mincho` 1.0em) and for Latin `.notdef` CJK placeholders in Open53.
    if is_open && (is_cjk_tofu || (is_sub && piece_text.chars().any(is_cjk_wide_char))) {
        let ea_vm = style
            .east_asia_family
            .as_deref()
            .and_then(|ea| oxdocx_metrics::lookup_vertical_metrics(ea, style.bold, style.italic))
            .or_else(|| {
                oxdocx_metrics::lookup_vertical_metrics(query_family, style.bold, style.italic)
            });
        if let Some(vm) = ea_vm {
            return (vm.win_ascent_ratio, vm.win_descent_ratio, vm.word_single_ratio);
        }
        return (
            style.win_ascent_ratio,
            style.win_descent_ratio,
            style.word_single_ratio,
        );
    }

    (
        loaded.win_ascent_ratio,
        loaded.win_descent_ratio,
        loaded.word_single_ratio,
    )
}

fn is_combining_mark(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0300..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06ED
            | 0x0900..=0x0903
            | 0x093A..=0x094F
            | 0x0951..=0x0957
            | 0x0962..=0x0963
            | 0xFE20..=0xFE2F
    )
}
