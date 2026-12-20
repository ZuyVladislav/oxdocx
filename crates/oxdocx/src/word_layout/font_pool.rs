//! Font resolution and caching pool for the direct Word layout pipeline (`ttf-parser` + `krilla::text::Font`).
//!
//! Uses a process-wide thread-safe cache for parsed `KrillaFont` handles and OpenType `cmap` lookups
//! so multi-document batch runs avoid re-parsing system/Open font files.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use krilla::Data;
use krilla::text::Font as KrillaFont;
use ttf_parser::Face;

use crate::embedded_fonts::{EmbeddedFont, open_document_font_allowed};
use crate::metrics::{
    canonical_ms_family, is_pure_rust, normalize_font_name, resolve_installed_font_bytes,
};

use super::shaper::PositionedGlyph;

/// Handle into [`FontPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FontId(pub usize);

/// Loaded and parsed font face ready for shaping (`rustybuzz`) and PDF serialization (`krilla`).
#[derive(Clone)]
pub struct LoadedFont {
    pub bytes: Arc<Vec<u8>>,
    pub face_index: u32,
    pub actual_family: String,
    pub krilla_font: KrillaFont,
    pub upem: u16,
    pub is_bold_face: bool,
    pub is_italic_face: bool,
    pub is_symbol_cmap: bool,
    pub has_math_table: bool,
    pub win_ascent_ratio: f64,
    pub win_descent_ratio: f64,
    pub word_single_ratio: f64,
}

static GLOBAL_KRILLA_FONT_CACHE: OnceLock<RwLock<HashMap<(usize, u32), LoadedFont>>> = OnceLock::new();
static GLOBAL_CMAP_CACHE: OnceLock<RwLock<HashMap<(usize, u32, char), (bool, char)>>> = OnceLock::new();

impl LoadedFont {
    pub fn probe_char(&self, ch: char) -> (bool, char) {
        let key = (Arc::as_ptr(&self.bytes) as usize, self.face_index, ch);
        let cache = GLOBAL_CMAP_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
        if let Ok(g) = cache.read() {
            if let Some(&hit) = g.get(&key) {
                return hit;
            }
        }
        let res = self.probe_char_uncached(ch);
        if let Ok(mut g) = cache.write() {
            if g.len() < 131_072 {
                g.insert(key, res);
            }
        }
        res
    }

    fn probe_char_uncached(&self, ch: char) -> (bool, char) {
        let Ok(face) = Face::parse(&self.bytes, self.face_index) else {
            return (false, ch);
        };
        if face_glyph_index(&face, ch).is_some() {
            return (true, ch);
        }
        if self.is_symbol_cmap {
            if let Some(mapped) = map_unicode_to_symbol_pua(&self.actual_family, ch) {
                if face_glyph_index(&face, mapped).is_some() {
                    return (true, mapped);
                }
            }
            if (0x20..=0xFF).contains(&(ch as u32)) {
                if let Some(pua) = char::from_u32(0xF000 + (ch as u32)) {
                    if face_glyph_index(&face, pua).is_some() {
                        return (true, pua);
                    }
                }
            }
        }
        (false, ch)
    }

    #[inline]
    pub fn has_char(&self, ch: char) -> bool {
        self.probe_char(ch).0
    }

    #[inline]
    pub fn map_char_for_cmap(&self, ch: char) -> char {
        self.probe_char(ch).1
    }
}

/// Resolved face together with synthetic bold/italic flags when a static variant is absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ResolvedFace {
    pub font_id: FontId,
    pub fake_bold: bool,
    pub fake_italic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ShapeCacheKey {
    pub font_id: FontId,
    pub rtl: bool,
    pub metric_match_family: Option<String>,
    pub bold: bool,
    pub italic: bool,
    pub h_scale_pct: u16,
    pub tracking_milli_em: i32,
    pub kern_enabled: bool,
    pub ligatures_mask: u8,
    pub text: String,
}

/// Per-document font pool combining embedded `.odttf` faces and cached installed/Open system faces.
pub struct FontPool {
    fonts: Vec<LoadedFont>,
    by_data_ptr: HashMap<(usize, u32), FontId>,
    query_cache: HashMap<(String, bool, bool), Option<ResolvedFace>>,
    char_face_cache: HashMap<(String, Option<String>, bool, bool, char), Option<(ResolvedFace, String, bool)>>,
    pub(crate) shape_cache: HashMap<ShapeCacheKey, Vec<PositionedGlyph>>,
    embedded_entries: Vec<(String, String, bool, bool, FontId)>,
    font_table_fallbacks: HashMap<String, (Option<String>, Option<String>)>,
    math_font_cache: Option<Option<FontId>>,
}

const FALLBACK_FAMILIES: &[&str] = &[
    "Calibri",
    "Times New Roman",
    "Arial",
    "Segoe UI",
    "Segoe UI Symbol",
    "Segoe UI Emoji",
    "Cambria Math",
    "Carlito",
    "Liberation Sans",
    "Liberation Serif",
    "DejaVu Sans",
    "DejaVu Serif",
    "New Computer Modern Math",
    "Noto Sans",
    "Noto Sans Arabic",
    "Noto Sans Hebrew",
    "Microsoft YaHei",
    "SimSun",
    "SimHei",
    "DengXian",
    "Yu Mincho",
    "MS Mincho",
    "Yu Gothic",
    "MS Gothic",
    "Malgun Gothic",
    "Noto Sans CJK SC",
    "Noto Sans SC",
    "Noto Sans TC",
    "Noto Sans CJK JP",
    "Noto Sans JP",
    "Noto Sans CJK KR",
    "Noto Sans KR",
    "Mangal",
];

const CJK_FALLBACK_SC: &[&str] = &[
    "SimSun",
    "Microsoft YaHei",
    "DengXian",
    "SimHei",
    "Noto Sans CJK SC",
    "Noto Sans SC",
    "MS Gothic",
];
const CJK_FALLBACK_SC_SANS: &[&str] = &[
    "Microsoft YaHei",
    "SimSun",
    "DengXian",
    "SimHei",
    "Noto Sans SC",
    "Noto Sans CJK SC",
    "MS Gothic",
];
const CJK_FALLBACK_TC: &[&str] = &[
    "PMingLiU",
    "Microsoft JhengHei",
    "SimSun",
    "Microsoft YaHei",
    "Noto Sans TC",
    "Noto Sans CJK SC",
    "Noto Sans SC",
    "MS Gothic",
];
const CJK_FALLBACK_JP: &[&str] = &[
    "Yu Mincho",
    "MS Mincho",
    "MS Gothic",
    "Yu Gothic",
    "Meiryo",
    "Noto Sans CJK JP",
    "Noto Sans JP",
    "SimSun",
];
const CJK_FALLBACK_KR: &[&str] = &[
    "Malgun Gothic",
    "Batang",
    "Gulim",
    "Noto Sans CJK KR",
    "Noto Sans KR",
    "SimSun",
    "MS Gothic",
];
const ARABIC_FALLBACK: &[&str] = &[
    "Traditional Arabic",
    "Simplified Arabic",
    "Times New Roman",
    "Arial",
    "Tahoma",
    "Segoe UI",
    "Noto Naskh Arabic",
    "Amiri",
    "Noto Sans Arabic",
    "DejaVu Sans",
];
const ARABIC_FALLBACK_OPEN: &[&str] = &[
    "Noto Naskh Arabic",
    "Amiri",
    "DejaVu Sans",
    "Noto Sans Arabic",
];
const HEBREW_FALLBACK: &[&str] = &[
    "David",
    "David Libre",
    "David CLM",
    "Frank Ruhl Hofshi",
    "Miriam",
    "Miriam Libre",
    "Times New Roman",
    "Arial",
    "Tahoma",
    "Segoe UI",
    "Noto Serif Hebrew",
    "Noto Sans Hebrew",
];

fn script_fallback_for_family(family: &str) -> Option<&'static [&'static str]> {
    let trimmed = family.trim();
    if trimmed.is_empty() {
        return None;
    }
    let has_hangul = trimmed
        .chars()
        .any(|c| matches!(c as u32, 0x1100..=0x11FF | 0x3130..=0x318F | 0xAC00..=0xD7AF));
    if has_hangul {
        return Some(CJK_FALLBACK_KR);
    }
    let has_kana = trimmed
        .chars()
        .any(|c| matches!(c as u32, 0x3040..=0x30FF | 0x31F0..=0x31FF));
    if has_kana {
        return Some(CJK_FALLBACK_JP);
    }
    let has_cjk = trimmed
        .chars()
        .any(|c| matches!(c as u32, 0x3400..=0x9FFF | 0xF900..=0xFAFF));
    let low = trimmed.to_ascii_lowercase();
    if has_cjk {
        if low.contains("明朝") || low.contains("ゴシック") {
            return Some(CJK_FALLBACK_JP);
        }
        if low.contains("正黑") || low.contains("細明") || low.contains("標楷") {
            return Some(CJK_FALLBACK_TC);
        }
        return Some(CJK_FALLBACK_SC_SANS);
    }
    match low.as_str() {
        "batang" | "batangche" | "gulim" | "gulimche" | "dotum" | "dotumche" | "gungsuh"
        | "gungsuhche" | "malgun gothic" | "nanumgothic" | "nanummyeongjo" => {
            Some(CJK_FALLBACK_KR)
        }
        "fangsong" | "kaiti" | "simfang" | "simkai" | "stfangsong" | "stkaiti" | "stsong"
        | "stzhongsong" | "microsoft yahei" | "microsoft yahei ui" => Some(CJK_FALLBACK_SC_SANS),
        "simsun" | "nsimsun" | "simhei" | "dengxian" | "dengxian light" => Some(CJK_FALLBACK_SC),
        "pmingliu" | "mingliu" | "dfkai-sb" | "microsoft jhenghei" | "microsoft jhenghei ui" => {
            Some(CJK_FALLBACK_TC)
        }
        "ms mincho" | "ms pmincho" | "ms gothic" | "ms pgothic" | "ms ui gothic" | "yu mincho"
        | "yu gothic" | "meiryo" | "meiryo ui" => Some(CJK_FALLBACK_JP),
        "simplified arabic" | "traditional arabic" | "arabic typesetting" | "sakkal majalla"
        | "dubai" => Some(ARABIC_FALLBACK),
        "david" | "frankruehl" | "frank ruehl" | "miriam" | "narkisim" | "aharoni" | "gisha"
        | "rod" => Some(HEBREW_FALLBACK),
        _ => None,
    }
}

impl FontPool {
    pub fn new(embedded: &[EmbeddedFont]) -> Self {
        let mut pool = Self {
            fonts: Vec::new(),
            by_data_ptr: HashMap::new(),
            query_cache: HashMap::new(),
            char_face_cache: HashMap::new(),
            shape_cache: HashMap::new(),
            embedded_entries: Vec::new(),
            font_table_fallbacks: HashMap::new(),
            math_font_cache: None,
        };
        let pure_open = is_pure_rust();
        for ef in embedded {
            if pure_open && !open_document_font_allowed(&ef.data) {
                continue;
            }
            let bytes = Arc::new(ef.data.clone());
            if let Some(fid) = pool.register_bytes(bytes, 0, ef.actual_family.clone(), false) {
                pool.embedded_entries.push((
                    ef.declared_family.to_lowercase(),
                    ef.actual_family.to_lowercase(),
                    ef.bold,
                    ef.italic,
                    fid,
                ));
            }
        }
        pool
    }

    /// Registers `word/fontTable.xml` `<w:altName>` and `<w:family>` fallback hints for missing faces.
    pub fn set_font_table_fallbacks(&mut self, entries: &[(String, Option<String>, Option<String>)]) {
        self.font_table_fallbacks.clear();
        for (decl, alt, fam) in entries {
            self.font_table_fallbacks
                .insert(decl.to_lowercase(), (alt.clone(), fam.clone()));
        }
        self.query_cache.clear();
    }

    #[inline]
    pub fn get(&self, id: FontId) -> &LoadedFont {
        &self.fonts[id.0]
    }

    #[inline]
    pub fn loaded_count(&self) -> usize {
        self.fonts.len()
    }

    fn register_bytes(
        &mut self,
        bytes: Arc<Vec<u8>>,
        face_index: u32,
        actual_family: String,
        share_globally: bool,
    ) -> Option<FontId> {
        let ptr_key = (Arc::as_ptr(&bytes) as usize, face_index);
        if let Some(&existing) = self.by_data_ptr.get(&ptr_key) {
            return Some(existing);
        }

        if share_globally {
            let gcache = GLOBAL_KRILLA_FONT_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
            if let Ok(g) = gcache.read() {
                if let Some(hit) = g.get(&ptr_key) {
                    let id = FontId(self.fonts.len());
                    self.fonts.push(hit.clone());
                    self.by_data_ptr.insert(ptr_key, id);
                    return Some(id);
                }
            }
        }

        let face = Face::parse(&bytes, face_index).ok()?;
        let upem = face.units_per_em().max(1);
        let is_bold_face = face
            .tables()
            .os2
            .map_or(face.is_bold(), |os2| os2.weight().to_number() >= 600 || face.is_bold());
        let is_italic_face = face.is_italic() || face.is_oblique();
        let is_symbol_cmap = face.glyph_index('A').is_none_or(|g| g.0 == 0)
            && face_glyph_index(&face, '\u{F041}').is_some();
        let has_math_table = face.tables().math.is_some();
        let upem_f = f64::from(upem);
        let (win_ascent_ratio, win_descent_ratio, word_single_ratio) = {
            let hhea_asc = f64::from(face.ascender()).max(0.0);
            let hhea_desc = f64::from(face.descender()).abs();
            let hhea_gap = f64::from(face.line_gap()).max(0.0);
            let hhea_adv = (hhea_asc + hhea_desc + hhea_gap) / upem_f;
            if let Some(os2) = face.tables().os2 {
                let typo_asc = f64::from(os2.typographic_ascender());
                let typo_desc = f64::from(os2.typographic_descender());
                let typo_gap = f64::from(os2.typographic_line_gap()).max(0.0);
                let wa = f64::from(os2.windows_ascender()).max(0.0);
                let wd = f64::from(os2.windows_descender()).abs();
                if (os2.use_typographic_metrics()
                    || (has_math_table && (wa + wd) / upem_f > 2.2))
                    && (typo_asc - typo_desc) > 0.0
                {
                    let asc = typo_asc.max(0.0) / upem_f;
                    let desc = (-typo_desc).max(0.0) / upem_f;
                    let single = ((typo_asc - typo_desc + typo_gap) / upem_f)
                        .max(asc + desc)
                        .max(0.5);
                    (asc, desc, single)
                } else if wa + wd > 0.0 {
                    let win_h = (wa + wd) / upem_f;
                    let eff_wa = if hhea_adv > win_h && hhea_asc > wa {
                        hhea_asc
                    } else {
                        wa
                    };
                    let asc = eff_wa / upem_f;
                    let desc = wd / upem_f;
                    let single = win_h.max(hhea_adv).max(asc + desc).max(0.5);
                    (asc, desc, single)
                } else {
                    let asc = hhea_asc / upem_f;
                    let desc = hhea_desc / upem_f;
                    let single = hhea_adv.max(asc + desc).max(0.5);
                    (asc, desc, single)
                }
            } else {
                let asc = hhea_asc / upem_f;
                let desc = hhea_desc / upem_f;
                let single = hhea_adv.max(asc + desc).max(0.5);
                (asc, desc, single)
            }
        };

        let data = Data::from(Arc::clone(&bytes));
        let krilla_font = KrillaFont::new(data, face_index)?;

        let loaded = LoadedFont {
            bytes,
            face_index,
            actual_family,
            krilla_font,
            upem,
            is_bold_face,
            is_italic_face,
            is_symbol_cmap,
            has_math_table,
            win_ascent_ratio,
            win_descent_ratio,
            word_single_ratio,
        };

        if share_globally {
            let gcache = GLOBAL_KRILLA_FONT_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
            if let Ok(mut g) = gcache.write() {
                g.insert(ptr_key, loaded.clone());
            }
        }

        let id = FontId(self.fonts.len());
        self.fonts.push(loaded);
        self.by_data_ptr.insert(ptr_key, id);
        Some(id)
    }

    /// Resolves the primary font face for `(family, bold, italic)`.
    pub fn resolve_primary(&mut self, family: &str, bold: bool, italic: bool) -> Option<ResolvedFace> {
        let key = (family.trim().to_lowercase(), bold, italic);
        if let Some(&cached) = self.query_cache.get(&key) {
            return cached;
        }

        let mut resolved = self.resolve_installed_or_embedded(family, bold, italic);
        if resolved.is_none() {
            if let Some((alt_opt, _)) = self.font_table_fallbacks.get(&key.0).cloned() {
                if let Some(alt) = alt_opt.as_deref().filter(|s| !s.is_empty()) {
                    resolved = self.resolve_installed_or_embedded(alt, bold, italic);
                }
            }
        }
        if resolved.is_none() {
            if let Some(script_cands) = script_fallback_for_family(family) {
                for &cand in script_cands {
                    if let Some(r) = self.resolve_installed_only(cand, bold, italic) {
                        resolved = Some(r);
                        break;
                    }
                }
            }
        }
        if resolved.is_none() {
            if let Some((_, fam_opt)) = self.font_table_fallbacks.get(&key.0).cloned() {
                let family_candidates: &[&str] = match fam_opt
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase()
                    .as_str()
                {
                    "swiss" => &["Arial", "Calibri", "Liberation Sans", "DejaVu Sans"],
                    "roman" => &["Times New Roman", "Cambria", "Liberation Serif", "DejaVu Serif"],
                    "modern" => &["Courier New", "Consolas", "Liberation Mono", "DejaVu Sans Mono"],
                    "decorative" | "script" => &["Arial", "Calibri", "Segoe UI"],
                    _ => &[],
                };
                for &cand in family_candidates {
                    if let Some(r) = self.resolve_installed_only(cand, bold, italic) {
                        resolved = Some(r);
                        break;
                    }
                }
            }
        }
        if resolved.is_none() {
            for &fb in FALLBACK_FAMILIES {
                if let Some(r) = self.resolve_installed_only(fb, bold, italic) {
                    resolved = Some(r);
                    break;
                }
            }
        }

        self.query_cache.insert(key, resolved);
        resolved
    }

    /// Resolves a font face covering `ch`, starting from `primary_family` and `east_asia_family`.
    /// Returns `(face, canonical_family, is_fallback_face)`.
    pub fn resolve_for_char(
        &mut self,
        primary_family: &str,
        east_asia_family: Option<&str>,
        east_asia_lang: Option<&str>,
        bold: bool,
        italic: bool,
        ch: char,
    ) -> Option<(ResolvedFace, String, bool)> {
        let ea_key = match (east_asia_family, east_asia_lang) {
            (Some(ea), Some(lang)) => Some(format!("{ea}|{lang}")),
            (Some(ea), None) => Some(ea.to_string()),
            (None, Some(lang)) => Some(format!("|{lang}")),
            (None, None) => None,
        };
        let cache_key = (
            primary_family.to_string(),
            ea_key,
            bold,
            italic,
            ch,
        );
        if let Some(hit) = self.char_face_cache.get(&cache_key) {
            return hit.clone();
        }

        let res = self.resolve_for_char_uncached(
            primary_family,
            east_asia_family,
            east_asia_lang,
            bold,
            italic,
            ch,
        );
        if self.char_face_cache.len() < 32_768 {
            self.char_face_cache.insert(cache_key, res.clone());
        }
        res
    }

    fn resolve_for_char_uncached(
        &mut self,
        primary_family: &str,
        east_asia_family: Option<&str>,
        east_asia_lang: Option<&str>,
        bold: bool,
        italic: bool,
        ch: char,
    ) -> Option<(ResolvedFace, String, bool)> {
        let primary_family = if primary_family.trim().eq_ignore_ascii_case("ms-pgothic") {
            "Yu Gothic"
        } else {
            primary_family
        };
        if ch.is_control() || matches!(ch, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{00AD}') {
            if let Some(rf) = self.resolve_primary(primary_family, bold, italic) {
                return Some((rf, canonical_ms_family(Some(primary_family)), false));
            }
        }

        let is_cjk_enclosed = matches!(ch as u32, 0x2460..=0x2487)
            && (east_asia_family.is_some_and(|s| !s.is_empty())
                || super::linebreak::canonical_east_asian_declared_font(primary_family).is_some());
        if is_cjk_char(ch) || is_cjk_enclosed {
            if let Some(ea) = east_asia_family.filter(|s| !s.is_empty()) {
                if let Some(rf) = self.resolve_primary(ea, bold, italic) {
                    if self.get(rf.font_id).has_char(ch) {
                        return Some((rf, canonical_ms_family(Some(ea)), false));
                    }
                }
            }
            if let Some(rf) = self.resolve_primary(primary_family, bold, italic) {
                if self.get(rf.font_id).has_char(ch) {
                    return Some((rf, canonical_ms_family(Some(primary_family)), false));
                }
            }
            let cjk_list: &[&str] = if ('\u{AC00}'..='\u{D7AF}').contains(&ch)
                || ('\u{1100}'..='\u{11FF}').contains(&ch)
                || east_asia_lang.is_some_and(|l| l.to_ascii_lowercase().starts_with("ko"))
            {
                CJK_FALLBACK_KR
            } else if ('\u{3040}'..='\u{30FF}').contains(&ch)
                || east_asia_lang.is_some_and(|l| l.to_ascii_lowercase().starts_with("ja"))
            {
                CJK_FALLBACK_JP
            } else if east_asia_lang.is_some_and(|l| {
                let low = l.to_ascii_lowercase();
                low.starts_with("zh-tw") || low.starts_with("zh-hk") || low.starts_with("zh-hant")
            }) {
                CJK_FALLBACK_TC
            } else {
                CJK_FALLBACK_SC
            };
            for &fb in cjk_list {
                if let Some(rf) = self.resolve_primary(fb, bold, italic) {
                    if self.get(rf.font_id).has_char(ch) {
                        return Some((rf, canonical_ms_family(Some(fb)), true));
                    }
                }
            }
        }

        if let Some(rf) = self.resolve_primary(primary_family, bold, italic) {
            if ch == ' ' || ch == '\u{00A0}' || self.get(rf.font_id).has_char(ch) {
                return Some((rf, canonical_ms_family(Some(primary_family)), false));
            }
            // Oblique/BoldOblique variants of some Open faces (e.g. `DejaVu Sans Oblique`)
            // omit Arabic/Hebrew glyphs present in the upright Regular/Bold cuts. Keep the
            // same family via synthetic italic/bold before jumping to a different fallback face.
            if (is_arabic_char(ch) || is_hebrew_char(ch)) && (italic || bold) {
                for (tb, ti) in [(bold, false), (false, false)] {
                    if (tb, ti) == (bold, italic) {
                        continue;
                    }
                    if let Some(mut upright) = self.resolve_primary(primary_family, tb, ti) {
                        let lf = self.get(upright.font_id);
                        if lf.has_char(ch) {
                            upright.fake_bold = bold && !lf.is_bold_face;
                            upright.fake_italic = italic && !lf.is_italic_face;
                            return Some((upright, canonical_ms_family(Some(primary_family)), false));
                        }
                    }
                }
            }
        }

        if is_arabic_char(ch) {
            let arabic_cands = if is_pure_rust() {
                ARABIC_FALLBACK_OPEN
            } else {
                ARABIC_FALLBACK
            };
            for &fb in arabic_cands {
                for (tb, ti) in [(bold, italic), (bold, false), (false, false)] {
                    if let Some(mut rf) = self.resolve_installed_or_embedded(fb, tb, ti) {
                        let lf = self.get(rf.font_id);
                        if lf.has_char(ch) {
                            rf.fake_bold = bold && !lf.is_bold_face;
                            rf.fake_italic = italic && !lf.is_italic_face;
                            return Some((rf, canonical_ms_family(Some(fb)), true));
                        }
                    }
                }
            }
            // Keep Quranic letters/marks missing from minimal Open Arabic faces (e.g. U+0671
            // Alef Wasla, U+06E1 Sukun, U+06D6..=U+06ED, U+FD50..=U+FDFF in DejaVu Sans) inside
            // an actual Arabic-capable fallback face rather than breaking the word with a Latin
            // `.notdef` box.
            if is_pure_rust()
                && (ch == '\u{0671}'
                    || matches!(
                        ch as u32,
                        0x0656..=0x065F | 0x0670 | 0x06D6..=0x06ED | 0xFD3E..=0xFD3F | 0xFD50..=0xFDFF
                    ))
            {
                for &fb in arabic_cands {
                    for (tb, ti) in [(bold, italic), (bold, false), (false, false)] {
                        if let Some(mut rf) = self.resolve_installed_or_embedded(fb, tb, ti) {
                            let lf = self.get(rf.font_id);
                            if !lf.has_char('\u{0627}') {
                                continue;
                            }
                            rf.fake_bold = bold && !lf.is_bold_face;
                            rf.fake_italic = italic && !lf.is_italic_face;
                            return Some((rf, canonical_ms_family(Some(fb)), true));
                        }
                    }
                }
            }
        } else if is_hebrew_char(ch) {
            for &fb in HEBREW_FALLBACK {
                for (tb, ti) in [(bold, italic), (bold, false), (false, false)] {
                    if let Some(mut rf) = self.resolve_installed_or_embedded(fb, tb, ti) {
                        let lf = self.get(rf.font_id);
                        if lf.has_char(ch) {
                            rf.fake_bold = bold && !lf.is_bold_face;
                            rf.fake_italic = italic && !lf.is_italic_face;
                            return Some((rf, canonical_ms_family(Some(fb)), true));
                        }
                    }
                }
            }
        }

        if is_emoji_char(ch) {
            if let Some(rf) = self.resolve_primary("Segoe UI Emoji", bold, italic) {
                if self.get(rf.font_id).has_char(ch) {
                    return Some((rf, canonical_ms_family(Some("Segoe UI Emoji")), true));
                }
            }
        }

        // For Latin Extended-A/B characters missing from an installed Latin primary face
        // (e.g. Turkish/Central European diacritics in Baskerville Old Face), Windows GDI
        // font-linking falls through to standard Latin fallback faces (Calibri) rather than
        // borrowing the paragraph's East Asian font slot.
        let is_latin_ext = matches!(ch as u32, 0x0100..=0x024F | 0x1E00..=0x1EFF);
        if !is_latin_ext {
            if let Some(ea) = east_asia_family.filter(|s| !s.is_empty()) {
                if let Some(rf) = self.resolve_primary(ea, bold, italic) {
                    if self.get(rf.font_id).has_char(ch) {
                        return Some((rf, canonical_ms_family(Some(ea)), false));
                    }
                }
            }
        }

        for &fb in FALLBACK_FAMILIES {
            if let Some(rf) = self.resolve_primary(fb, bold, italic) {
                if self.get(rf.font_id).has_char(ch) {
                    return Some((rf, canonical_ms_family(Some(fb)), true));
                }
            }
        }

        // When no installed font covers a CJK character (e.g. minimal Latin Open sets),
        // prefer a face whose `.notdef` glyph has a visible box outline (`Carlito` / `DejaVu Sans`)
        // over faces with a blank zero-contour `.notdef` (such as `Liberation Serif`).
        let is_cjk_enclosed = matches!(ch as u32, 0x2460..=0x2487)
            && (east_asia_family.is_some_and(|s| !s.is_empty())
                || super::linebreak::canonical_east_asian_declared_font(primary_family).is_some());
        if is_cjk_char(ch) || is_cjk_enclosed {
            for &tofu_fam in &["Carlito", "DejaVu Sans", "Liberation Sans"] {
                if let Some(rf) = self.resolve_primary(tofu_fam, bold, italic) {
                    let lf = self.get(rf.font_id);
                    let has_visible_notdef = Face::parse(&lf.bytes, lf.face_index)
                        .ok()
                        .and_then(|f| f.glyph_bounding_box(ttf_parser::GlyphId(0)))
                        .is_some();
                    if has_visible_notdef {
                        let req = east_asia_family
                            .filter(|s| !s.is_empty())
                            .unwrap_or(primary_family);
                        let req_fam = super::linebreak::canonical_east_asian_declared_font(req)
                            .map(|ea| match ea {
                                "Batang" | "Gungsuh" | "Gulim" | "Dotum" => "Malgun Gothic",
                                "DFKai-SB" => "Microsoft YaHei",
                                other => other,
                            })
                            .map(str::to_string)
                            .unwrap_or_else(|| canonical_ms_family(Some(req)));
                        return Some((rf, req_fam, true));
                    }
                }
            }
        }

        self.resolve_primary(primary_family, bold, italic)
            .map(|rf| (rf, canonical_ms_family(Some(primary_family)), true))
    }

    fn resolve_installed_or_embedded(
        &mut self,
        family: &str,
        bold: bool,
        italic: bool,
    ) -> Option<ResolvedFace> {
        let clean = family.trim().trim_matches(['"', '\'']);
        let low = clean.to_lowercase();
        let cloud_low = crate::metrics::localized_cjk_family_alias(&low)
            .or_else(|| crate::metrics::cjk_cloud_alias_low(clean));
        let ms_low = canonical_ms_family(Some(family)).to_lowercase();
        let norm_low = normalize_font_name(Some(family)).to_lowercase();

        if let Some(rf) = self
            .lookup_embedded(&low, bold, italic)
            .or_else(|| cloud_low.and_then(|c| self.lookup_embedded(c, bold, italic)))
            .or_else(|| self.lookup_embedded(&ms_low, bold, italic))
            .or_else(|| self.lookup_embedded(&norm_low, bold, italic))
        {
            return Some(rf);
        }

        self.resolve_installed_only(family, bold, italic)
    }

    fn lookup_embedded(&self, low: &str, bold: bool, italic: bool) -> Option<ResolvedFace> {
        let mut best: Option<(i32, FontId)> = None;
        for (decl, actual, eb, ei, fid) in &self.embedded_entries {
            if decl == low || actual == low {
                let mut score = 10;
                if *eb == bold {
                    score += 4;
                }
                if *ei == italic {
                    score += 4;
                }
                if best.is_none_or(|(bs, _)| score > bs) {
                    best = Some((score, *fid));
                }
            }
        }
        let (_, fid) = best?;
        let lf = self.get(fid);
        Some(ResolvedFace {
            font_id: fid,
            fake_bold: bold && !lf.is_bold_face,
            fake_italic: italic && !lf.is_italic_face,
        })
    }

    fn resolve_installed_only(
        &mut self,
        family: &str,
        bold: bool,
        italic: bool,
    ) -> Option<ResolvedFace> {
        let (bytes, idx, actual) = resolve_installed_font_bytes(family, bold, italic)?;
        let fid = self.register_bytes(bytes, idx, actual, true)?;
        let lf = self.get(fid);
        Some(ResolvedFace {
            font_id: fid,
            fake_bold: bold && !lf.is_bold_face,
            fake_italic: italic && !lf.is_italic_face,
        })
    }

    /// Resolves the best available OpenType `MATH` font (`Cambria Math` -> `STIX Two Math` ->
    /// `New Computer Modern Math` -> embedded math font) without initializing `SharedTypstEnv`.
    pub fn resolve_math_font(&mut self) -> Option<FontId> {
        if let Some(cached) = self.math_font_cache {
            return cached;
        }

        let candidates: &[&str] = if is_pure_rust() {
            &[
                "STIX Two Math",
                "New Computer Modern Math",
                "Latin Modern Math",
                "DejaVu Math TeX Gyre",
                "XITS Math",
                "Libertinus Math",
            ]
        } else {
            &[
                "Cambria Math",
                "STIX Two Math",
                "New Computer Modern Math",
                "Latin Modern Math",
                "DejaVu Math TeX Gyre",
                "XITS Math",
                "Libertinus Math",
            ]
        };

        let mut picked: Option<FontId> = None;
        for &fam in candidates {
            if let Some(rf) = self.resolve_installed_or_embedded(fam, false, false) {
                if self.get(rf.font_id).has_math_table {
                    picked = Some(rf.font_id);
                    break;
                }
            }
        }

        if picked.is_none() {
            picked = self
                .resolve_primary("Cambria", false, false)
                .or_else(|| self.resolve_primary("Times New Roman", false, false))
                .map(|rf| rf.font_id);
        }

        self.math_font_cache = Some(picked);
        picked
    }
}

/// Looks up a non-zero glyph ID in standard Unicode cmap subtables first, then falls back to
/// Windows Symbol (`platformID=3, encodingID=0`) subtables used by `Symbol`, `Wingdings`, etc.
pub(crate) fn face_glyph_index(face: &Face<'_>, ch: char) -> Option<ttf_parser::GlyphId> {
    if let Some(gid) = face.glyph_index(ch).filter(|g| g.0 != 0) {
        return Some(gid);
    }
    if let Some(cmap) = face.tables().cmap {
        let cp = ch as u32;
        for sub in cmap.subtables {
            if sub.platform_id == ttf_parser::PlatformId::Windows && sub.encoding_id == 0 {
                if let Some(gid) = sub.glyph_index(cp).filter(|g| g.0 != 0) {
                    return Some(gid);
                }
            }
        }
    }
    None
}

fn map_unicode_to_symbol_pua(actual_family: &str, ch: char) -> Option<char> {
    if !actual_family.eq_ignore_ascii_case("Symbol") {
        return None;
    }
    let pua = match ch {
        '\u{2022}' => '\u{F0B7}', // bullet
        '\u{00B7}' => '\u{F0D7}', // middle dot
        '\u{2212}' => '\u{F02D}', // minus sign
        '\u{00D7}' => '\u{F0B4}', // multiplication sign
        '\u{00F7}' => '\u{F0B8}', // division sign
        '\u{00B1}' => '\u{F0B1}', // plus-minus
        '\u{2264}' => '\u{F0A3}', // <=
        '\u{2265}' => '\u{F0B3}', // >=
        '\u{2260}' => '\u{F0B9}', // !=
        '\u{2248}' => '\u{F0BB}', // approx
        '\u{221E}' => '\u{F0A5}', // infinity
        '\u{2190}' => '\u{F0AC}', // left arrow
        '\u{2192}' => '\u{F0AE}', // right arrow
        '\u{21D2}' => '\u{F0DE}', // double right arrow
        '\u{25CA}' => '\u{F0E0}', // lozenge
        _ => return None,
    };
    Some(pua)
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x11FF
            | 0x2E80..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
            | 0x20000..=0x2FA1F
    )
}

fn is_arabic_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0600..=0x06FF
            | 0x0750..=0x077F
            | 0x0870..=0x08FF
            | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFF
    )
}

fn is_hebrew_char(ch: char) -> bool {
    matches!(ch as u32, 0x0590..=0x05FF | 0xFB1D..=0xFB4F)
}

fn is_emoji_char(ch: char) -> bool {
    // Text-presentation checkboxes and dingbat check/cross marks (`Emoji_Presentation=No`)
    // resolve to `Segoe UI Symbol` in MS Word rather than `Segoe UI Emoji`.
    if matches!(ch, '\u{2610}'..='\u{2612}' | '\u{2713}'..='\u{2718}') {
        return false;
    }
    matches!(
        ch as u32,
        0x231A..=0x231B
            | 0x23E9..=0x23F3
            | 0x23F8..=0x23FA
            | 0x2600..=0x27BF
            | 0x2B50
            | 0x2B55
            | 0x1F004..=0x1FAFF
    )
}
