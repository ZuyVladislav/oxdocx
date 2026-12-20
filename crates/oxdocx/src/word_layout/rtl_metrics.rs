//! Zero-dependency RTL (Arabic & Hebrew) metric matching for the direct layout shaper.
//!
//! Uses only numeric tables from [`oxdocx_metrics::rtl_width_data`] so Open font substitutes
//! (`Liberation Sans`, `Liberation Serif`, `DejaVu Sans`, `Noto Sans Arabic`, `Noto Sans Hebrew`)
//! match the exact glyph advances, optical scale, and baseline alignment of Windows MS faces.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Mutex, OnceLock};

use oxdocx_metrics::rtl_simplified_kern::{ARABIC_KERN_BYTES, ARABIC_KERN_RANGES};
use oxdocx_metrics::rtl_width_data::{FORMS, RANGES, WIDTHS};
use ttf_parser::{Face, GlyphId};
use unicode_bidi::{BidiClass, bidi_class};

const FAMILIES: [&str; 10] = [
    "Simplified Arabic",
    "Traditional Arabic",
    "Arabic Typesetting",
    "Sakkal Majalla",
    "David",
    "FrankRuehl",
    "Miriam",
    "Narkisim",
    "Times New Roman",
    "Arial",
];

fn width_em(profile: usize, bold: bool, scalar: u16) -> Option<f64> {
    let styles = RANGES.get(profile)?;
    let (start, mut len) = styles[usize::from(bold)];
    if len == 0 && bold {
        return width_em(profile, false, scalar);
    }
    let mut low = start;
    while len != 0 {
        let half = len / 2;
        let index = low + half;
        let bytes = &WIDTHS[index * 4..][..4];
        let key = u16::from_le_bytes([bytes[0], bytes[1]]);
        match key.cmp(&scalar) {
            std::cmp::Ordering::Equal => {
                let units = u16::from_le_bytes([bytes[2], bytes[3]]);
                return Some(f64::from(units) / 4096.0);
            }
            std::cmp::Ordering::Greater => len = half,
            std::cmp::Ordering::Less => {
                low = index + 1;
                len -= half + 1;
            }
        }
    }
    None
}

fn is_sans_arabic_parent(family: &str) -> bool {
    [
        "Aptos",
        "Aptos Display",
        "Aptos Narrow",
        "Calibri",
        "Calibri Light",
        "Tahoma",
        "Segoe UI",
        "Segoe UI Light",
        "Segoe UI Semilight",
        "Segoe UI Semibold",
        "Segoe UI Variable",
        "Candara",
        "Corbel",
        "Verdana",
        "Trebuchet MS",
        "Intos",
        "Intos Display",
        "Intos Narrow",
        "Carlito",
        "Carlito OpenText",
        "Carlito OpenDisplay",
        "Carlito OpenNarrow",
        "Carlito OpenSegoeUI",
    ]
    .iter()
    .any(|name| family.eq_ignore_ascii_case(name))
}

fn is_open_substitute_face(family: &str) -> bool {
    let lower = family.to_ascii_lowercase();
    lower.starts_with("noto ")
        || lower.starts_with("liberation ")
        || lower.starts_with("dejavu ")
        || lower.starts_with("carlito")
        || lower.starts_with("intos")
        || lower.starts_with("tinos")
        || lower.starts_with("arimo")
        || lower.starts_with("caladea")
        || lower.starts_with("freeserif")
        || lower.starts_with("freesans")
        || lower.starts_with("amiri")
        || lower.starts_with("frank ruhl")
}

pub(crate) fn profile(requested: &str, actual: &str) -> Option<usize> {
    let req = requested.trim().trim_matches(['"', '\'']);
    let act = actual.trim().trim_matches(['"', '\'']);
    if req.eq_ignore_ascii_case(act) || !is_open_substitute_face(act) {
        return None;
    }
    if let Some(pos) = FAMILIES.iter().position(|name| req.eq_ignore_ascii_case(name)) {
        return Some(pos);
    }
    if is_sans_arabic_parent(req) && !act.eq_ignore_ascii_case("Arial") {
        return Some(9);
    }
    if req.eq_ignore_ascii_case("Jameel Noori Nastaleeq")
        && !act.eq_ignore_ascii_case("Arial")
        && !act.eq_ignore_ascii_case("Times New Roman")
    {
        return Some(9);
    }
    // Uninstalled specialty Arabic/Quranic fonts (e.g. Uthmanic Script) fall back to
    // Times New Roman on Windows Word; match TNR Arabic metrics under Open substitutes.
    if (act.eq_ignore_ascii_case("DejaVu Sans") || act.eq_ignore_ascii_case("Noto Sans Arabic"))
        && !crate::metrics::has_exact_font(req)
    {
        return Some(8);
    }
    None
}

#[inline]
pub(crate) fn is_arabic_block_char(c: char) -> bool {
    matches!(
        c as u32,
        0x0600..=0x06FF
            | 0x0750..=0x077F
            | 0x0870..=0x08FF
            | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFF
    )
}

#[inline]
pub(crate) fn is_hebrew_block_char(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x05FF | 0xFB1D..=0xFB4F)
}

#[inline]
pub(crate) fn is_rtl_block_char(c: char) -> bool {
    is_arabic_block_char(c) || is_hebrew_block_char(c)
}

#[inline]
fn is_bidi_ignorable(c: char) -> bool {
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

#[inline]
fn is_rtl_combining_mark(c: char) -> bool {
    is_rtl_block_char(c) && bidi_class(c) == BidiClass::NSM
}

#[inline]
fn bidi_mirror(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        ')' => Some('('),
        '[' => Some(']'),
        ']' => Some('['),
        '{' => Some('}'),
        '}' => Some('{'),
        '<' => Some('>'),
        '>' => Some('<'),
        '«' => Some('»'),
        '»' => Some('«'),
        '‹' => Some('›'),
        '›' => Some('‹'),
        _ => None,
    }
}

fn joining_forms(cp: u16) -> Option<&'static [u16]> {
    let index = FORMS.binary_search_by_key(&cp, |entry| entry.0).ok()?;
    Some(FORMS[index].1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JoinKind {
    NonJoining,
    Right,
    Dual,
    JoinCausing,
    Transparent,
}

fn arabic_join_kind(c: char) -> JoinKind {
    if c == '\u{0640}' || c == '\u{200D}' {
        return JoinKind::JoinCausing;
    }
    if c == '\u{200C}' {
        return JoinKind::NonJoining;
    }
    if bidi_class(c) == BidiClass::NSM || matches!(c, '\u{0610}'..='\u{061A}' | '\u{064B}'..='\u{065F}' | '\u{0670}' | '\u{06D6}'..='\u{06ED}') {
        return JoinKind::Transparent;
    }
    let Ok(cp) = u16::try_from(u32::from(c)) else {
        return JoinKind::NonJoining;
    };
    if let Some(forms) = joining_forms(cp) {
        return match forms.len() {
            4 => JoinKind::Dual,
            2 => JoinKind::Right,
            _ => JoinKind::NonJoining,
        };
    }
    // Extended Arabic/Persian/Urdu dual- and right-joining letters per Unicode ArabicShaping.txt.
    match cp {
        0x0620
        | 0x0626
        | 0x0628
        | 0x062A..=0x062E
        | 0x0633..=0x063F
        | 0x0641..=0x0647
        | 0x0649..=0x064A
        | 0x066E..=0x066F
        | 0x0678..=0x0687
        | 0x069A..=0x06BF
        | 0x06C1..=0x06C2
        | 0x06CC
        | 0x06CE
        | 0x06D0..=0x06D1
        | 0x06FA..=0x06FC
        | 0x06FF
        | 0x0750..=0x0758
        | 0x075C..=0x076A
        | 0x076D..=0x0770
        | 0x0772
        | 0x0775..=0x0777
        | 0x077A..=0x077F
        | 0x08A0..=0x08A9
        | 0x08AF..=0x08B0
        | 0x08B3..=0x08B8
        | 0x08BA..=0x08C7 => JoinKind::Dual,
        0x0622..=0x0625
        | 0x0627
        | 0x0629
        | 0x062F..=0x0632
        | 0x0648
        | 0x0671..=0x0673
        | 0x0675..=0x0677
        | 0x0688..=0x0699
        | 0x06C0
        | 0x06C3..=0x06CB
        | 0x06CD
        | 0x06CF
        | 0x06D2..=0x06D3
        | 0x06D5
        | 0x06EE..=0x06EF
        | 0x0759..=0x075B
        | 0x076B..=0x076C
        | 0x0771
        | 0x0773..=0x0774
        | 0x0778..=0x0779
        | 0x08AA..=0x08AC
        | 0x08AE
        | 0x08B1..=0x08B2
        | 0x08B9 => JoinKind::Right,
        _ => JoinKind::NonJoining,
    }
}

#[inline]
fn joins_left(j: JoinKind) -> bool {
    matches!(j, JoinKind::Dual | JoinKind::JoinCausing)
}

#[inline]
fn joins_right(j: JoinKind) -> bool {
    matches!(j, JoinKind::Dual | JoinKind::Right | JoinKind::JoinCausing)
}

fn contextual_form(text: &str, range: Range<usize>, c: char) -> Option<(u16, u16, usize)> {
    // Arabic Letter Alef Wasla (U+0671) shares isolated/final advance widths with Alef (U+0627).
    let canon_c = if c == '\u{0671}' { '\u{0627}' } else { c };
    let cp = u16::try_from(u32::from(canon_c)).ok()?;
    let forms = joining_forms(cp)?;
    let visible = |ch: &char| arabic_join_kind(*ch) != JoinKind::Transparent;
    if text[range.start + c.len_utf8()..range.end]
        .chars()
        .any(|ch| visible(&ch) && !is_bidi_ignorable(ch))
    {
        return None;
    }
    let prev = text[..range.start]
        .chars()
        .rev()
        .find(visible)
        .map(arabic_join_kind);
    let next = text[range.end..]
        .chars()
        .find(visible)
        .map(arabic_join_kind);
    let jp = joins_right(arabic_join_kind(c)) && prev.is_some_and(joins_left);
    let jn = joins_left(arabic_join_kind(c)) && next.is_some_and(joins_right);
    let index = usize::from(jp) + 2 * usize::from(jn);
    Some((cp, *forms.get(index)?, index))
}

fn times_lam_lam_heh_scale(
    text: &str,
    range: Range<usize>,
    scalar: u16,
    bold: bool,
) -> Option<f64> {
    let (backward, forward) = match scalar {
        0xFEDF => ("", "له"),
        0xFEE0 => ("ل", "ه"),
        0xFEEA => ("لل", ""),
        _ => return None,
    };
    let visible = |ch: &char| arabic_join_kind(*ch) != JoinKind::Transparent;
    let mut before = text[..range.start].chars().rev().filter(visible);
    let mut after = text[range.end..].chars().filter(visible);
    if !before.by_ref().take(backward.chars().count()).eq(backward.chars())
        || !after.by_ref().take(forward.chars().count()).eq(forward.chars())
        || before.next().map(arabic_join_kind).is_some_and(joins_left)
        || after.next().map(arabic_join_kind).is_some_and(joins_right)
    {
        return None;
    }
    let separate =
        width_em(8, bold, 0xFEDF)? + width_em(8, bold, 0xFEE0)? + width_em(8, bold, 0xFEEA)?;
    let ligature = (if bold { 1440.0 } else { 1271.0 }) / 2048.0;
    (separate > 0.0).then(|| ligature / separate)
}

fn contextual_advance_em(
    profile: usize,
    bold: bool,
    text: &str,
    range: Range<usize>,
    c: char,
) -> Option<f64> {
    let (cp, scalar, index) = contextual_form(text, range.clone(), c)?;
    let adv = width_em(profile, bold, scalar)
        .or_else(|| (index == 0).then(|| width_em(profile, bold, cp)).flatten())
        .or_else(|| {
            matches!(profile, 0 | 1)
                .then(|| {
                    width_em(8, bold, scalar)
                        .or_else(|| (index == 0).then(|| width_em(8, bold, cp)).flatten())
                })
                .flatten()
        })?;
    if profile == 1
        && scalar == 0xFEDB
        && text[..range.start]
            .chars()
            .rev()
            .find(|&ch| !is_bidi_ignorable(ch))
            .is_some_and(|ch| matches!(ch, ' ' | '\u{00A0}'))
    {
        return Some(adv - 300.0 / 2048.0);
    }
    if profile == 8 {
        if let Some(scale) = times_lam_lam_heh_scale(text, range, scalar, bold) {
            return Some(adv * scale);
        }
    }
    Some(adv)
}

fn naskh_missing_glyph_advance_em(profile: Option<usize>) -> Option<f64> {
    match profile {
        Some(8) => Some(1593.0 / 2048.0),
        Some(9) => Some(1536.0 / 2048.0),
        _ => None,
    }
}

fn lam_alef_scalar(before_lam: &str, alef: char) -> Option<u16> {
    let isolated = match alef {
        '\u{0622}' => 0xFEF5,
        '\u{0623}' => 0xFEF7,
        '\u{0625}' => 0xFEF9,
        '\u{0627}' | '\u{0671}' => 0xFEFB,
        _ => return None,
    };
    let preceding = before_lam
        .chars()
        .rev()
        .map(arabic_join_kind)
        .find(|ty| *ty != JoinKind::Transparent);
    let joined = preceding.is_some_and(joins_left);
    Some(isolated + u16::from(joined))
}

fn form_scalar(ttf: &Face<'_>, glyph: GlyphId, first: u16, count: u16) -> Option<u16> {
    (first..first + count).find(|&cp| {
        char::from_u32(u32::from(cp)).and_then(|ch| ttf.glyph_index(ch)) == Some(glyph)
    })
}

/// Shapes isolated/final/initial/medial Arabic forms once per `(font_ptr, face_index, char)`
/// so modern faces that decompose dotted letters into a skeleton + mark can still be matched.
fn shaped_forms_cached(
    cache_key: (usize, u32),
    rb_face: &rustybuzz::Face<'_>,
    c: char,
    count: u8,
) -> [Option<GlyphId>; 4] {
    static CACHE: OnceLock<Mutex<HashMap<(usize, u32, char), [Option<GlyphId>; 4]>>> =
        OnceLock::new();
    let map = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (cache_key.0, cache_key.1, c);
    if let Ok(guard) = map.lock() {
        if let Some(&hit) = guard.get(&key) {
            return hit;
        }
    }

    let mut ids = [None; 4];
    for form in 0..usize::from(count.min(4)) {
        let mut text = String::with_capacity(8);
        if form == 1 || form == 3 {
            text.push('\u{200D}');
        }
        text.push(c);
        if form >= 2 {
            text.push('\u{200D}');
        }
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(&text);
        buf.set_direction(rustybuzz::Direction::RightToLeft);
        buf.set_script(rustybuzz::script::ARABIC);
        buf.set_flags(rustybuzz::BufferFlags::REMOVE_DEFAULT_IGNORABLES);
        let shaped = rustybuzz::shape(rb_face, &[], buf);
        let mut advancing = shaped
            .glyph_infos()
            .iter()
            .zip(shaped.glyph_positions())
            .filter(|(info, pos)| info.glyph_id != 0 && pos.x_advance > 0);
        if let Some((info, _)) = advancing.next() {
            if advancing.next().is_none() {
                ids[form] = Some(GlyphId(info.glyph_id as u16));
            }
        }
    }

    if let Ok(mut guard) = map.lock() {
        if guard.len() < 8192 {
            guard.insert(key, ids);
        }
    }
    ids
}

/// Some substitute faces shape lam-alef as two advancing glyphs with separate clusters.
/// Match their combined advance when the face confirms that the pair matches its presentation form.
pub(crate) fn decomposed_lam_alef(
    profile: usize,
    face: &Face<'_>,
    bold: bool,
    before_lam: &str,
    alef: char,
    lam_glyph: GlyphId,
    alef_glyph: GlyphId,
) -> Option<(f64, f64)> {
    if (4..8).contains(&profile) {
        return None;
    }
    let scalar = lam_alef_scalar(before_lam, alef)?;
    let presentation = face.glyph_index(char::from_u32(u32::from(scalar))?)?;
    let total = u32::from(face.glyph_hor_advance(presentation)?);
    let lam = u32::from(face.glyph_hor_advance(lam_glyph)?);
    let alef_adv = u32::from(face.glyph_hor_advance(alef_glyph)?);
    if lam == 0 || alef_adv == 0 || (lam + alef_adv).abs_diff(total) > 1 {
        return None;
    }
    let upem = f64::from(face.units_per_em().max(1));
    let alef_em = f64::from(alef_adv) / upem;
    let target_total = width_em(profile, bold, scalar)
        .or_else(|| matches!(profile, 0 | 1).then(|| width_em(8, bold, scalar)).flatten())?;
    let lam_em = target_total - alef_em;
    (lam_em > 0.0).then_some((lam_em, alef_em))
}

fn arabic_kern_slot(profile: usize, bold: bool) -> Option<usize> {
    match profile {
        0 => Some(usize::from(bold)),
        1 => Some(2 + usize::from(bold)),
        2 => Some(4),
        3 => Some(5 + usize::from(bold)),
        _ => None,
    }
}

#[inline]
fn normalize_arabic_kern_form(form: u16) -> u16 {
    match form {
        // Peh (U+067E) -> Beh
        0xFB56 => 0xFE8F,
        0xFB57 => 0xFE90,
        0xFB58 => 0xFE91,
        0xFB59 => 0xFE92,
        // Tcheh (U+0686) -> Jeem
        0xFB7A => 0xFE9D,
        0xFB7B => 0xFE9E,
        0xFB7C => 0xFE9F,
        0xFB7D => 0xFEA0,
        // Jeh (U+0698) -> Zain
        0xFB8A => 0xFEAF,
        0xFB8B => 0xFEB0,
        // Keheh (U+06A9) / Gaf (U+06AF) -> Kaf
        0xFB8E | 0xFB92 => 0xFED9,
        0xFB8F | 0xFB93 => 0xFEDA,
        0xFB90 | 0xFB94 => 0xFEDB,
        0xFB91 | 0xFB95 => 0xFEDC,
        // Farsi Yeh (U+06CC) -> Arabic Yeh
        0xFBFC => 0xFEF1,
        0xFBFD => 0xFEF2,
        0xFBFE => 0xFEF3,
        0xFBFF => 0xFEF4,
        // Yeh with Hamza (initial/medial) -> Beh skeleton
        0xFE8B => 0xFE91,
        0xFE8C => 0xFE92,
        _ => form,
    }
}

fn lookup_arabic_kern_table(slot: usize, first: u16, second: u16) -> Option<i16> {
    let (start, mut len) = ARABIC_KERN_RANGES[slot];
    let target = (first, second);
    let mut low = start;
    while len != 0 {
        let half = len / 2;
        let idx = low + half;
        let b = &ARABIC_KERN_BYTES[idx * 6..][..6];
        let key = (
            u16::from_le_bytes([b[0], b[1]]),
            u16::from_le_bytes([b[2], b[3]]),
        );
        match key.cmp(&target) {
            std::cmp::Ordering::Equal => {
                return Some(i16::from_le_bytes([b[4], b[5]]));
            }
            std::cmp::Ordering::Greater => len = half,
            std::cmp::Ordering::Less => {
                low = idx + 1;
                len -= half + 1;
            }
        }
    }
    None
}

fn arabic_kern_pair(profile: usize, bold: bool, first: u16, second: u16) -> Option<f64> {
    let slot = arabic_kern_slot(profile, bold)?;
    if let Some(delta) = lookup_arabic_kern_table(slot, first, second) {
        return Some(f64::from(delta) / 2048.0);
    }
    let norm = |f: u16| {
        if profile == 1 && matches!(f, 0xFE8B | 0xFE8C) {
            f
        } else {
            normalize_arabic_kern_form(f)
        }
    };
    let nf = norm(first);
    let ns = norm(second);
    if nf != first || ns != second {
        if let Some(delta) = lookup_arabic_kern_table(slot, nf, ns) {
            return Some(f64::from(delta) / 2048.0);
        }
    }
    None
}

fn arabic_trigram_ligature_delta(
    profile: usize,
    bold: bool,
    before_first: &str,
    a_scalar: u16,
    b_scalar: u16,
) -> Option<f64> {
    let prev = before_first
        .chars()
        .rev()
        .find(|&ch| !is_bidi_ignorable(ch) && arabic_join_kind(ch) != JoinKind::Transparent)?;
    let nb = normalize_arabic_kern_form(b_scalar);
    if profile == 1 {
        if prev == '\u{0644}' && a_scalar == 0xFEE4 && matches!(nb, 0xFEA0 | 0xFEA4) {
            let before_lam = before_first
                .char_indices()
                .rev()
                .find(|&(_, ch)| {
                    !is_bidi_ignorable(ch) && arabic_join_kind(ch) != JoinKind::Transparent
                })
                .map(|(idx, _)| &before_first[..idx])
                .unwrap_or("");
            let prev_before_lam = before_lam
                .chars()
                .rev()
                .find(|&ch| {
                    !is_bidi_ignorable(ch) && arabic_join_kind(ch) != JoinKind::Transparent
                })
                .map(arabic_join_kind);
            let lam_joined_prev = prev_before_lam.is_some_and(joins_left);
            if !lam_joined_prev {
                let d: i16 = if bold { -748 } else { -643 };
                return Some(f64::from(d) / 2048.0);
            }
        }
        if prev == '\u{0644}' && a_scalar == 0xFEE0 && b_scalar == 0xFEEA {
            let d: i16 = if bold { -316 } else { -229 };
            return Some(f64::from(d) / 2048.0);
        }
    }
    None
}

enum ArabicClusterForm {
    Letter {
        c: char,
        cp: u16,
        scalar: u16,
        index: usize,
    },
    LamAlef {
        scalar: u16,
    },
}

/// Computes contextual Arabic pair kerning and 2/3-glyph GSUB ligature advance delta (in em)
/// for MS calligraphic Arabic profiles (`Simplified Arabic`, `Traditional Arabic`,
/// `Arabic Typesetting`, `Sakkal Majalla`) rendered through Open substitutes.
#[allow(clippy::too_many_arguments)]
pub(crate) fn arabic_kern_advance_em(
    profile: usize,
    face: &Face<'_>,
    rb_face: &rustybuzz::Face<'_>,
    cache_key: (usize, u32),
    bold: bool,
    text: &str,
    first: usize,
    second: usize,
    end: usize,
    first_glyph: GlyphId,
    second_glyph: GlyphId,
) -> Option<f64> {
    let is_ignorable_or_mark =
        |ch: char| is_bidi_ignorable(ch) || arabic_join_kind(ch) == JoinKind::Transparent;
    let parse_cluster = |range: Range<usize>| -> Option<ArabicClusterForm> {
        let slice = text.get(range.clone())?;
        let mut vis = slice
            .char_indices()
            .filter(|&(_, ch)| !is_ignorable_or_mark(ch));
        let (off1, c1) = vis.next()?;
        if !is_arabic_block_char(c1) {
            return None;
        }
        if let Some((_, c2)) = vis.next() {
            if c1 == '\u{0644}'
                && matches!(c2, '\u{0622}' | '\u{0623}' | '\u{0625}' | '\u{0627}' | '\u{0671}')
                && vis.next().is_none()
            {
                let scalar = lam_alef_scalar(&text[..range.start + off1], c2)?;
                return Some(ArabicClusterForm::LamAlef { scalar });
            }
            return None;
        }
        let (cp, scalar, index) = contextual_form(text, (range.start + off1)..range.end, c1)?;
        Some(ArabicClusterForm::Letter {
            c: c1,
            cp,
            scalar,
            index,
        })
    };
    let a = parse_cluster(first..second)?;
    let b = parse_cluster(second..end)?;
    let a_scalar = match a {
        ArabicClusterForm::Letter { scalar, .. } | ArabicClusterForm::LamAlef { scalar } => scalar,
    };
    let b_scalar = match b {
        ArabicClusterForm::Letter { scalar, .. } | ArabicClusterForm::LamAlef { scalar } => scalar,
    };
    // In Traditional Arabic, vocalized initial Lam (U+FEDF + harakat) suppresses the
    // vertical Lam+Meem/Jeem/Hah/Khah GSUB ligature.
    if profile == 1
        && a_scalar == 0xFEDF
        && text
            .get(first..second)
            .is_some_and(|s| s.chars().any(is_rtl_combining_mark))
    {
        return None;
    }
    let delta = arabic_kern_pair(profile, bold, a_scalar, b_scalar).or_else(|| {
        arabic_trigram_ligature_delta(profile, bold, &text[..first], a_scalar, b_scalar)
    })?;
    let confirms = |form: &ArabicClusterForm, glyph: GlyphId| match *form {
        ArabicClusterForm::Letter {
            c,
            cp,
            scalar,
            index,
        } => {
            char::from_u32(u32::from(scalar)).and_then(|ch| face.glyph_index(ch)) == Some(glyph)
                || joining_forms(cp).is_some_and(|forms| {
                    shaped_forms_cached(cache_key, rb_face, c, forms.len() as u8)[index]
                        == Some(glyph)
                })
        }
        ArabicClusterForm::LamAlef { scalar } => {
            char::from_u32(u32::from(scalar)).and_then(|ch| face.glyph_index(ch)) == Some(glyph)
        }
    };
    (confirms(&a, first_glyph) && confirms(&b, second_glyph)).then_some(delta)
}

#[allow(clippy::too_many_arguments)]
/// Computes the target MS Word advance (in em) for an RTL cluster shaped with an open substitute.
pub(crate) fn cluster_advance_em(
    profile: usize,
    bold: bool,
    actual_family: &str,
    face: &Face<'_>,
    rb_face: &rustybuzz::Face<'_>,
    cache_key: (usize, u32),
    text: &str,
    cluster: Range<usize>,
    primary_gid: u32,
) -> Option<f64> {
    let source = text.get(cluster.clone())?;
    let (rel_off, c) = match source
        .char_indices()
        .find(|&(_, ch)| !is_bidi_ignorable(ch))
    {
        Some(pair) => pair,
        None => return Some(0.0),
    };
    let char_range = (cluster.start + rel_off)..cluster.end;
    if profile == 8 && matches!(c, '\u{06E5}' | '\u{06E6}') {
        return Some(0.0);
    }
    if matches!(
        actual_family,
        "Noto Sans Arabic"
            | "DejaVu Sans"
            | "DejaVu OpenTradArabic"
            | "DejaVu OpenSimpArabic"
            | "DejaVu OpenArabTypeset"
            | "DejaVu OpenSakkalMajalla"
    ) {
        if matches!(c, '\u{FD3E}' | '\u{FD3F}') {
            return Some(653.0 / 2048.0);
        }
        if matches!(c, '\u{FD5E}' | '\u{FD5F}') {
            return naskh_missing_glyph_advance_em(Some(profile)).or(Some(0.95));
        }
    }
    // Check Lam-Alef ligature cluster (2 base letters collapsed into one cluster).
    if c == '\u{0644}' {
        let mut vis = source
            .chars()
            .filter(|ch| !is_bidi_ignorable(*ch) && arabic_join_kind(*ch) != JoinKind::Transparent);
        if vis.next() == Some('\u{0644}') {
            if let Some(alef) = vis.next() {
                if vis.next().is_none() {
                    if let Some(lig) = lam_alef_scalar(&text[..char_range.start], alef) {
                        if let Some(v) = width_em(profile, bold, lig)
                            .or_else(|| matches!(profile, 0 | 1).then(|| width_em(8, bold, lig)).flatten())
                        {
                            return Some(v);
                        }
                    }
                }
            }
        }
    }
    if (profile < 4 || profile >= 8) && is_arabic_block_char(c) {
        if let Some(v) = contextual_advance_em(profile, bold, text, char_range.clone(), c) {
            return Some(v);
        }
    }
    if profile >= 8 && !is_rtl_block_char(c) {
        return None;
    }
    let cp = u16::try_from(u32::from(c)).ok()?;
    let glyph = GlyphId(u16::try_from(primary_gid).unwrap_or(0));
    if face.glyph_index(c) == Some(glyph)
        || bidi_mirror(c).and_then(|m| face.glyph_index(m)) == Some(glyph)
    {
        if let Some(v) = width_em(profile, bold, cp) {
            return Some(v);
        }
        if profile == 1 && is_arabic_block_char(c) {
            if let Some(v) = width_em(8, bold, cp) {
                return Some(v);
            }
        }
    }
    if c == '\u{0644}' {
        if let Some(lig) = form_scalar(face, glyph, 0xFEF5, 8) {
            return width_em(profile, bold, lig);
        }
    }
    let codes = joining_forms(cp)?;
    let form = codes
        .iter()
        .copied()
        .find(|&code| {
            char::from_u32(u32::from(code)).and_then(|ch| face.glyph_index(ch)) == Some(glyph)
        })
        .or_else(|| {
            let forms = shaped_forms_cached(cache_key, rb_face, c, codes.len() as u8);
            let index = forms.iter().position(|id| *id == Some(glyph))?;
            codes.get(index).copied()
        })?;
    width_em(profile, bold, form).or_else(|| {
        let nominal = face.glyph_hor_advance(face.glyph_index(c)?)?;
        let contextual = face.glyph_hor_advance(glyph)?;
        if nominal == 0 {
            return None;
        }
        Some(width_em(profile, bold, cp)? * (f64::from(contextual) / f64::from(nominal)))
    })
}

/// Reference advance (in em) for missing RTL glyphs rendered via `.notdef`.
pub(crate) fn tofu_advance_em(
    prof: usize,
    bold: bool,
    text: &str,
    range: Range<usize>,
    c: char,
) -> Option<f64> {
    if is_rtl_combining_mark(c) {
        return Some(0.0);
    }
    if prof == 8 && matches!(c, '\u{06E5}' | '\u{06E6}') {
        return Some(0.0);
    }
    if matches!(c, '\u{FD3E}' | '\u{FD3F}') {
        return Some(653.0 / 2048.0);
    }
    if matches!(c, '\u{FD5E}' | '\u{FD5F}') {
        return naskh_missing_glyph_advance_em(Some(prof)).or(Some(0.85));
    }
    if !is_rtl_block_char(c) {
        return None;
    }
    if is_arabic_block_char(c) {
        if let Some(adv) = contextual_advance_em(prof, bold, text, range, c) {
            return Some(adv);
        }
        let canon = if c == '\u{0671}' { '\u{0627}' } else { c };
        let cp = u16::try_from(u32::from(canon)).ok()?;
        return width_em(prof, bold, cp).or_else(|| width_em(8, bold, cp));
    }
    let cp = u16::try_from(u32::from(c)).ok()?;
    width_em(prof, bold, cp).or_else(|| width_em(4, bold, cp))
}

/// Optical glyph size scale for open Arabic/Hebrew substitutes matching MS Word ink envelopes.
pub(crate) fn optical_scale(
    profile: Option<usize>,
    requested: &str,
    actual: &str,
    c: char,
    is_rtl_run: bool,
) -> f64 {
    if requested.trim().eq_ignore_ascii_case(actual.trim()) {
        return 1.0;
    }
    if actual.eq_ignore_ascii_case("Noto Sans Arabic") {
        if matches!(c, '\u{FD3E}' | '\u{FD3F}') {
            return 0.32;
        }
        if matches!(c, '\u{FD5E}' | '\u{FD5F}') {
            return if naskh_missing_glyph_advance_em(profile).is_some() {
                0.33
            } else {
                0.55
            };
        }
        return match profile {
            Some(0) => 0.76,
            Some(1) => 0.72,
            Some(2) => 0.68,
            Some(3) => 0.74,
            Some(8 | 9) | None => 0.76,
            _ => 1.0,
        };
    }
    if actual.eq_ignore_ascii_case("Liberation Serif") && profile == Some(4) && is_hebrew_block_char(c)
    {
        return 0.90;
    }
    let is_dejavu_arabic = matches!(
        actual,
        "DejaVu Sans"
            | "DejaVu OpenTradArabic"
            | "DejaVu OpenArabTypeset"
            | "DejaVu OpenSakkalMajalla"
    );
    if !is_dejavu_arabic {
        return 1.0;
    }
    let Some(prof) = profile else {
        return 1.0;
    };
    if !is_arabic_block_char(c) && !(matches!(prof, 0..=3) && (is_rtl_run || c.is_ascii_digit())) {
        return 1.0;
    }
    match prof {
        0 => 0.95,
        1 => 0.76,
        2 => 0.70,
        3 => 0.76,
        8 | 9 => 0.88,
        _ => 1.0,
    }
}

/// Vertical baseline shift (in em, positive = upward) aligning open Arabic substitutes
/// (`DejaVu Sans`, `Noto Sans Arabic`) to Windows MS Arabic baselines.
pub(crate) fn optical_y_shift_em(
    profile: Option<usize>,
    requested: &str,
    actual: &str,
    c: char,
    align_traditional_ink: bool,
) -> f64 {
    if requested.trim().eq_ignore_ascii_case(actual.trim()) {
        return 0.0;
    }
    let is_noto = actual.eq_ignore_ascii_case("Noto Sans Arabic");
    if !is_noto && !is_arabic_block_char(c) {
        return 0.0;
    }
    let is_open_arabic = is_noto
        || matches!(
            actual,
            "DejaVu Sans"
                | "DejaVu OpenTradArabic"
                | "DejaVu OpenSimpArabic"
                | "DejaVu OpenArabTypeset"
                | "DejaVu OpenSakkalMajalla"
        );
    if !is_open_arabic {
        return 0.0;
    }
    match profile {
        Some(1)
            if align_traditional_ink
                && is_arabic_block_char(c)
                && (c.is_alphabetic() || is_rtl_combining_mark(c)) =>
        {
            0.04
        }
        Some(3) if is_arabic_block_char(c) => -0.03,
        Some(8 | 9) => 0.13,
        _ => 0.0,
    }
}
