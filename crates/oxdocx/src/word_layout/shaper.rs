//! Direct OpenType shaping (`rustybuzz` + `ttf-parser` + `unicode-bidi`) with
//! cross-platform Metric-Matched Shaping for Open-Fonts substitutes.

use std::ops::Range;

use rustybuzz::{Direction, Feature, UnicodeBuffer};
use ttf_parser::Tag;

use super::font_pool::{FontPool, ResolvedFace, ShapeCacheKey};
use super::ir::{BorderStroke, ResolvedRunStyle};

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
    /// A pending leader contains one pattern unit and reserves the full tab
    /// span until pagination has applied cell, frame and column offsets.
    pub leader_pitch_pt: Option<f64>,
    pub face_win_ascent_ratio: f64,
    pub face_win_descent_ratio: f64,
    pub face_word_single_ratio: f64,
    pub face_ext_leading_ratio: f64,
    pub face_east_asian_family: Option<&'static str>,
    pub is_fallback_face: bool,
    pub border: Option<BorderStroke>,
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
        let base_query_family = if style.requested_family.is_empty() {
            style.resolved_family.as_str()
        } else {
            style.requested_family.as_str()
        };
        let use_high_ansi_slot = style.high_ansi_family.is_some()
            && !rtl
            && is_high_ansi_slot_char(ch, style.east_asia_lang.as_deref());
        let query_family = if use_high_ansi_slot {
            style.high_ansi_family.as_deref().unwrap_or(base_query_family)
        } else {
            base_query_family
        };
        let lookup_ch = if super::font_pool::is_legacy_symbol_family(query_family)
            || matches!(ch as u32, 0xF020..=0xF0FF)
        {
            let primary_covers = pool
                .resolve_primary(query_family, style.bold, style.italic)
                .is_some_and(|rf| {
                    let lf = pool.get(rf.font_id);
                    lf.is_symbol_cmap || lf.has_char(ch)
                });
            if primary_covers {
                ch
            } else {
                super::font_pool::decode_symbol_pua_to_unicode(query_family, ch).unwrap_or(ch)
            }
        } else if ch == '\u{2011}' {
            // MS Word renders `<w:noBreakHyphen/>` using the active face's ASCII hyphen-minus
            // when the face lacks a dedicated U+2011 glyph, avoiding a fallback face switch
            // that splits underlines/strikethroughs and alters advance metrics.
            let needs_ascii_hyphen = pool
                .resolve_primary(query_family, style.bold, style.italic)
                .is_some_and(|rf| {
                    let lf = pool.get(rf.font_id);
                    !lf.has_char('\u{2011}') && lf.has_char('-')
                });
            if needs_ascii_hyphen { '-' } else { ch }
        } else {
            ch
        };
        let Some((face, req_fam, is_fb)) = pool.resolve_for_char(
            query_family,
            style.east_asia_family.as_deref(),
            style.east_asia_lang.as_deref(),
            style.bold,
            style.italic,
            lookup_ch,
        ) else {
            continue;
        };
        // Keep regular spaces attached to the active face to avoid splitting word runs unnecessarily,
        // except when ASCII and High-ANSI slots use distinct families (ECMA-376 §17.3.2.26).
        if (ch == ' ' || ch == '\u{00A0}') && !pieces.is_empty() {
            let last = pieces.last_mut().unwrap();
            let same_slot = style.high_ansi_family.is_none()
                || last.1.eq_ignore_ascii_case(&req_fam);
            if same_slot && last.4 == 0 && pool.get(last.0.font_id).has_char(' ') {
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
    let is_slot_override_piece = style
        .high_ansi_family
        .as_deref()
        .is_some_and(|ha| effective_req_fam.eq_ignore_ascii_case(ha));
    let mm_req_fam = if is_slot_override_piece {
        effective_req_fam
    } else {
        style.requested_family.as_str()
    };
    let use_metric_match = size_mult == 1.0
        && !mm_req_fam.eq_ignore_ascii_case(&actual_family)
        && effective_req_fam.eq_ignore_ascii_case(mm_req_fam);
    let actual_ea_canon = super::linebreak::canonical_east_asian_declared_font(&actual_family);
    let cjk_needs_metric_sub = |ea: &str| -> bool {
        if ea.eq_ignore_ascii_case(&actual_family) || actual_ea_canon == Some(ea) {
            return false;
        }
        // On Windows, preserve native fallback metrics for legacy Korean faces substituted
        // by Malgun Gothic and for DengXian suppressed under narrow docGrid (Microsoft YaHei).
        if !crate::metrics::is_pure_rust()
            && ((matches!(ea, "Batang" | "Gungsuh" | "Gulim" | "Dotum")
                && actual_ea_canon == Some("Malgun Gothic"))
                || (matches!(
                    ea,
                    "DengXian"
                        | "DengXian Light"
                        | "DFKai-SB"
                        | "FangSong"
                        | "KaiTi"
                        | "SimHei"
                        | "FangSong_GB2312"
                        | "KaiTi_GB2312"
                ) && actual_ea_canon == Some("Microsoft YaHei")))
        {
            return false;
        }
        true
    };
    let is_sub_cjk_req = size_mult == 1.0
        && (super::linebreak::canonical_east_asian_declared_font(&style.requested_family)
            .is_some_and(cjk_needs_metric_sub)
            || style
                .east_asia_family
                .as_deref()
                .and_then(super::linebreak::canonical_east_asian_declared_font)
                .is_some_and(cjk_needs_metric_sub));
    let can_cache = piece_text.len() <= 64
        && opt_scale_milli == 1000
        && !is_cjk_tofu
        && !is_sub_cjk_req
        && rtl_prof.is_none()
        && style.cjk_extra_tracking_pt.abs() < 1e-6
        && !actual_family.eq_ignore_ascii_case("Noto Sans KR");

    let shaping_lang_tag = select_shaping_language_tag(piece_text, style, rtl);
    let cache_key = if can_cache {
        let key = ShapeCacheKey {
            font_id: face.font_id,
            rtl,
            metric_match_family: use_metric_match.then(|| mm_req_fam.to_string()),
            lang_tag: shaping_lang_tag.map(str::to_owned),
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
            let (
                face_win_ascent_ratio,
                face_win_descent_ratio,
                face_word_single_ratio,
                face_ext_leading_ratio,
            ) = resolve_segment_vertical_ratios(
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
                leader_pitch_pt: None,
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
                face_ext_leading_ratio,
                face_east_asian_family,
                is_fallback_face,
                border: None,
            });
        }
        Some(key)
    } else {
        None
    };

    let loaded = pool.get(face.font_id);
    let mut rb_face = rustybuzz::Face::from_slice(&loaded.bytes, loaded.face_index)?;
    if !loaded.var_coords.is_empty() {
        let variations: Vec<rustybuzz::Variation> = loaded
            .var_coords
            .iter()
            .map(|&(tag, value)| rustybuzz::Variation {
                tag: Tag::from_bytes(&tag),
                value,
            })
            .collect();
        rb_face.set_variations(&variations);
    }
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

    let sym_query_family = if style.requested_family.is_empty() {
        style.resolved_family.as_str()
    } else {
        style.requested_family.as_str()
    };
    let is_sym_fallback = !loaded.is_symbol_cmap
        && (super::font_pool::is_legacy_symbol_family(sym_query_family)
            || piece_text
                .chars()
                .any(|c| matches!(c as u32, 0xF020..=0xF0FF)));

    for (orig_off, ch) in piece_text.char_indices() {
        char_boundaries_orig.push(orig_off);
        let mapped = if ch == '\u{00A0}'
            || (super::font_pool::is_typographic_space(ch) && !loaded.has_char(ch))
        {
            // MS Word shapes non-breaking space and missing Unicode typographic spaces using
            // the primary face's space glyph (with exact em advance for typographic spaces)
            // instead of jumping to a taller fallback font such as Calibri.
            ' '
        } else if ch == '\u{2011}' && !loaded.has_char(ch) && loaded.has_char('-') {
            '-'
        } else if matches!(ch, '\u{00AD}' | '\u{200B}') {
            // Zero-width soft hyphen / ZWSP inside a line (visible hyphen is shaped separately on break).
            ch
        } else if is_sym_fallback
            && (!loaded.has_char(ch)
                || (super::font_pool::is_legacy_symbol_family(sym_query_family)
                    && (0x20..=0xFF).contains(&(ch as u32))))
        {
            super::font_pool::decode_symbol_pua_to_unicode(sym_query_family, ch)
                .unwrap_or_else(|| loaded.map_char_for_cmap(ch))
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
    if let Some(lang_str) = shaping_lang_tag {
        if let Ok(lang) = <rustybuzz::Language as std::str::FromStr>::from_str(lang_str) {
            buffer.set_language(lang);
        }
    }
    // Populate the OpenType script tag (`latn`, `cyrl`, `grek`, `arab`, `deva`, `thai`, ...)
    // without overriding our explicit BiDi direction or language tag.
    buffer.guess_segment_properties();

    let has_arabic = shaped_input.chars().any(|c| {
        matches!(
            c as u32,
            0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF
        )
    });
    let has_complex_script = has_complex_shaping_script(&shaped_input);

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
    // `<w14:ligatures>`. Never suppress ligatures on Arabic/RTL or Indic/SEA/complex script runs
    // whose OpenType conjuncts and vowel/cluster shaping rely on `liga`/`clig`.
    if !has_arabic && !rtl && !has_complex_script {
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
        let is_missing_typo_space = !cluster_slice.is_empty()
            && cluster_slice.chars().all(super::font_pool::is_typographic_space)
            && cluster_slice.chars().any(|c| !loaded.has_char(c));
        let mut target_cluster_em = if is_zero_width_ctrl {
            Some(0.0)
        } else if is_missing_typo_space {
            let em: f64 = cluster_slice
                .chars()
                .map(|c| match c {
                    '\u{2000}' | '\u{2002}' | '\u{2007}' => 0.5,
                    '\u{2001}' | '\u{2003}' => 1.0,
                    '\u{2004}' => 1.0 / 3.0,
                    '\u{2005}' | '\u{2008}' => 0.25,
                    '\u{2006}' => 1.0 / 6.0,
                    '\u{2009}' | '\u{202F}' => 0.2,
                    '\u{200A}' => 0.1,
                    _ => 0.25,
                })
                .sum();
            Some(em)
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
                        mm_req_fam,
                        &actual_family,
                        style.bold,
                        style.italic,
                        cluster_slice,
                    )
                    .or_else(|| {
                        crate::metrics::lookup_profile_text_advance(
                            mm_req_fam,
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
        } else if is_sub_cjk_req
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
                let actual_canon =
                    super::linebreak::canonical_east_asian_declared_font(&actual_family);
                if actual_family.eq_ignore_ascii_case(ea) || actual_canon == Some(ea) {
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
                mm_req_fam,
                &actual_family,
                style.bold,
                style.italic,
                cluster_slice,
            )
            .or_else(|| {
                crate::metrics::lookup_profile_text_advance(
                    mm_req_fam,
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
                        mm_req_fam,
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
                } else if is_metric_compatible_kern_substitute(mm_req_fam, &actual_family)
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

        let tracking_glyph_k = (i..j)
            .rev()
            .find(|&idx| positions[idx].x_advance > 0)
            .unwrap_or(j - 1);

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
            if k == tracking_glyph_k && !is_zero_width_ctrl {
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
    let (
        face_win_ascent_ratio,
        face_win_descent_ratio,
        face_word_single_ratio,
        face_ext_leading_ratio,
    ) = resolve_segment_vertical_ratios(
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
        leader_pitch_pt: None,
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
        face_ext_leading_ratio,
        face_east_asian_family,
        is_fallback_face,
        border: None,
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
    if !piece_text.chars().any(is_cjk_wide_char) {
        return None;
    }
    let resolved_from_decl = super::linebreak::canonical_east_asian_declared_font(effective_req_fam)
        .or_else(|| {
            style
                .east_asia_family
                .as_deref()
                .and_then(super::linebreak::canonical_east_asian_declared_font)
        })
        .or_else(|| super::linebreak::canonical_east_asian_declared_font(query_family));
    if resolved_from_decl.is_some() || !crate::metrics::is_pure_rust() {
        return resolved_from_decl;
    }
    let act_low = actual_family.trim().to_ascii_lowercase();
    if act_low.contains("noto") && act_low.contains("jp") {
        Some("MS Mincho")
    } else if act_low.contains("noto") && act_low.contains("kr") {
        Some("Malgun Gothic")
    } else if act_low.contains("noto") && (act_low.contains("sc") || act_low.contains("tc")) {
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
}

fn resolve_segment_vertical_ratios(
    loaded: &super::font_pool::LoadedFont,
    query_family: &str,
    style: &ResolvedRunStyle,
    piece_text: &str,
    rtl: bool,
    rtl_prof: Option<usize>,
    is_cjk_tofu: bool,
) -> (f64, f64, f64, f64) {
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
        return (2210.0 / 2048.0, 514.0 / 2048.0, 2724.0 / 2048.0, 0.0);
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
            return (win_asc, win_desc, (win_asc + win_desc).max(dcmm_single), 0.0);
        }
        return (
            style.win_ascent_ratio,
            style.win_descent_ratio,
            style.word_single_ratio,
            style.ext_leading_ratio,
        );
    }

    // Preserve MS CJK face vertical metrics when substituted by another face (both in Open
    // sets like `Noto Sans JP` 1.448em vs `MS Mincho` 1.0em, and in Windows when an absent CJK
    // face falls back to another installed CJK face) as well as for Latin `.notdef` CJK placeholders.
    let has_cjk_wide = piece_text.chars().any(is_cjk_wide_char);
    let ea_target = style
        .east_asia_family
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(query_family);
    let actual_ea_canon = super::linebreak::canonical_east_asian_declared_font(&loaded.actual_family);
    let target_ea_canon = super::linebreak::canonical_east_asian_declared_font(ea_target);
    let keep_win_native_ea_sub = !is_open
        && ((matches!(target_ea_canon, Some("Batang" | "Gungsuh" | "Gulim" | "Dotum"))
            && actual_ea_canon == Some("Malgun Gothic"))
            || (matches!(
                target_ea_canon,
                Some(
                    "DengXian"
                        | "DengXian Light"
                        | "DFKai-SB"
                        | "FangSong"
                        | "KaiTi"
                        | "SimHei"
                        | "FangSong_GB2312"
                        | "KaiTi_GB2312"
                )
            ) && actual_ea_canon == Some("Microsoft YaHei")));
    let is_cjk_sub = has_cjk_wide
        && !keep_win_native_ea_sub
        && !loaded.actual_family.eq_ignore_ascii_case(ea_target)
        && !oxdocx_metrics::metric_match::same_family(ea_target, &loaded.actual_family)
        && !(actual_ea_canon.is_some() && actual_ea_canon == target_ea_canon);
    if (is_open && is_cjk_tofu) || is_cjk_sub {
        let ea_vm = style
            .east_asia_family
            .as_deref()
            .and_then(|ea| oxdocx_metrics::lookup_vertical_metrics(ea, style.bold, style.italic))
            .or_else(|| {
                oxdocx_metrics::lookup_vertical_metrics(query_family, style.bold, style.italic)
            });
        if let Some(vm) = ea_vm {
            return (vm.win_ascent_ratio, vm.win_descent_ratio, vm.word_single_ratio, 0.0);
        }
        if is_open {
            return (
                style.win_ascent_ratio,
                style.win_descent_ratio,
                style.word_single_ratio,
                style.ext_leading_ratio,
            );
        }
    }

    (
        loaded.win_ascent_ratio,
        loaded.win_descent_ratio,
        loaded.word_single_ratio,
        loaded.ext_leading_ratio,
    )
}

fn is_high_ansi_slot_char(ch: char, east_asia_lang: Option<&str>) -> bool {
    let cp = ch as u32;
    if matches!(
        cp,
        0x0080..=0x02FF
            | 0x0370..=0x052F
            | 0x1E00..=0x1FFF
    ) {
        return true;
    }
    let is_cjk_lang = east_asia_lang.is_some_and(|l| {
        let low = l.trim().to_ascii_lowercase();
        low.starts_with("ja") || low.starts_with("zh") || low.starts_with("ko")
    });
    !is_cjk_lang && matches!(cp, 0x2010..=0x203A)
}

fn is_complex_shaping_char(c: char) -> bool {
    matches!(
        c as u32,
        0x0700..=0x074F // Syriac
            | 0x0780..=0x07BF // Thaana
            | 0x0900..=0x0DFF // Indic: Devanagari, Bengali, Gurmukhi, Gujarati, Oriya, Tamil, Telugu, Kannada, Malayalam, Sinhala
            | 0x0E00..=0x0FFF // Thai, Lao, Tibetan
            | 0x1000..=0x109F // Myanmar
            | 0x1780..=0x17FF // Khmer
            | 0x1800..=0x18AF // Mongolian
            | 0xAA60..=0xAA7F // Myanmar Extended-A
    )
}

fn has_complex_shaping_script(text: &str) -> bool {
    text.chars().any(is_complex_shaping_char)
}

fn select_shaping_language_tag<'a>(
    piece_text: &str,
    style: &'a ResolvedRunStyle,
    rtl: bool,
) -> Option<&'a str> {
    let raw = if piece_text.chars().any(is_cjk_wide_char) {
        style.east_asia_lang.as_deref()
    } else if rtl || has_complex_shaping_script(piece_text) {
        style.bidi_lang.as_deref().or(style.lang.as_deref())
    } else {
        style.lang.as_deref()
    }?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("en-us") || trimmed.eq_ignore_ascii_case("en") {
        return None;
    }
    Some(trimmed)
}

pub(crate) fn is_combining_mark(ch: char) -> bool {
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
            | 0x0711
            | 0x0730..=0x074A
            | 0x07A6..=0x07B0
            // Devanagari
            | 0x0900..=0x0903
            | 0x093A..=0x094F
            | 0x0951..=0x0957
            | 0x0962..=0x0963
            // Bengali
            | 0x0981..=0x0983
            | 0x09BC
            | 0x09BE..=0x09CD
            | 0x09D7
            | 0x09E2..=0x09E3
            // Gurmukhi
            | 0x0A01..=0x0A03
            | 0x0A3C
            | 0x0A3E..=0x0A4D
            | 0x0A51
            | 0x0A70..=0x0A71
            | 0x0A75
            // Gujarati
            | 0x0A81..=0x0A83
            | 0x0ABC
            | 0x0ABE..=0x0ACD
            | 0x0AE2..=0x0AE3
            // Oriya
            | 0x0B01..=0x0B03
            | 0x0B3C
            | 0x0B3E..=0x0B4D
            | 0x0B55..=0x0B57
            | 0x0B62..=0x0B63
            // Tamil
            | 0x0B82
            | 0x0BBE..=0x0BCD
            | 0x0BD7
            // Telugu
            | 0x0C00..=0x0C04
            | 0x0C3C
            | 0x0C3E..=0x0C56
            | 0x0C62..=0x0C63
            // Kannada
            | 0x0C81..=0x0C83
            | 0x0CBC
            | 0x0CBE..=0x0CD6
            | 0x0CE2..=0x0CE3
            // Malayalam
            | 0x0D00..=0x0D03
            | 0x0D3B..=0x0D3C
            | 0x0D3E..=0x0D4D
            | 0x0D57
            | 0x0D62..=0x0D63
            // Sinhala
            | 0x0D81..=0x0D83
            | 0x0DCA
            | 0x0DCF..=0x0DDF
            | 0x0DF2..=0x0DF3
            // Thai
            | 0x0E31
            | 0x0E34..=0x0E3A
            | 0x0E47..=0x0E4E
            // Lao
            | 0x0EB1
            | 0x0EB4..=0x0EBC
            | 0x0EC8..=0x0ECD
            // Tibetan
            | 0x0F18..=0x0F19
            | 0x0F35
            | 0x0F37
            | 0x0F39
            | 0x0F3E..=0x0F3F
            | 0x0F71..=0x0F84
            | 0x0F86..=0x0F87
            | 0x0F8D..=0x0FBC
            | 0x0FC6
            // Myanmar
            | 0x102B..=0x103E
            | 0x1056..=0x1059
            | 0x105E..=0x1060
            | 0x1062..=0x1064
            | 0x1067..=0x106D
            | 0x1071..=0x1074
            | 0x1082..=0x108D
            | 0x108F
            | 0x109A..=0x109D
            | 0xAA7B..=0xAA7D
            // Ethiopic combining
            | 0x135D..=0x135F
            // Khmer
            | 0x17B4..=0x17D3
            | 0x17DD
            // Mongolian FVS/combining
            | 0x180B..=0x180F
            | 0x1885..=0x1886
            | 0x18A9
            // Variation Selectors & Combining Half Marks
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
    )
}
