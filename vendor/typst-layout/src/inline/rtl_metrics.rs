//! Metric matching for shaped Arabic and Hebrew fallback runs.
use typst_library::layout::{Abs, Em};
use typst_library::text::{
    BottomEdge, BottomEdgeMetric, FontInstance, TopEdge, TopEdgeMetric,
};
use ttf_parser::{Face, GlyphId};
use icu_properties::{CodePointMapDataBorrowed, props::JoiningType};
use rustybuzz::{BufferFlags, Direction, UnicodeBuffer};
use unicode_bidi::{BidiClass, bidi_class};
use unicode_script::{Script, UnicodeScript};

const JOINING_TYPE: CodePointMapDataBorrowed<JoiningType> = CodePointMapDataBorrowed::new();

#[path = "rtl_face.rs"]
mod face;

include!("rtl_width_data.rs");
include!("rtl_simplified_kern.rs");

const FAMILIES: [&str; 10] = [
    "Simplified Arabic", "Traditional Arabic", "Arabic Typesetting", "Sakkal Majalla",
    "David", "FrankRuehl", "Miriam", "Narkisim", "Times New Roman", "Arial",
];

/// Character metrics are optional. Missing entries leave shaping untouched.
fn width(profile: usize, bold: bool, scalar: u16) -> Option<Em> {
    let styles = RANGES[profile];
    let (start, mut len) = styles[usize::from(bold)];
    if len == 0 && bold {
        return width(profile, false, scalar);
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
                return Some(Em::new(f64::from(units) / 4096.0));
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

pub(super) fn is_sans_arabic_parent(family: &str) -> bool {
    [
        "Aptos",
        "Aptos Display",
        "Aptos Narrow",
        "Calibri",
        "Calibri Light",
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

pub(super) fn profile(requested: &str, actual: &str) -> Option<usize> {
    if requested.eq_ignore_ascii_case(actual) {
        return None;
    }
    if let Some(pos) = FAMILIES.iter().position(|name| requested.eq_ignore_ascii_case(name)) {
        return Some(pos);
    }
    // Sans-serif Latin MS faces (e.g. Aptos, Calibri, Segoe UI) lack Arabic glyphs
    // and link to Arial on Windows; when Open substitutes fall back to DejaVu/Noto
    // for Arabic characters, match Arial's Arabic advance profile (slot 9).
    if is_sans_arabic_parent(requested) && !actual.eq_ignore_ascii_case("Arial") {
        return Some(9);
    }
    // Missing Nastaleeq Urdu faces without an explicit fontTable altName fall
    // back to Arial on Windows (preserve native Times New Roman when altName
    // explicitly maps them there).
    if requested.eq_ignore_ascii_case("Jameel Noori Nastaleeq")
        && !actual.eq_ignore_ascii_case("Arial")
        && !actual.eq_ignore_ascii_case("Times New Roman")
    {
        return Some(9);
    }
    None
}

#[inline]
fn is_rtl_block_char(c: char) -> bool {
    matches!(c.script(), Script::Arabic | Script::Hebrew)
        || matches!(
            c as u32,
            0x0590..=0x06FF | 0x0750..=0x077F | 0x0870..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF
        )
}

#[inline]
pub(super) fn is_arabic_block_char(c: char) -> bool {
    c.script() == Script::Arabic
        || matches!(
            c as u32,
            0x0600..=0x06FF | 0x0750..=0x077F | 0x0870..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF
        )
}

/// Optical glyph size scale for open Arabic substitutes whose native outlines
/// (and/or hhea vertical box) are substantially larger than the requested MS
/// Arabic face. The shaper compensates `x_advance` by `1 / scale`, keeping line
/// breaks, advances, and vertical line edges bit-identical while eliminating
/// inter-span horizontal/vertical glyph overlaps and oversized ink halos.
pub(super) fn optical_scale(
    profile: Option<usize>,
    requested: &str,
    actual: &str,
    c: char,
    is_rtl_run: bool,
) -> Option<f64> {
    if requested.eq_ignore_ascii_case(actual) {
        return None;
    }
    if actual == "Noto Sans Arabic" {
        if matches!(c, '\u{FD3E}' | '\u{FD3F}') {
            return Some(0.32);
        }
        if matches!(c, '\u{FD5E}' | '\u{FD5F}') {
            // The Noto outlines occupy more than two em. Fit them within the
            // advance of the glyph Word uses for these unmapped slots.
            return Some(if naskh_missing_glyph_advance(profile).is_some() { 0.33 } else { 0.55 });
        }
        return match profile {
            Some(0) => Some(0.76),
            Some(1) => Some(0.72),
            Some(2) => Some(0.68),
            Some(3) => Some(0.74),
            Some(8 | 9) | None => Some(0.76),
            _ => None,
        };
    }
    if actual == "Liberation Serif" && profile == Some(4) && c.script() == Script::Hebrew {
        return Some(0.90);
    }
    let is_dejavu_arabic = matches!(
        actual,
        "DejaVu Sans"
            | "DejaVu OpenTradArabic"
            | "DejaVu OpenArabTypeset"
            | "DejaVu OpenSakkalMajalla"
    );
    if !is_dejavu_arabic {
        return None;
    }
    let prof = profile?;
    // Apply optical scaling to calligraphic Arabic MS faces whose glyphs are
    // 1.3-1.8x narrower/shorter than DejaVu Sans (Traditional Arabic, Arabic
    // Typesetting, Sakkal Majalla), and gently scale Times New Roman / Arial
    // Arabic runs so DejaVu Sans matches MS Naskh Arabic ink height. Include
    // inline ASCII digits inside calligraphic RTL lines while leaving Latin
    // prose untouched.
    if !is_arabic_block_char(c) && !(matches!(prof, 0..=3) && (is_rtl_run || c.is_ascii_digit())) {
        return None;
    }
    match prof {
        0 => Some(0.95),
        1 => Some(0.76),
        2 => Some(0.70),
        3 => Some(0.76),
        8 | 9 => Some(0.88),
        _ => None,
    }
}

/// Vertical baseline shift (in em of the requested font size, positive = upward)
/// aligning open Arabic substitutes (DejaVu Sans / Noto Sans Arabic, whose Alef
/// sits on baseline `y=0`) to the authored MS Arabic face's raised Arabic
/// baseline (e.g. Arial / Times New Roman MS Naskh Arabic sits at `+0.13em`).
pub(super) fn optical_y_shift(
    profile: Option<usize>,
    requested: &str,
    actual: &str,
    c: char,
    align_traditional_ink: bool,
) -> Em {
    if requested.eq_ignore_ascii_case(actual) {
        return Em::zero();
    }
    let is_noto = actual == "Noto Sans Arabic";
    if !is_noto && !is_arabic_block_char(c) {
        return Em::zero();
    }
    let is_open_arabic = is_noto
        || matches!(
            actual,
            "DejaVu Sans"
                | "DejaVu OpenTradArabic"
                | "DejaVu OpenArabTypeset"
                | "DejaVu OpenSakkalMajalla"
        );
    if !is_open_arabic {
        return Em::zero();
    }
    match profile {
        Some(1)
            if align_traditional_ink
                && is_arabic_block_char(c)
                && (c.is_alphabetic() || is_rtl_combining_mark(c)) =>
        {
            // Align the substitute's scaled ink with Traditional Arabic.
            Em::new(0.04)
        }
        Some(3) if is_arabic_block_char(c) => Em::new(-0.03),
        Some(8 | 9) => Em::new(0.13),
        _ => Em::zero(),
    }
}

#[inline]
pub(super) fn is_rtl_combining_mark(c: char) -> bool {
    is_rtl_block_char(c) && bidi_class(c) == BidiClass::NSM
}

pub(super) fn is_times_arabic_annotation(c: char) -> bool {
    matches!(c, '\u{06e5}' | '\u{06e6}')
}

/// Advance of the native .notdef glyph for the Arabic Times New Roman and
/// Arial profiles. These faces do not encode the two legacy Quranic slots.
fn naskh_missing_glyph_advance(profile: Option<usize>) -> Option<Em> {
    match profile {
        Some(8) => Some(Em::new(1593.0 / 2048.0)),
        Some(9) => Some(Em::new(1536.0 / 2048.0)),
        _ => None,
    }
}

/// Reference advance for missing RTL glyphs rendered via `.notdef` (e.g. Urdu
/// letters or Quranic signs on minimal Open font sets without Noto Sans Arabic).
pub(super) fn tofu_advance(
    requested: &str,
    bold: bool,
    text: &str,
    range: std::ops::Range<usize>,
    c: char,
) -> Option<Em> {
    if is_rtl_combining_mark(c) {
        return Some(Em::zero());
    }
    if matches!(c, '\u{FD3E}' | '\u{FD3F}') {
        return Some(Em::new(653.0 / 2048.0));
    }
    if matches!(c, '\u{FD5E}' | '\u{FD5F}') {
        return naskh_missing_glyph_advance(profile(requested, "")).or(Some(Em::new(0.85)));
    }
    if !is_rtl_block_char(c) {
        return None;
    }
    let prof = profile(requested, "").unwrap_or_else(|| {
        if c.script() == Script::Hebrew {
            4
        } else {
            8
        }
    });
    if c.script() == Script::Arabic {
        if let Some(adv) = contextual_advance(prof, bold, text, range, c) {
            return Some(adv);
        }
        let cp = u16::try_from(u32::from(c)).ok()?;
        return width(prof, bold, cp).or_else(|| width(8, bold, cp));
    }
    let cp = u16::try_from(u32::from(c)).ok()?;
    width(prof, bold, cp).or_else(|| width(4, bold, cp))
}

/// Returns true if an RTL profile explicitly defines the advance of `c`.
pub(super) fn has_advance(requested: &str, actual: &str, bold: bool, c: char) -> bool {
    let Some(prof) = profile(requested, actual) else {
        return false;
    };
    if prof >= 8 && !is_rtl_block_char(c) {
        return false;
    }
    u16::try_from(u32::from(c)).ok().and_then(|cp| width(prof, bold, cp)).is_some()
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

fn form_scalar(ttf: &Face<'_>, glyph: GlyphId, first: u16, count: u16) -> Option<u16> {
    (first..first + count).find(|&cp| {
        char::from_u32(u32::from(cp)).and_then(|ch| ttf.glyph_index(ch)) == Some(glyph)
    })
}

fn joining_forms(cp: u16) -> Option<&'static [u16]> {
    let index = FORMS.binary_search_by_key(&cp, |entry| entry.0).ok()?;
    Some(FORMS[index].1)
}

/// Modern Arabic faces may decompose a dotted letter into an advancing
/// skeleton and separate marks. The presentation cmap then describes a
/// different glyph. Shape the isolated/final/initial/medial forms once per
/// substitute and letter to identify that skeleton without guessing by ID.
#[comemo::memoize]
fn shaped_forms(font: &FontInstance, c: char, count: u8) -> [Option<GlyphId>; 4] {
    let mut ids = [None; 4];
    for form in 0..usize::from(count.min(4)) {
        let mut text = String::new();
        if form == 1 || form == 3 { text.push('\u{200d}'); }
        text.push(c);
        if form >= 2 { text.push('\u{200d}'); }
        let mut buf = UnicodeBuffer::new();
        buf.push_str(&text);
        buf.set_direction(Direction::RightToLeft);
        buf.set_script(rustybuzz::script::ARABIC);
        buf.set_flags(BufferFlags::REMOVE_DEFAULT_IGNORABLES);
        let shaped = rustybuzz::shape(font.rusty(), &[], buf);
        let mut advancing = shaped.glyph_infos().iter().zip(shaped.glyph_positions())
            .filter(|(info, pos)| info.glyph_id != 0 && pos.x_advance > 0);
        if let Some((info, _)) = advancing.next() && advancing.next().is_none() {
            ids[form] = Some(GlyphId(info.glyph_id as u16));
        }
    }
    ids
}

/// Match the *shaped* glyph, including contextual joining forms and lam-alef,
/// against the substitute's cmap. An unencoded GSUB variant keeps its own
/// advance. Relative GPOS adjustments remain the responsibility of the shaper.
pub(super) fn advance(
    profile: usize, font: &FontInstance, bold: bool, text: &str,
    cluster: std::ops::Range<usize>, glyph: GlyphId,
) -> Option<Em> {
    let source = text.get(cluster.clone())?;
    let (rel_off, c) = match source
        .char_indices()
        .find(|&(_, ch)| !is_bidi_ignorable(ch))
    {
        Some(pair) => pair,
        // Pure BiDi format-control clusters (e.g. RLM U+200F, LRM U+200E, ZWNJ/ZWJ)
        // have zero layout advance; never apply nonzero hmtx entries from rtl_widths.bin
        // (such as David's 0.4058em or Arabic's 0.022em control glyphs).
        None => return Some(Em::zero()),
    };
    let char_range = (cluster.start + rel_off)..cluster.end;
    // The Times face classifies small waw and yeh as non-advancing marks in
    // shaping, although their nominal hmtx entries have a nonzero width.
    if profile == 8 && is_times_arabic_annotation(c) {
        return Some(Em::zero());
    }
    // Ornate Quranic parentheses (U+FD3E / U+FD3F) and legacy KFGQPC bracket
    // ligature slots (U+FD5E / U+FD5F) are overly wide (~2.22em) in Noto Sans
    // Arabic compared to Windows Times New Roman / Arial / Amiri fallback runs.
    if matches!(
        font.info().family.as_str(),
        "Noto Sans Arabic"
            | "DejaVu Sans"
            | "DejaVu OpenTradArabic"
            | "DejaVu OpenSimpArabic"
            | "DejaVu OpenArabTypeset"
            | "DejaVu OpenSakkalMajalla"
    ) {
        if matches!(c, '\u{FD3E}' | '\u{FD3F}') {
            return Some(Em::new(653.0 / 2048.0));
        }
        if matches!(c, '\u{FD5E}' | '\u{FD5F}') {
            return naskh_missing_glyph_advance(Some(profile)).or(Some(Em::new(0.95)));
        }
    }
    // The regular Arabic joining forms of the native Windows substitute
    // have the original advances. Its space and Latin metrics differ.
    if profile == 0 && c.is_alphabetic() && c.script() == Script::Arabic
        && font.info().family.eq_ignore_ascii_case("Times New Roman")
    {
        return font.ttf().glyph_hor_advance(glyph).map(|units| font.to_em(i32::from(units)));
    }
    if (profile < 4 || profile >= 8) && c.script() == Script::Arabic
        && let Some(value) = contextual_advance(profile, bold, text, char_range, c)
    {
        return Some(value);
    }
    if profile >= 8 && !is_rtl_block_char(c) {
        return None;
    }
    let cp = u16::try_from(u32::from(c)).ok()?;
    let ttf = font.ttf();
    if ttf.glyph_index(c) == Some(glyph)
        || bidi_mirror(c).and_then(|m| ttf.glyph_index(m)) == Some(glyph)
    {
        if let Some(value) = width(profile, bold, cp) {
            return Some(value);
        }
        // Windows falls back to Times New Roman for Urdu/extended Arabic letters
        // absent from Traditional Arabic (e.g. U+06BE, U+06C1, U+06C3, U+06D2, U+06D4).
        if profile == 1 && c.script() == Script::Arabic {
            if let Some(value) = width(8, bold, cp) {
                return Some(value);
            }
        }
    }
    if c == '\u{644}' {
        if let Some(lig) = form_scalar(ttf, glyph, 0xfef5, 8) {
            return width(profile, bold, lig);
        }
    }
    let codes = joining_forms(cp)?;
    let form = codes.iter().copied().find(|&code| {
        char::from_u32(u32::from(code)).and_then(|ch| ttf.glyph_index(ch)) == Some(glyph)
    }).or_else(|| {
        let forms = shaped_forms(font, c, codes.len() as u8);
        let index = forms.iter().position(|id| *id == Some(glyph))?;
        codes.get(index).copied()
    })?;
    width(profile, bold, form).or_else(|| {
        // If the target has no encoded presentation width, preserve the
        // substitute's contextual-to-nominal width ratio.
        let nominal = ttf.glyph_hor_advance(ttf.glyph_index(c)?)?;
        let contextual = ttf.glyph_hor_advance(glyph)?;
        if nominal == 0 { return None; }
        Some(width(profile, bold, cp)? * (f64::from(contextual) / f64::from(nominal)))
    })
}

/// Some fonts shape lam-alef as two advancing glyphs with separate
/// clusters. Match their combined advance only when the font itself
/// confirms that the pair represents its lam-alef presentation form.
pub(super) fn decomposed_lam_alef(
    profile: usize, font: &FontInstance, bold: bool, before_lam: &str, alef: char,
    lam_glyph: GlyphId, alef_glyph: GlyphId,
) -> Option<(Em, Em)> {
    if (4..8).contains(&profile) {
        return None;
    }
    let scalar = lam_alef_scalar(before_lam, alef)?;
    let face = font.ttf();
    let presentation = face.glyph_index(char::from_u32(u32::from(scalar))?)?;
    let total = u32::from(face.glyph_hor_advance(presentation)?);
    let lam = u32::from(face.glyph_hor_advance(lam_glyph)?);
    let alef = u32::from(face.glyph_hor_advance(alef_glyph)?);
    if lam == 0 || alef == 0 || (lam + alef).abs_diff(total) > 1 {
        return None;
    }
    let alef = font.to_em(alef as i32);
    let lam = width(profile, bold, scalar)? - alef;
    (lam > Em::zero()).then_some((lam, alef))
}

fn lam_alef_scalar(before_lam: &str, alef: char) -> Option<u16> {
    let isolated = match alef {
        '\u{0622}' => 0xfef5,
        '\u{0623}' => 0xfef7,
        '\u{0625}' => 0xfef9,
        '\u{0627}' => 0xfefb,
        _ => return None,
    };
    let preceding = before_lam.chars().rev().map(|ch| JOINING_TYPE.get(ch))
        .find(|ty| *ty != JoiningType::Transparent);
    let joined = matches!(preceding, Some(
        JoiningType::DualJoining | JoiningType::LeftJoining | JoiningType::JoinCausing
    ));
    Some(isolated + u16::from(joined))
}

/// A substitute may use the same glyph for two joining states or a separate
/// dot above a common skeleton. Use the source joining state when the cluster
/// contains exactly one letter and a target presentation metric exists.
fn contextual_advance(
    profile: usize, bold: bool, text: &str, range: std::ops::Range<usize>, c: char,
) -> Option<Em> {
    let (cp, scalar, index) = contextual_form(text, range.clone(), c)?;
    let adv = width(profile, bold, scalar)
        .or_else(|| (index == 0).then(|| width(profile, bold, cp)).flatten())
        // Simplified Arabic and Times New Roman share their encoded Arabic
        // joining-form advances in both regular and bold weights.
        // Traditional Arabic also falls back to Times New Roman on Windows for
        // extended Urdu/Persian letters it lacks (e.g. U+06BE, U+06C1, U+06D2).
        .or_else(|| {
            matches!(profile, 0 | 1)
                .then(|| width(8, bold, scalar).or_else(|| (index == 0).then(|| width(8, bold, cp)).flatten()))
                .flatten()
        })?;
    // Traditional Arabic GPOS shifts word-initial Kaf (U+FEDB) over a
    // preceding inter-word space by -300/2048 em in both regular and bold
    // weights, while keeping its nominal advance at line start or after quotes.
    if profile == 1
        && scalar == 0xFEDB
        && text[..range.start]
            .chars()
            .rev()
            .find(|&ch| !is_bidi_ignorable(ch))
            .is_some_and(|ch| matches!(ch, ' ' | '\u{00A0}'))
    {
        return Some(adv + Em::new(-300.0 / 2048.0));
    }
    if profile == 8
        && let Some(scale) = times_lam_lam_heh_scale(text, range, scalar, bold)
    {
        return Some(Em::new(adv.get() * scale));
    }
    Some(adv)
}

/// The Times Arabic GSUB composes initial lam, medial lam and final heh into
/// a narrower ligature. Divide its advance across the substitute's individual
/// joining forms, including when transparent marks separate the letters.
fn times_lam_lam_heh_scale(
    text: &str, range: std::ops::Range<usize>, scalar: u16, bold: bool,
) -> Option<f64> {
    let (backward, forward) = match scalar {
        0xfedf => ("", "له"),
        0xfee0 => ("ل", "ه"),
        0xfeea => ("لل", ""),
        _ => return None,
    };
    let visible = |&ch: &char| JOINING_TYPE.get(ch) != JoiningType::Transparent;
    let mut before = text[..range.start].chars().rev().filter(visible);
    let mut after = text[range.end..].chars().filter(visible);
    if !before.by_ref().take(backward.chars().count()).eq(backward.chars())
        || !after.by_ref().take(forward.chars().count()).eq(forward.chars())
        || before.next().map(|ch| JOINING_TYPE.get(ch)).is_some_and(|ty| {
            matches!(ty, JoiningType::DualJoining | JoiningType::LeftJoining | JoiningType::JoinCausing)
        })
        || after.next().map(|ch| JOINING_TYPE.get(ch)).is_some_and(|ty| {
            matches!(ty, JoiningType::DualJoining | JoiningType::RightJoining | JoiningType::JoinCausing)
        })
    {
        return None;
    }
    let separate = width(8, bold, 0xfedf)? + width(8, bold, 0xfee0)? + width(8, bold, 0xfeea)?;
    let ligature = (if bold { 1440.0 } else { 1271.0 }) / 2048.0;
    (separate > Em::zero()).then(|| ligature / separate.get())
}

fn contextual_form(
    text: &str, range: std::ops::Range<usize>, c: char,
) -> Option<(u16, u16, usize)> {
    let cp = u16::try_from(u32::from(c)).ok()?;
    let forms = joining_forms(cp)?;
    let visible = |ch: &char| JOINING_TYPE.get(*ch) != JoiningType::Transparent;
    if text[range.start+c.len_utf8()..range.end]
        .chars()
        .any(|ch| visible(&ch) && !is_bidi_ignorable(ch))
    {
        return None;
    }
    let prev = text[..range.start].chars().rev().find(visible).map(|ch| JOINING_TYPE.get(ch));
    let next = text[range.end..].chars().find(visible).map(|ch| JOINING_TYPE.get(ch));
    let left = |j| matches!(j, JoiningType::DualJoining | JoiningType::LeftJoining | JoiningType::JoinCausing);
    let right = |j| matches!(j, JoiningType::DualJoining | JoiningType::RightJoining | JoiningType::JoinCausing);
    let joins_prev = right(JOINING_TYPE.get(c)) && prev.is_some_and(left);
    let joins_next = left(JOINING_TYPE.get(c)) && next.is_some_and(right);
    let index = usize::from(joins_prev) + 2 * usize::from(joins_next);
    Some((cp, *forms.get(index)?, index))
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

/// Maps Persian/Urdu and Yeh-Hamza presentation forms to their geometrically
/// equivalent Arabic base forms for kerning/ligature lookup when an exact entry
/// is not present in `rtl_arabic_kern.bin`.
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

fn arabic_kern_pair(profile: usize, bold: bool, first: u16, second: u16) -> Option<Em> {
    let slot = arabic_kern_slot(profile, bold)?;
    if let Some(delta) = lookup_arabic_kern_table(slot, first, second) {
        return Some(Em::new(f64::from(delta) / 2048.0));
    }
    // In Traditional Arabic, initial/medial Yeh with Hamza (U+FE8B/U+FE8C)
    // carries a hamza above and does not form the vertical Beh+Meem/Heh/Yeh
    // GSUB ligatures encoded for Beh (U+FE91/U+FE92).
    let norm = |f: u16| {
        if profile == 1 && matches!(f, 0xFE8B | 0xFE8C) {
            f
        } else {
            normalize_arabic_kern_form(f)
        }
    };
    let nf = norm(first);
    let ns = norm(second);
    if (nf != first || ns != second)
        && let Some(delta) = lookup_arabic_kern_table(slot, nf, ns)
    {
        return Some(Em::new(f64::from(delta) / 2048.0));
    }
    None
}

/// Additional advance delta for Traditional Arabic / Simplified Arabic 3-glyph
/// GSUB ligatures (e.g. Lam+Meem+Jeem/Hah/Khah/Tcheh = -1230/-1287 total after
/// the -587/-539 Lam+Meem pair delta, and Lam+Lam+Heh = Allah -229/-316).
fn arabic_trigram_ligature_delta(
    profile: usize,
    bold: bool,
    before_first: &str,
    a_scalar: u16,
    b_scalar: u16,
) -> Option<Em> {
    let prev = before_first
        .chars()
        .rev()
        .find(|&ch| !is_bidi_ignorable(ch) && JOINING_TYPE.get(ch) != JoiningType::Transparent)?;
    let nb = normalize_arabic_kern_form(b_scalar);
    if profile == 1 {
        // Initial Lam (U+0644) + medial Meem (0xFEE4) + medial Jeem/Hah
        // chains Lam-Meem (-587/-539) into the 3-glyph ligature (-1230/-1287).
        // Medial Khah (0xFEA8) does NOT form a 3-glyph ligature in Traditional Arabic.
        if prev == '\u{0644}'
            && a_scalar == 0xFEE4
            && matches!(nb, 0xFEA0 | 0xFEA4)
        {
            // Verify Lam itself was initial (not joined to a preceding dual-joining letter).
            let before_lam = before_first
                .char_indices()
                .rev()
                .find(|&(_, ch)| !is_bidi_ignorable(ch) && JOINING_TYPE.get(ch) != JoiningType::Transparent)
                .map(|(idx, _)| &before_first[..idx])
                .unwrap_or("");
            let prev_before_lam = before_lam
                .chars()
                .rev()
                .find(|&ch| !is_bidi_ignorable(ch) && JOINING_TYPE.get(ch) != JoiningType::Transparent)
                .map(|ch| JOINING_TYPE.get(ch));
            let lam_joined_prev = prev_before_lam.is_some_and(|j| {
                matches!(j, JoiningType::DualJoining | JoiningType::LeftJoining | JoiningType::JoinCausing)
            });
            if !lam_joined_prev {
                let d: i16 = if bold { -748 } else { -643 };
                return Some(Em::new(f64::from(d) / 2048.0));
            }
        }
        // Initial Lam + medial Lam (0xFEE0) + final Heh (0xFEEA) ("Allah" ligature).
        if prev == '\u{0644}' && a_scalar == 0xFEE0 && b_scalar == 0xFEEA {
            let d: i16 = if bold { -316 } else { -229 };
            return Some(Em::new(f64::from(d) / 2048.0));
        }
    }
    None
}

#[cfg(test)]
fn simplified_kern_pair(bold: bool, first: u16, second: u16) -> Option<Em> {
    arabic_kern_pair(0, bold, first, second)
}

enum ArabicClusterForm {
    Letter { c: char, cp: u16, scalar: u16, index: usize },
    LamAlef { scalar: u16 },
}

pub(super) fn arabic_kern_advance(
    profile: usize, font: &FontInstance, bold: bool, text: &str, first: usize, second: usize,
    end: usize, first_glyph: GlyphId, second_glyph: GlyphId,
) -> Option<Em> {
    let is_ignorable_or_mark =
        |ch: char| is_bidi_ignorable(ch) || JOINING_TYPE.get(ch) == JoiningType::Transparent;
    let parse_cluster = |range: std::ops::Range<usize>| -> Option<ArabicClusterForm> {
        let slice = text.get(range.clone())?;
        let mut vis = slice
            .char_indices()
            .filter(|&(_, ch)| !is_ignorable_or_mark(ch));
        let (off1, c1) = vis.next()?;
        if c1.script() != Script::Arabic {
            return None;
        }
        if let Some((_, c2)) = vis.next() {
            if c1 == '\u{0644}'
                && matches!(c2, '\u{0622}' | '\u{0623}' | '\u{0625}' | '\u{0627}')
                && vis.next().is_none()
            {
                let scalar = lam_alef_scalar(&text[..range.start + off1], c2)?;
                return Some(ArabicClusterForm::LamAlef { scalar });
            }
            return None;
        }
        let (cp, scalar, index) = contextual_form(text, (range.start + off1)..range.end, c1)?;
        Some(ArabicClusterForm::Letter { c: c1, cp, scalar, index })
    };
    let a = parse_cluster(first..second)?;
    let b = parse_cluster(second..end)?;
    let a_scalar = match a {
        ArabicClusterForm::Letter { scalar, .. } | ArabicClusterForm::LamAlef { scalar } => scalar,
    };
    let b_scalar = match b {
        ArabicClusterForm::Letter { scalar, .. } | ArabicClusterForm::LamAlef { scalar } => scalar,
    };
    // In Traditional Arabic, initial Lam (U+FEDF) followed by a vocalization mark
    // (harakat such as kasra/sukun in لِ+مِ or لْ+مُ) does not form the vertical
    // Lam+Meem/Jeem/Hah/Khah GSUB ligature that subtracts ~0.29em in unvocalized runs.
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
        ArabicClusterForm::Letter { c, cp, scalar, index } => {
            char::from_u32(u32::from(scalar)).and_then(|ch| font.ttf().glyph_index(ch)) == Some(glyph)
                || joining_forms(cp).is_some_and(|forms| {
                    shaped_forms(font, c, forms.len() as u8)[index] == Some(glyph)
                })
        }
        ArabicClusterForm::LamAlef { scalar } => {
            char::from_u32(u32::from(scalar)).and_then(|ch| font.ttf().glyph_index(ch)) == Some(glyph)
        }
    };
    (confirms(&a, first_glyph) && confirms(&b, second_glyph)).then_some(delta)
}

/// Keep arbitrary length, bounds and cap-height edges set by the caller.
pub(super) fn edges(
    requested: &str, actual: &str, bold: bool, italic: bool, c: Option<char>,
    top: TopEdge, bottom: BottomEdge, size: Abs,
) -> Option<(Abs, Abs)> {
    if requested.eq_ignore_ascii_case(actual) || !matches!(
        (top, bottom),
        (TopEdge::Metric(TopEdgeMetric::Ascender), BottomEdge::Metric(BottomEdgeMetric::Descender))
    ) {
        return None;
    }
    let (a, d) = if let Some(pair) = face::line_metrics(requested, bold) {
        pair
    } else {
        let ch = c?;
        let is_noto_arabic = actual.eq_ignore_ascii_case("Noto Sans Arabic");
        let is_tnr_arabic_parent = requested.eq_ignore_ascii_case("Times New Roman");
        let is_known_latin = is_tnr_arabic_parent
            || requested.eq_ignore_ascii_case("Arial")
            || requested.eq_ignore_ascii_case("Jameel Noori Nastaleeq")
            || is_sans_arabic_parent(requested);
        if !is_known_latin && !is_noto_arabic {
            return None;
        }
        let is_rtl_fallback_face = matches!(
            actual,
            "Noto Sans Arabic"
                | "Noto Naskh Arabic"
                | "Amiri"
                | "Noto Sans Hebrew"
                | "Noto Serif Hebrew"
                | "DejaVu Sans"
                | "DejaVu OpenTradArabic"
                | "DejaVu OpenSimpArabic"
                | "DejaVu OpenArabTypeset"
                | "DejaVu OpenSakkalMajalla"
        );
        if !is_known_latin && is_noto_arabic {
            // Clamp Noto Sans Arabic's tall 2.11em hhea line box when an unprofiled
            // face falls back to Noto Sans Arabic on Open profiles.
            if !(is_rtl_block_char(ch) || ch.is_whitespace() || ch.is_ascii()) {
                return None;
            }
            let m = super::metric_match::lookup_vertical_metrics(requested, bold, italic)
                .or_else(|| {
                    super::metric_match::lookup_vertical_metrics("Times New Roman", bold, italic)
                })?;
            return Some((Em::new(m.ascent_ratio).at(size), Em::new(m.descent_ratio).at(size)));
        }
        let family = profile(requested, actual)?;
        let covered = if is_rtl_block_char(ch) {
            is_rtl_fallback_face
                || (is_tnr_arabic_parent && actual.is_empty())
                || is_rtl_combining_mark(ch)
                || u16::try_from(u32::from(ch))
                    .ok()
                    .and_then(|cp| width(family, bold, cp))
                    .is_some()
        } else {
            // Spaces or ASCII punctuation shaped inside a variable Arabic/Hebrew
            // fallback run (e.g. ' ' in Noto Sans Arabic with a 2.11em box) must
            // preserve the requested Times New Roman / Arial vertical line box.
            is_rtl_fallback_face && (ch.is_whitespace() || ch.is_ascii())
        };
        if !covered {
            return None;
        }
        let lookup_family = if requested.eq_ignore_ascii_case("Jameel Noori Nastaleeq") {
            "Arial"
        } else {
            requested
        };
        let m = super::metric_match::lookup_vertical_metrics(lookup_family, bold, italic)?;
        (m.ascent_ratio, m.descent_ratio)
    };
    Some((Em::new(a).at(size), Em::new(d).at(size)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joining_forms_and_bold_metrics_are_face_specific() {
        let family = profile("Traditional Arabic", "DejaVu Sans").unwrap();
        assert!(profile("Simplified Arabic", "simplified arabic").is_none());
        let initial = width(family, false, 0xfeb3).unwrap();
        let final_form = width(family, false, 0xfeb2).unwrap();
        assert_ne!(initial, final_form);
        assert!(width(family, false, 0x4e00).is_none());
        let reg = face::line_metrics("Traditional Arabic", false).unwrap();
        let bold = face::line_metrics("traditional arabic", true).unwrap();
        assert!(bold.0 > reg.0 && bold.1 > reg.1);
    }

    #[test]
    fn simplified_arabic_preserves_its_own_space_on_a_native_substitute() {
        assert_eq!(profile("simplified Arabic", "Times New Roman"), Some(0));
        assert_eq!(width(0, false, 0x20), Some(Em::new(1300.0 / 4096.0)));
        assert_eq!(profile("Simplified Arabic", "Noto Sans Arabic"), Some(0));
        assert_eq!(profile("Traditional Arabic", "Times New Roman"), Some(1));
        assert_eq!(profile("Times New Roman", "Noto Sans Arabic"), Some(8));
    }

    #[test]
    fn source_joining_selects_the_advance_independent_of_substitute_glyph_ids() {
        let word = "ساس";
        let target = profile("Traditional Arabic", "Noto Sans Arabic").unwrap();
        assert_eq!(contextual_advance(target, false, word, 0..2, 'س'), width(target, false, 0xfeb3));
        assert_eq!(contextual_advance(target, false, word, 2..4, 'ا'), width(target, false, 0xfe8e));
        assert_eq!(contextual_advance(target, false, "س\u{200c}ب", 0..2, 'س'), width(target, false, 0x0633));
        assert_eq!(contextual_advance(target, false, "لا", 0..4, 'ل'), None);
        assert_eq!(joining_forms(0x0649), Some(&[0xfeef, 0xfef0, 0xfbe8, 0xfbe9][..]));
        let simple = profile("Simplified Arabic", "DejaVu Sans").unwrap();
        assert_eq!(contextual_advance(simple, false, "على", 4..6, 'ى'), width(simple, false, 0xfef0));
    }

    #[test]
    fn times_arabic_ligature_width_is_preserved_across_fallback_clusters() {
        let text = "ٱللَّهِ";
        let first = text.find('ل').unwrap();
        let second = text.rfind('ل').unwrap();
        let last = text.find('ه').unwrap();
        for (bold, target) in [(false, 1271.0), (true, 1440.0)] {
            let spans = [(first..second, 'ل'), (second..last, 'ل'), (last..text.len(), 'ه')];
            let advance: f64 = spans.into_iter().map(|(span, letter)| {
                contextual_advance(8, bold, text, span, letter).unwrap().get()
            }).sum();
            assert!((advance - target / 2048.0).abs() < 1e-12);
        }
        assert_eq!(times_lam_lam_heh_scale("للهم", 0..2, 0xfedf, false), None);
        assert_eq!(times_lam_lam_heh_scale("لله", 2..4, 0xfedf, false), None);
    }

    #[test]
    fn simplified_kerning_uses_authored_joining_forms() {
        let text = "ريب";
        let (_, first, _) = contextual_form(text, 0..2, 'ر').unwrap();
        let (_, second, _) = contextual_form(text, 2..4, 'ي').unwrap();
        let tight = Em::new(-345.0 / 2048.0);
        assert_eq!(simplified_kern_pair(false, first, second), Some(tight));
        let (_, isolated, _) = contextual_form("ري", 2..4, 'ي').unwrap();
        assert_eq!(simplified_kern_pair(false, first, isolated), Some(Em::new(-462.0 / 2048.0)));
        assert_eq!(simplified_kern_pair(false, second, first), None);
        assert_ne!(simplified_kern_pair(true, first, second), Some(tight));
        for &(start, count) in &ARABIC_KERN_RANGES {
            assert!(count > 0);
            let slice = &ARABIC_KERN_BYTES[start * 6..(start + count) * 6];
            let keys: Vec<_> = slice
                .chunks_exact(6)
                .map(|b| (u16::from_le_bytes([b[0], b[1]]), u16::from_le_bytes([b[2], b[3]])))
                .collect();
            assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
        }
        // Final joining forms, lam-alef pairs and diacritic clusters carry exact deltas.
        assert_eq!(arabic_kern_pair(0, false, 0xfeae, 0xfe8d), Some(Em::new(-500.0 / 2048.0)));
        assert_eq!(arabic_kern_pair(0, false, 0xfeee, 0xfe8d), Some(Em::new(-300.0 / 2048.0)));
        assert_eq!(arabic_kern_pair(0, false, 0xfeae, 0xfee3), Some(Em::new(-345.0 / 2048.0)));
        assert_eq!(arabic_kern_pair(0, false, 0xfeed, 0xfefb), Some(Em::new(-500.0 / 2048.0)));
        assert!(arabic_kern_pair(1, true, 0xfeae, 0xfe8d).is_some());
        assert!(arabic_kern_pair(3, false, 0xfeae, 0xfe8d).is_some());
        assert_eq!(width(0, false, 0xfee9), Some(Em::new(578.0 / 2048.0)));
        assert_eq!(profile("Arial", "DejaVu Sans"), Some(9));
        assert!(has_advance("Arial", "DejaVu Sans", false, 'ا'));
        assert!(has_advance("David", "Liberation Serif", false, '\u{00A0}'));
        assert_eq!(bidi_mirror('('), Some(')'));
        assert!(is_bidi_ignorable('\u{200F}'));
    }

    #[test]
    fn lam_alef_uses_its_presentation_form_and_source_joining() {
        assert_eq!(lam_alef_scalar("", '\u{0627}'), Some(0xfefb));
        assert_eq!(lam_alef_scalar("\u{0628}\u{064e}", '\u{0627}'), Some(0xfefc));
        assert_eq!(lam_alef_scalar("\u{0628}\u{200c}", '\u{0627}'), Some(0xfefb));
        assert_eq!(lam_alef_scalar("", '\u{0622}'), Some(0xfef5));
        assert_eq!(lam_alef_scalar("", '\u{0623}'), Some(0xfef7));
        assert_eq!(lam_alef_scalar("", '\u{0625}'), Some(0xfef9));
        assert_eq!(lam_alef_scalar("", '\u{0645}'), None);
    }

    #[test]
    fn advance_tables_are_sorted_and_in_bounds() {
        for styles in RANGES {
            for (offset, count) in styles {
                let table = &WIDTHS[offset * 4..(offset + count) * 4];
                let keys: Vec<_> = table.chunks_exact(4)
                    .map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
                assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
            }
        }
    }

    #[test]
    fn times_new_roman_rtl_edges_cover_arabic_punctuation_and_fallback_spaces() {
        let sz = Abs::pt(14.0);
        let top = TopEdge::Metric(TopEdgeMetric::Ascender);
        let bot = BottomEdge::Metric(BottomEdgeMetric::Descender);
        let (t_comma, b_comma) = edges("Times New Roman", "DejaVu Sans", false, false, Some('\u{060C}'), top, bot, sz).unwrap();
        let (t_space, b_space) = edges("Times New Roman", "Noto Sans Arabic", false, false, Some(' '), top, bot, sz).unwrap();
        let (t_madda, b_madda) = edges("Times New Roman", "Noto Sans Arabic", false, false, Some('\u{0653}'), top, bot, sz).unwrap();
        let m = super::super::metric_match::lookup_vertical_metrics("Times New Roman", false, false).unwrap();
        assert!(((t_comma + b_comma).to_pt() - m.typst_box_ratio * 14.0).abs() < 0.01);
        assert_eq!((t_comma, b_comma), (t_space, b_space));
        assert_eq!((t_comma, b_comma), (t_madda, b_madda));
        // Quranic Alef Wasla (U+0671) and extended Arabic/Urdu glyphs falling
        // back to Amiri/Noto Sans Arabic must also keep the requested TNR/Calibri box.
        let (t_wasla, b_wasla) = edges("Times New Roman", "Amiri", false, false, Some('\u{0671}'), top, bot, sz).unwrap();
        assert_eq!((t_comma, b_comma), (t_wasla, b_wasla));
        assert!(edges("Calibri", "Noto Sans Arabic", false, false, Some('\u{0671}'), top, bot, sz).is_some());
        assert!(has_advance("Times New Roman", "DejaVu Sans", false, '\u{060C}'));
    }

    #[test]
    fn optical_scale_and_traditional_arabic_kaf_metrics_resolve() {
        assert_eq!(optical_scale(Some(1), "Traditional Arabic", "Traditional Arabic", 'ك', true), None);
        assert_eq!(optical_scale(Some(1), "Traditional Arabic", "DejaVu OpenTradArabic", 'ك', true), Some(0.76));
        assert_eq!(optical_scale(Some(1), "Traditional Arabic", "DejaVu OpenTradArabic", '5', false), Some(0.76));
        assert_eq!(optical_scale(Some(1), "Traditional Arabic", "DejaVu OpenTradArabic", 'A', false), None);
        assert_eq!(optical_scale(Some(0), "Simplified Arabic", "DejaVu OpenSimpArabic", 'ك', true), None);
        assert_eq!(optical_scale(Some(0), "Simplified Arabic", "DejaVu Sans", 'ك', true), Some(0.95));
        assert_eq!(optical_scale(Some(1), "Traditional Arabic", "DejaVu OpenTradArabic", '-', true), Some(0.76));
        assert_eq!(optical_scale(Some(8), "Times New Roman", "DejaVu Sans", 'ا', true), Some(0.88));
        assert_eq!(optical_scale(Some(8), "Times New Roman", "DejaVu Sans", 'A', false), None);
        assert_eq!(optical_scale(None, "Jameel Noori Nastaleeq", "Noto Sans Arabic", ' ', true), Some(0.76));
        assert_eq!(optical_scale(Some(8), "Times New Roman", "Noto Sans Arabic", '\u{FD3F}', true), Some(0.32));
        assert_eq!(optical_scale(Some(8), "Times New Roman", "Noto Sans Arabic", '\u{FD5F}', true), Some(0.33));
        assert_eq!(optical_scale(Some(4), "David", "Liberation Serif", 'א', true), Some(0.90));

        // Traditional Arabic medial/initial Kaf keeps nominal advance before Alef/Lam/Yeh,
        // while word-initial Kaf after space receives the -300/2048 GPOS overhang delta.
        assert_eq!(arabic_kern_pair(1, false, 0xFEDB, 0xFE8E), None);
        assert_eq!(arabic_kern_pair(1, false, 0xFEDC, 0xFEDE), None);
        assert_eq!(arabic_kern_pair(1, false, 0xFEDC, 0xFEF2), None);
        // Yeh with Hamza does not inherit Beh+Meem/Heh/Yeh ligature deltas in Traditional Arabic.
        assert_eq!(arabic_kern_pair(1, false, 0xFE8C, 0xFEE4), None);

        let after_sp = " كما";
        let kaf_off = 1;
        let kaf_end = kaf_off + 'ك'.len_utf8();
        assert_eq!(
            contextual_advance(1, false, after_sp, kaf_off..kaf_end, 'ك'),
            Some(Em::new((946.0 - 300.0) / 2048.0))
        );
        assert_eq!(
            contextual_advance(1, true, after_sp, kaf_off..kaf_end, 'ك'),
            Some(Em::new((908.0 - 300.0) / 2048.0))
        );
        let line_start = "كما";
        assert_eq!(
            contextual_advance(1, false, line_start, 0..'ك'.len_utf8(), 'ك'),
            Some(Em::new(946.0 / 2048.0))
        );

        assert_eq!(profile("Aptos", "DejaVu Sans"), Some(9));
        assert_eq!(profile("Aptos", "Arial"), None);
        assert!(has_advance("Aptos", "DejaVu Sans", false, 'ا'));
        assert!(!has_advance("Aptos", "DejaVu Sans", false, 'A'));
    }

    #[test]
    fn noto_sans_arabic_edges_clamped_for_unprofiled_and_nastaleeq_requests() {
        let sz = Abs::pt(14.0);
        let top = TopEdge::Metric(TopEdgeMetric::Ascender);
        let bot = BottomEdge::Metric(BottomEdgeMetric::Descender);
        let arial_m = super::super::metric_match::lookup_vertical_metrics("Arial", false, false).unwrap();
        let expected_box = arial_m.typst_box_ratio * 14.0;

        for (req, actual, ch) in [
            ("Jameel Noori Nastaleeq", "Noto Sans Arabic", 'ے'),
            ("Jameel Noori Nastaleeq", "DejaVu Sans", 'ک'),
            ("Traditional Naskh", "Noto Sans Arabic", '\u{0671}'),
            ("Cambria", "Noto Sans Arabic", '\u{0670}'),
        ] {
            let (t, b) = edges(req, actual, false, false, Some(ch), top, bot, sz)
                .unwrap_or_else(|| panic!("expected clamped RTL edges for {req} -> {actual}"));
            assert!(
                (t + b).to_pt() < 18.0,
                "{req} -> {actual} box must stay clamped below Noto's 2.11em, got {}",
                (t + b).to_pt()
            );
            if req == "Jameel Noori Nastaleeq" {
                assert!(((t + b).to_pt() - expected_box).abs() < 0.05);
            }
        }
        assert_eq!(profile("Jameel Noori Nastaleeq", "DejaVu Sans"), Some(9));
        assert_eq!(profile("Jameel Noori Nastaleeq", "Arial"), None);
        assert_eq!(profile("Jameel Noori Nastaleeq", "Times New Roman"), None);
        assert!(edges("Noto Sans Arabic", "Noto Sans Arabic", false, false, Some('ا'), top, bot, sz).is_none());
    }

    #[test]
    fn bidi_ignorable_persian_urdu_and_trigram_ligatures_resolve() {
        assert!(is_bidi_ignorable('\u{200F}'));
        assert!(is_bidi_ignorable('\u{200E}'));
        assert!(is_bidi_ignorable('\u{200C}'));
        assert!(!is_bidi_ignorable('ا'));

        // Persian/Urdu forms map to Arabic base forms for Traditional Arabic kerning.
        assert_eq!(normalize_arabic_kern_form(0xFB90), 0xFEDB);
        assert_eq!(normalize_arabic_kern_form(0xFB94), 0xFEDB);
        assert_eq!(normalize_arabic_kern_form(0xFB58), 0xFE91);
        assert_eq!(normalize_arabic_kern_form(0xFBFD), 0xFEF2);
        assert_eq!(
            arabic_kern_pair(1, false, 0xFEAD, 0xFB90),
            arabic_kern_pair(1, false, 0xFEAD, 0xFEDB)
        );

        // Traditional Arabic 3-glyph ligatures: Lam+Meem+Jeem and Allah (Lam+Lam+Heh).
        assert_eq!(
            arabic_trigram_ligature_delta(1, false, "ال", 0xFEE4, 0xFEA0),
            Some(Em::new(-643.0 / 2048.0))
        );
        assert_eq!(
            arabic_trigram_ligature_delta(1, true, "ال", 0xFEE4, 0xFEA0),
            Some(Em::new(-748.0 / 2048.0))
        );
        assert_eq!(
            arabic_trigram_ligature_delta(1, false, "ال", 0xFEE0, 0xFEEA),
            Some(Em::new(-229.0 / 2048.0))
        );
        assert_eq!(
            arabic_trigram_ligature_delta(1, true, "ال", 0xFEE0, 0xFEEA),
            Some(Em::new(-316.0 / 2048.0))
        );

        // Extended Urdu letters absent in Traditional Arabic fall back to TNR widths.
        let heh_goal = "ہ";
        let adv = contextual_advance(1, false, heh_goal, 0..heh_goal.len(), 'ہ');
        assert!(adv.is_some(), "Urdu Heh Goal must fall back to TNR width in Traditional Arabic");

        // Medial Khah (0xFEA8) does not form a 3-glyph Lam+Meem+Khah ligature.
        assert_eq!(arabic_trigram_ligature_delta(1, false, "ال", 0xFEE4, 0xFEA8), None);

        // Missing marks remain transparent; spacing letters and unmapped slots retain their advances.
        assert_eq!(tofu_advance("Times New Roman", false, "\u{06E1}", 0..2, '\u{06E1}'), Some(Em::zero()));
        assert_eq!(
            tofu_advance("Times New Roman", false, "\u{06E6}", 0..2, '\u{06E6}'),
            Some(Em::new(758.0 / 2048.0)),
        );
        assert_eq!(
            tofu_advance("Times New Roman", false, "\u{FD5E}", 0..3, '\u{FD5E}'),
            Some(Em::new(1593.0 / 2048.0)),
        );
        assert_eq!(
            tofu_advance("Arial", false, "\u{FD5F}", 0..3, '\u{FD5F}'),
            Some(Em::new(1536.0 / 2048.0)),
        );
        let urdu = "کے";
        let yeh_barree_off = 'ک'.len_utf8();
        let tofu_yeh = tofu_advance("Times New Roman", false, urdu, yeh_barree_off..urdu.len(), 'ے');
        assert!(tofu_yeh.is_some_and(|w| (w.get() - 0.812).abs() < 0.01));
        let tofu_heh = tofu_advance("Times New Roman", false, "ہ", 0.."ہ".len(), 'ہ');
        assert!(tofu_heh.is_some_and(|w| w.get() > 0.2 && w.get() < 0.5));
    }

    #[test]
    fn open_arabic_optical_scale_and_baseline_shift_align_ms_naskh() {
        // Arial / Times New Roman MS Naskh Arabic sits raised above baseline;
        // open substitutes shift upward without affecting Latin or native faces.
        assert_eq!(
            optical_y_shift(Some(8), "Times New Roman", "Noto Sans Arabic", 'ا', false),
            Em::new(0.13)
        );
        assert_eq!(
            optical_y_shift(Some(9), "Arial", "DejaVu Sans", 'ب', false),
            Em::new(0.13)
        );
        assert_eq!(
            optical_y_shift(Some(9), "Arial", "DejaVu Sans", 'A', false),
            Em::zero()
        );
        assert_eq!(
            optical_y_shift(Some(9), "Arial", "Arial", 'ا', false),
            Em::zero()
        );
        assert_eq!(
            optical_y_shift(Some(3), "Sakkal Majalla", "DejaVu Sans", 'ا', false),
            Em::new(-0.03)
        );
        let traditional = |c, align_ink| {
            optical_y_shift(Some(1), "Traditional Arabic", "DejaVu Sans", c, align_ink)
        };
        assert_eq!(traditional('ا', true), Em::new(0.04));
        assert_eq!(traditional('ا', false), Em::zero());
        assert_eq!(traditional('0', true), Em::zero());
        assert_eq!(
            optical_scale(Some(8), "Times New Roman", "DejaVu Sans", 'ا', true),
            Some(0.88)
        );
        assert_eq!(
            optical_scale(Some(8), "Times New Roman", "DejaVu Sans", 'A', true),
            None
        );
        assert_eq!(
            optical_scale(Some(9), "Arial", "Noto Sans Arabic", 'ہ', true),
            Some(0.76)
        );
    }
}
