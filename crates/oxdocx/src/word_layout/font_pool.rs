//! Font resolution and caching pool for the direct Word layout pipeline (`ttf-parser` + `krilla::text::Font`).
//!
//! Uses a process-wide thread-safe cache for parsed `KrillaFont` handles and OpenType `cmap` lookups
//! so multi-document batch runs avoid re-parsing system/Open font files.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use krilla::Data;
use krilla::text::{Font as KrillaFont, Tag as KrillaTag};
use ttf_parser::{Face, name_id};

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
    pub var_coords: Vec<([u8; 4], f32)>,
    pub krilla_font: KrillaFont,
    pub upem: u16,
    pub is_bold_face: bool,
    pub is_italic_face: bool,
    pub is_symbol_cmap: bool,
    pub has_math_table: bool,
    pub win_ascent_ratio: f64,
    pub win_descent_ratio: f64,
    pub word_single_ratio: f64,
    pub ext_leading_ratio: f64,
}

type FontCacheKey = (usize, u32, [([u8; 4], i32); 4]);

static GLOBAL_KRILLA_FONT_CACHE: OnceLock<RwLock<HashMap<FontCacheKey, LoadedFont>>> = OnceLock::new();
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
    pub lang_tag: Option<String>,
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
    by_data_ptr: HashMap<FontCacheKey, FontId>,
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
    "Microsoft JhengHei",
    "PMingLiU",
    "Yu Gothic UI",
    "Nirmala UI",
    "Mangal",
    "Vrinda",
    "Latha",
    "Raavi",
    "Shruti",
    "Tunga",
    "Gautami",
    "Kartika",
    "Leelawadee UI",
    "Cordia New",
    "Angsana New",
    "Browallia New",
    "Noto Sans Lao",
    "Lao UI",
    "DokChampa",
    "Myanmar Text",
    "Microsoft Himalaya",
    "Sylfaen",
    "Noto Sans Georgian",
    "Noto Sans Armenian",
    "Ebrima",
    "Gadugi",
    "Mongolian Baiti",
    "MV Boli",
    "Javanese Text",
    "Microsoft Tai Le",
    "Microsoft New Tai Lue",
    "Microsoft PhagsPa",
    "Microsoft Yi Baiti",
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

const DEVANAGARI_FALLBACK: &[&str] = &[
    "Nirmala UI",
    "Mangal",
    "Aparajita",
    "Kokila",
    "Noto Sans Devanagari",
    "DejaVu Sans",
];
const BENGALI_FALLBACK: &[&str] = &["Nirmala UI", "Vrinda", "Noto Sans Bengali", "DejaVu Sans"];
const GURMUKHI_FALLBACK: &[&str] = &["Nirmala UI", "Raavi", "Noto Sans Gurmukhi", "DejaVu Sans"];
const GUJARATI_FALLBACK: &[&str] = &["Nirmala UI", "Shruti", "Noto Sans Gujarati", "DejaVu Sans"];
const TAMIL_FALLBACK: &[&str] = &["Nirmala UI", "Latha", "Vijaya", "Noto Sans Tamil", "DejaVu Sans"];
const TELUGU_FALLBACK: &[&str] = &["Nirmala UI", "Gautami", "Noto Sans Telugu", "DejaVu Sans"];
const KANNADA_FALLBACK: &[&str] = &["Nirmala UI", "Tunga", "Noto Sans Kannada", "DejaVu Sans"];
const MALAYALAM_FALLBACK: &[&str] = &["Nirmala UI", "Kartika", "Noto Sans Malayalam", "DejaVu Sans"];
const INDIC_OTHER_FALLBACK: &[&str] = &["Nirmala UI", "DejaVu Sans"];
const THAI_FALLBACK: &[&str] = &[
    "Leelawadee UI",
    "Cordia New",
    "Angsana New",
    "Browallia New",
    "Leelawadee",
    "Tahoma",
    "DejaVu Sans",
];
const LAO_FALLBACK: &[&str] = &[
    "Leelawadee UI",
    "Noto Sans Lao",
    "Lao UI",
    "DokChampa",
    "DejaVu Sans",
];
const TIBETAN_FALLBACK: &[&str] = &["Microsoft Himalaya", "Noto Serif Tibetan", "DejaVu Sans"];
const MYANMAR_FALLBACK: &[&str] = &["Myanmar Text", "Noto Sans Myanmar", "DejaVu Sans"];
const KHMER_FALLBACK: &[&str] = &[
    "Leelawadee UI",
    "Khmer UI",
    "DaunPenh",
    "Noto Sans Khmer",
    "DejaVu Sans",
];
const GEORGIAN_FALLBACK: &[&str] = &[
    "Sylfaen",
    "Noto Sans Georgian",
    "Noto Serif Georgian",
    "Segoe UI",
    "DejaVu Sans",
];
const ARMENIAN_FALLBACK: &[&str] = &[
    "Sylfaen",
    "Noto Sans Armenian",
    "Noto Serif Armenian",
    "Segoe UI",
    "DejaVu Sans",
];
const ETHIOPIC_FALLBACK: &[&str] = &["Nyala", "Ebrima", "Noto Sans Ethiopic", "DejaVu Sans"];
const CHEROKEE_FALLBACK: &[&str] = &["Gadugi", "Noto Sans Cherokee", "DejaVu Sans"];
const MONGOLIAN_FALLBACK: &[&str] = &["Mongolian Baiti", "Noto Sans Mongolian", "DejaVu Sans"];
const THAANA_FALLBACK: &[&str] = &["MV Boli", "DejaVu Sans"];

pub(crate) fn rare_script_fallback_for_char(ch: char) -> Option<&'static [&'static str]> {
    match ch as u32 {
        0x0530..=0x058F | 0xFB13..=0xFB17 => Some(ARMENIAN_FALLBACK),
        0x0780..=0x07BF => Some(THAANA_FALLBACK),
        0x0900..=0x097F => Some(DEVANAGARI_FALLBACK),
        0x0980..=0x09FF => Some(BENGALI_FALLBACK),
        0x0A00..=0x0A7F => Some(GURMUKHI_FALLBACK),
        0x0A80..=0x0AFF => Some(GUJARATI_FALLBACK),
        0x0B00..=0x0B7F | 0x0D80..=0x0DFF => Some(INDIC_OTHER_FALLBACK),
        0x0B80..=0x0BFF => Some(TAMIL_FALLBACK),
        0x0C00..=0x0C7F => Some(TELUGU_FALLBACK),
        0x0C80..=0x0CFF => Some(KANNADA_FALLBACK),
        0x0D00..=0x0D7F => Some(MALAYALAM_FALLBACK),
        0x0E00..=0x0E7F => Some(THAI_FALLBACK),
        0x0E80..=0x0EFF => Some(LAO_FALLBACK),
        0x0F00..=0x0FFF => Some(TIBETAN_FALLBACK),
        0x1000..=0x109F | 0xAA60..=0xAA7F => Some(MYANMAR_FALLBACK),
        0x10A0..=0x10FF | 0x1C90..=0x1CBF | 0x2D00..=0x2D2F => Some(GEORGIAN_FALLBACK),
        0x1200..=0x137F | 0x1380..=0x139F | 0x2D80..=0x2DDF => Some(ETHIOPIC_FALLBACK),
        0x13A0..=0x13FF | 0xAB70..=0xABBF => Some(CHEROKEE_FALLBACK),
        0x1780..=0x17FF | 0x19E0..=0x19FF => Some(KHMER_FALLBACK),
        0x1800..=0x18AF => Some(MONGOLIAN_FALLBACK),
        _ => None,
    }
}

pub(super) fn script_fallback_for_family(family: &str) -> Option<&'static [&'static str]> {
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
        "fangsong" | "kaiti" | "fangsong_gb2312" | "kaiti_gb2312" | "simfang" | "simkai"
        | "simhei" | "microsoft yahei" | "microsoft yahei ui" | "dengxian" | "dengxian light" => {
            Some(CJK_FALLBACK_SC_SANS)
        }
        "simsun" | "nsimsun" | "stfangsong" | "stkaiti" | "stsong" | "stzhongsong" => {
            Some(CJK_FALLBACK_SC)
        }
        "pmingliu" | "mingliu" | "dfkai-sb" | "microsoft jhenghei" | "microsoft jhenghei ui" => {
            Some(CJK_FALLBACK_TC)
        }
        "ms mincho" | "ms pmincho" | "ms gothic" | "ms pgothic" | "ms ui gothic" | "yu mincho"
        | "yu gothic" | "yu gothic light" | "yu gothic medium" | "yu gothic ui" | "meiryo"
        | "meiryo ui" => Some(CJK_FALLBACK_JP),
        "simplified arabic" | "traditional arabic" | "arabic typesetting" | "sakkal majalla"
        | "dubai" => Some(ARABIC_FALLBACK),
        "noto sans arabic ui" => Some(if is_pure_rust() {
            ARABIC_FALLBACK_OPEN
        } else {
            &["Times New Roman", "Arial"]
        }),
        "david" | "frankruehl" | "frank ruehl" | "miriam" | "narkisim" | "aharoni" | "gisha"
        | "rod" => Some(HEBREW_FALLBACK),
        "mangal" | "aparajita" | "kokila" | "utsaah" | "nirmala ui" | "nirmala text" => {
            Some(DEVANAGARI_FALLBACK)
        }
        "vrinda" | "shonar bangla" => Some(BENGALI_FALLBACK),
        "raavi" => Some(GURMUKHI_FALLBACK),
        "shruti" => Some(GUJARATI_FALLBACK),
        "latha" | "vijaya" => Some(TAMIL_FALLBACK),
        "gautami" | "vani" => Some(TELUGU_FALLBACK),
        "tunga" => Some(KANNADA_FALLBACK),
        "kartika" => Some(MALAYALAM_FALLBACK),
        "cordia new" | "cordiaupc" | "angsana new" | "angsanaupc" | "browallia new"
        | "browalliaupc" | "dilleniaupc" | "eucrosiaupc" | "freesiaupc" | "irisupc"
        | "jasmineupc" | "kodchiangupc" | "lilyupc" | "leelawadee" | "leelawadee ui" => {
            Some(THAI_FALLBACK)
        }
        "dokchampa" | "lao ui" => Some(LAO_FALLBACK),
        "microsoft himalaya" => Some(TIBETAN_FALLBACK),
        "myanmar text" => Some(MYANMAR_FALLBACK),
        "khmer ui" | "daunpenh" | "moolboran" => Some(KHMER_FALLBACK),
        "nyala" => Some(ETHIOPIC_FALLBACK),
        "mongolian baiti" => Some(MONGOLIAN_FALLBACK),
        "sylfaen" => Some(GEORGIAN_FALLBACK),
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
            if let Some(fid) = pool.register_bytes(bytes, 0, ef.actual_family.clone(), &[], false) {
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
        var_coords: &[([u8; 4], f32)],
        share_globally: bool,
    ) -> Option<FontId> {
        let mut packed_vars = [([0u8; 4], 0i32); 4];
        for (slot, &(tag, val)) in packed_vars.iter_mut().zip(var_coords.iter()) {
            *slot = (tag, (val * 1000.0).round() as i32);
        }
        let ptr_key: FontCacheKey = (Arc::as_ptr(&bytes) as usize, face_index, packed_vars);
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
        let var_is_bold = var_coords
            .iter()
            .any(|&(tag, val)| &tag == b"wght" && val >= 600.0);
        let is_bold_face = var_is_bold
            || face
                .tables()
                .os2
                .map_or(face.is_bold(), |os2| os2.weight().to_number() >= 600 || face.is_bold());
        let is_italic_face = face.is_italic() || face.is_oblique();
        let has_win_symbol_cmap = face.tables().cmap.is_some_and(|cmap| {
            cmap.subtables
                .into_iter()
                .any(|sub| sub.platform_id == ttf_parser::PlatformId::Windows && sub.encoding_id == 0)
        });
        let is_symbol_cmap = has_win_symbol_cmap && face.glyph_index('A').is_none_or(|g| g.0 == 0);
        let has_math_table = face.tables().math.is_some();
        let upem_f = f64::from(upem);
        let (win_ascent_ratio, win_descent_ratio, word_single_ratio, ext_leading_ratio) = {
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
                    (asc, desc, single, 0.0)
                } else if wa + wd > 0.0 {
                    let win_h = (wa + wd) / upem_f;
                    let apple_hhea_gap =
                        hhea_gap > 0.0 && hhea_asc < wa && (hhea_gap / upem_f) >= 0.25;
                    let eff_wa = if !apple_hhea_gap && hhea_adv > win_h && hhea_asc > wa {
                        hhea_asc
                    } else {
                        wa
                    };
                    let asc = eff_wa / upem_f;
                    let desc = wd / upem_f;
                    let single = if apple_hhea_gap {
                        win_h.max(asc + desc).max(0.5)
                    } else {
                        win_h.max(hhea_adv).max(asc + desc).max(0.5)
                    };
                    (asc, desc, single, (single - (asc + desc)).max(0.0))
                } else {
                    let asc = hhea_asc / upem_f;
                    let desc = hhea_desc / upem_f;
                    let single = hhea_adv.max(asc + desc).max(0.5);
                    (asc, desc, single, (hhea_gap / upem_f).max(0.0))
                }
            } else {
                let asc = hhea_asc / upem_f;
                let desc = hhea_desc / upem_f;
                let single = hhea_adv.max(asc + desc).max(0.5);
                (asc, desc, single, (hhea_gap / upem_f).max(0.0))
            }
        };

        let data = Data::from(Arc::clone(&bytes));
        let krilla_font = if var_coords.is_empty() {
            KrillaFont::new(data, face_index)?
        } else {
            let kcoords: Vec<(KrillaTag, f32)> = var_coords
                .iter()
                .filter_map(|&(tag, val)| {
                    let s = std::str::from_utf8(&tag).ok()?;
                    Some((KrillaTag::try_from_str(s)?, val))
                })
                .collect();
            KrillaFont::new_variable(data.clone(), face_index, &kcoords)
                .or_else(|| KrillaFont::new(data, face_index))?
        };

        let loaded = LoadedFont {
            bytes,
            face_index,
            actual_family,
            var_coords: var_coords.to_vec(),
            krilla_font,
            upem,
            is_bold_face,
            is_italic_face,
            is_symbol_cmap,
            has_math_table,
            win_ascent_ratio,
            win_descent_ratio,
            word_single_ratio,
            ext_leading_ratio,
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
            } else if let Some(chain) = east_asia_family
                .and_then(script_fallback_for_family)
                .or_else(|| script_fallback_for_family(primary_family))
            {
                chain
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
            if ch == ' '
                || ch == '\u{00A0}'
                || is_typographic_space(ch)
                || self.get(rf.font_id).has_char(ch)
            {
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
        } else if let Some(rare_cands) = rare_script_fallback_for_char(ch) {
            for &fb in rare_cands {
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
        let (bytes, idx, mut actual) = resolve_installed_font_bytes(family, bold, italic)?;
        let (var_coords, matched_var_subfamily) =
            resolve_variable_coords_for_request(&bytes, idx, family, bold, italic);
        if matched_var_subfamily {
            let clean = family.trim().trim_matches(['"', '\'']);
            if !clean.is_empty() {
                actual = clean.to_string();
            }
        }
        let fid = self.register_bytes(bytes, idx, actual, &var_coords, true)?;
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

pub(crate) fn is_legacy_symbol_family(family: &str) -> bool {
    let low = family.trim().to_ascii_lowercase();
    matches!(
        low.as_str(),
        "symbol"
            | "symbolmt"
            | "mt symbol"
            | "wingdings"
            | "wingdings 2"
            | "wingdings 3"
            | "webdings"
            | "opensymbol"
            | "zapfdingbats"
            | "itc zapf dingbats"
            | "mt extra"
            | "marlett"
    )
}

/// Decodes a legacy symbol-encoded character (PUA `U+F020..=U+F0FF` or 8-bit `0x20..=0xFF`, plus
/// OpenSymbol `U+E00A..=U+E011`) into its closest standard Unicode equivalent when the original
/// symbol face is unavailable and shaping falls back to a Unicode font.
pub(crate) fn decode_symbol_pua_to_unicode(family: &str, ch: char) -> Option<char> {
    let low = family.trim().to_ascii_lowercase();
    let code = ch as u32;
    if low == "opensymbol" {
        return match code {
            0xE00A => Some('•'),
            0xE00B => Some('◦'),
            0xE00C => Some('▪'),
            0xE00D => Some('▫'),
            0xE00E => Some('◆'),
            0xE00F => Some('◇'),
            0xE010 => Some('➢'),
            0xE011 => Some('✓'),
            _ => None,
        };
    }
    let byte = if (0xF020..=0xF0FF).contains(&code) {
        code - 0xF000
    } else if is_legacy_symbol_family(&low) && (0x20..=0xFF).contains(&code) {
        code
    } else {
        return None;
    };
    if low.starts_with("wingdings 2") {
        return match byte {
            0x20 => Some(' '),
            0x50 | 0x51 | 0x52 => Some('✓'),
            0x53 | 0x54 | 0x55 => Some('✗'),
            0x7D | 0x7E => Some('◆'),
            0x97 | 0x98 | 0xA6 | 0xA7 => Some('▪'),
            0x9F | 0xA0 => Some('◦'),
            0xA2 | 0xA3 | 0xA4 => Some('•'),
            _ => None,
        };
    }
    if low.starts_with("wingdings 3") {
        return match byte {
            0x20 => Some(' '),
            0x70 => Some('▲'),
            0x71 => Some('▼'),
            0x72 => Some('◄'),
            0x73 => Some('►'),
            0x75..=0x78 | 0xA1 => Some('▸'),
            0x80..=0x87 => Some('→'),
            0xD8 => Some('➢'),
            _ => None,
        };
    }
    if low == "wingdings" {
        return match byte {
            0x20 => Some(' '),
            0x2A => Some('✉'),
            0x2B => Some('✉'),
            0x28 => Some('☎'),
            0x4A => Some('☺'),
            0x4C => Some('☹'),
            0x6C => Some('●'),
            0x6D => Some('○'),
            0x6E => Some('■'),
            0x6F | 0x70 | 0x71 | 0x72 => Some('□'),
            0x73 | 0x74 | 0x75 | 0x77 => Some('◆'),
            0x76 => Some('❖'),
            0x9F => Some('•'),
            0xA1 => Some('○'),
            0xA7 => Some('▪'),
            0xA8 => Some('□'),
            0xAB => Some('★'),
            0xD8 => Some('➢'),
            0xDF => Some('←'),
            0xE0 => Some('→'),
            0xE1 => Some('↑'),
            0xE2 => Some('↓'),
            0xE8 | 0xF0 => Some('➔'),
            0xFB => Some('✗'),
            0xFC => Some('✓'),
            0xFD => Some('☒'),
            0xFE => Some('☑'),
            _ => None,
        };
    }
    if low == "webdings" {
        return match byte {
            0x20 => Some(' '),
            0x33 => Some('◄'),
            0x34 => Some('►'),
            0x35 => Some('▲'),
            0x36 => Some('▼'),
            0x61 => Some('✓'),
            0x63 => Some('□'),
            0x67 => Some('■'),
            0x6E => Some('●'),
            0x72 => Some('✗'),
            _ => None,
        };
    }
    if low == "mt extra" {
        return match byte {
            0x20 => Some(' '),
            0x21 => Some('′'),
            0x22 => Some('″'),
            0x23 => Some('‴'),
            0x28 => Some('('),
            0x29 => Some(')'),
            0x3D => Some('≡'),
            0x43 => Some('⋯'),
            0x44 => Some('⋮'),
            0x45 => Some('⋱'),
            0x4C => Some('…'),
            0x5B => Some('['),
            0x5D => Some(']'),
            0x68 => Some('ℏ'),
            0x6C => Some('ℓ'),
            _ => None,
        };
    }
    if low == "zapfdingbats" || low == "itc zapf dingbats" {
        return match byte {
            0x20 => Some(' '),
            0x33 | 0x34 => Some('✓'),
            0x35..=0x38 => Some('✗'),
            0x48 => Some('★'),
            0x6C => Some('●'),
            0x6D => Some('○'),
            0x6E | 0x6F | 0x70 => Some('■'),
            0x75 => Some('◆'),
            0xD4 => Some('→'),
            0xE4 => Some('➢'),
            _ => None,
        };
    }
    if low == "marlett" {
        return match byte {
            0x20 => Some(' '),
            0x61 | 0x62 => Some('✓'),
            0x63 | 0x67 => Some('□'),
            0x68 => Some('•'),
            0x72 => Some('×'),
            _ => None,
        };
    }
    // Adobe / Windows Symbol encoding (also default PUA fallback when font is Symbol/SymbolMT).
    match byte {
        0x20 => Some(' '),
        0x22 => Some('∀'),
        0x24 => Some('∃'),
        0x27 => Some('∋'),
        0x2A => Some('∗'),
        0x2D => Some('−'),
        0x40 => Some('≅'),
        0x41 => Some('Α'),
        0x42 => Some('Β'),
        0x43 => Some('Χ'),
        0x44 => Some('Δ'),
        0x45 => Some('Ε'),
        0x46 => Some('Φ'),
        0x47 => Some('Γ'),
        0x48 => Some('Η'),
        0x49 => Some('Ι'),
        0x4A => Some('ϑ'),
        0x4B => Some('Κ'),
        0x4C => Some('Λ'),
        0x4D => Some('Μ'),
        0x4E => Some('Ν'),
        0x4F => Some('Ο'),
        0x50 => Some('Π'),
        0x51 => Some('Θ'),
        0x52 => Some('Ρ'),
        0x53 => Some('Σ'),
        0x54 => Some('Τ'),
        0x55 => Some('Υ'),
        0x56 => Some('ς'),
        0x57 => Some('Ω'),
        0x58 => Some('Ξ'),
        0x59 => Some('Ψ'),
        0x5A => Some('Ζ'),
        0x5C => Some('∴'),
        0x5E => Some('⊥'),
        0x61 => Some('α'),
        0x62 => Some('β'),
        0x63 => Some('χ'),
        0x64 => Some('δ'),
        0x65 => Some('ε'),
        0x66 => Some('φ'),
        0x67 => Some('γ'),
        0x68 => Some('η'),
        0x69 => Some('ι'),
        0x6A => Some('ϕ'),
        0x6B => Some('κ'),
        0x6C => Some('λ'),
        0x6D => Some('μ'),
        0x6E => Some('ν'),
        0x6F => Some('ο'),
        0x70 => Some('π'),
        0x71 => Some('θ'),
        0x72 => Some('ρ'),
        0x73 => Some('σ'),
        0x74 => Some('τ'),
        0x75 => Some('υ'),
        0x76 => Some('ϖ'),
        0x77 => Some('ω'),
        0x78 => Some('ξ'),
        0x79 => Some('ψ'),
        0x7A => Some('ζ'),
        0x7E => Some('∼'),
        0xA0 => Some('€'),
        0xA1 => Some('ϒ'),
        0xA2 => Some('′'),
        0xA3 => Some('≤'),
        0xA4 => Some('⁄'),
        0xA5 => Some('∞'),
        0xA6 => Some('ƒ'),
        0xA7 => Some('♣'),
        0xA8 => Some('♦'),
        0xA9 => Some('♥'),
        0xAA => Some('♠'),
        0xAB => Some('↔'),
        0xAC => Some('←'),
        0xAD => Some('↑'),
        0xAE => Some('→'),
        0xAF => Some('↓'),
        0xB0 => Some('°'),
        0xB1 => Some('±'),
        0xB2 => Some('″'),
        0xB3 => Some('≥'),
        0xB4 => Some('×'),
        0xB5 => Some('∝'),
        0xB6 => Some('∂'),
        0xB7 => Some('•'),
        0xB8 => Some('÷'),
        0xB9 => Some('≠'),
        0xBA => Some('≡'),
        0xBB => Some('≈'),
        0xBC => Some('…'),
        0xBD => Some('│'),
        0xBE => Some('—'),
        0xBF => Some('↵'),
        0xC0 => Some('ℵ'),
        0xC1 => Some('ℑ'),
        0xC2 => Some('ℜ'),
        0xC3 => Some('℘'),
        0xC4 => Some('⊗'),
        0xC5 => Some('⊕'),
        0xC6 => Some('∅'),
        0xC7 => Some('∩'),
        0xC8 => Some('∪'),
        0xC9 => Some('⊃'),
        0xCA => Some('⊇'),
        0xCB => Some('⊄'),
        0xCC => Some('⊂'),
        0xCD => Some('⊆'),
        0xCE => Some('∈'),
        0xCF => Some('∉'),
        0xD0 => Some('∠'),
        0xD1 => Some('∇'),
        0xD2 => Some('®'),
        0xD3 => Some('©'),
        0xD4 => Some('™'),
        0xD5 => Some('∏'),
        0xD6 => Some('√'),
        0xD7 => Some('⋅'),
        0xD8 => Some('¬'),
        0xD9 => Some('∧'),
        0xDA => Some('∨'),
        0xDB => Some('⇔'),
        0xDC => Some('⇐'),
        0xDD => Some('⇑'),
        0xDE => Some('⇒'),
        0xDF => Some('⇓'),
        0xE0 => Some('◊'),
        0xE1 => Some('⟨'),
        0xE5 => Some('∑'),
        0xF1 => Some('⟩'),
        0xF2 => Some('∫'),
        _ => None,
    }
}

fn map_unicode_to_symbol_pua(actual_family: &str, ch: char) -> Option<char> {
    let low = actual_family.trim().to_ascii_lowercase();
    if low == "wingdings" {
        return match ch {
            '●' => Some('\u{F06C}'),
            '○' => Some('\u{F06D}'),
            '■' => Some('\u{F06E}'),
            '□' | '☐' => Some('\u{F0A8}'),
            '◆' => Some('\u{F075}'),
            '❖' => Some('\u{F076}'),
            '▪' => Some('\u{F0A7}'),
            '➢' => Some('\u{F0D8}'),
            '→' => Some('\u{F0E0}'),
            '➔' => Some('\u{F0E8}'),
            '✗' => Some('\u{F0FB}'),
            '✓' => Some('\u{F0FC}'),
            '☒' => Some('\u{F0FD}'),
            '☑' => Some('\u{F0FE}'),
            _ => None,
        };
    }
    if !matches!(low.as_str(), "symbol" | "symbolmt" | "mt symbol") {
        return None;
    }
    let pua = match ch {
        '\u{2022}' => '\u{F0B7}', // bullet
        '\u{00B7}' | '\u{22C5}' => '\u{F0D7}', // middle dot / dot operator
        '\u{2212}' => '\u{F02D}', // minus sign
        '\u{2014}' => '\u{F0BE}', // horizontal rule / em-dash
        '\u{00B0}' => '\u{F0B0}', // degree
        '\u{00D7}' => '\u{F0B4}', // multiplication sign
        '\u{00F7}' => '\u{F0B8}', // division sign
        '\u{00B1}' => '\u{F0B1}', // plus-minus
        '\u{2264}' => '\u{F0A3}', // <=
        '\u{2265}' => '\u{F0B3}', // >=
        '\u{2260}' => '\u{F0B9}', // !=
        '\u{2261}' => '\u{F0BA}', // identical to
        '\u{2248}' => '\u{F0BB}', // approx
        '\u{221E}' => '\u{F0A5}', // infinity
        '\u{2202}' => '\u{F0B6}', // partial differential
        '\u{2207}' => '\u{F0D1}', // nabla
        '\u{2200}' => '\u{F022}', // for all
        '\u{2203}' => '\u{F024}', // there exists
        '\u{2205}' => '\u{F0C6}', // empty set
        '\u{2208}' => '\u{F0CE}', // element of
        '\u{2209}' => '\u{F0CF}', // not element of
        '\u{2229}' => '\u{F0C7}', // intersection
        '\u{222A}' => '\u{F0C8}', // union
        '\u{2282}' => '\u{F0CC}', // subset
        '\u{2283}' => '\u{F0C9}', // superset
        '\u{2286}' => '\u{F0CD}', // subseteq
        '\u{2287}' => '\u{F0CA}', // superseteq
        '\u{221A}' => '\u{F0D6}', // radical
        '\u{222B}' => '\u{F0F2}', // integral
        '\u{2211}' => '\u{F0E5}', // summation
        '\u{220F}' => '\u{F0D5}', // product
        '\u{2190}' => '\u{F0AC}', // left arrow
        '\u{2191}' => '\u{F0AD}', // up arrow
        '\u{2192}' => '\u{F0AE}', // right arrow
        '\u{2193}' => '\u{F0AF}', // down arrow
        '\u{2194}' => '\u{F0AB}', // left-right arrow
        '\u{21D0}' => '\u{F0DC}', // double left arrow
        '\u{21D2}' => '\u{F0DE}', // double right arrow
        '\u{21D4}' => '\u{F0DB}', // double left-right arrow
        '\u{25CA}' => '\u{F0E0}', // lozenge
        '\u{2026}' => '\u{F0BC}', // ellipsis
        'Α' => '\u{F041}', 'Β' => '\u{F042}', 'Χ' => '\u{F043}', 'Δ' => '\u{F044}',
        'Ε' => '\u{F045}', 'Φ' => '\u{F046}', 'Γ' => '\u{F047}', 'Η' => '\u{F048}',
        'Ι' => '\u{F049}', 'Κ' => '\u{F04B}', 'Λ' => '\u{F04C}', 'Μ' => '\u{F04D}',
        'Ν' => '\u{F04E}', 'Ο' => '\u{F04F}', 'Π' => '\u{F050}', 'Θ' => '\u{F051}',
        'Ρ' => '\u{F052}', 'Σ' => '\u{F053}', 'Τ' => '\u{F054}', 'Υ' => '\u{F055}',
        'Ω' => '\u{F057}', 'Ξ' => '\u{F058}', 'Ψ' => '\u{F059}', 'Ζ' => '\u{F05A}',
        'α' => '\u{F061}', 'β' => '\u{F062}', 'χ' => '\u{F063}', 'δ' => '\u{F064}',
        'ε' => '\u{F065}', 'φ' => '\u{F066}', 'γ' => '\u{F067}', 'η' => '\u{F068}',
        'ι' => '\u{F069}', 'κ' => '\u{F06B}', 'λ' => '\u{F06C}', 'μ' => '\u{F06D}',
        'ν' => '\u{F06E}', 'ο' => '\u{F06F}', 'π' => '\u{F070}', 'θ' => '\u{F071}',
        'ρ' => '\u{F072}', 'σ' => '\u{F073}', 'τ' => '\u{F074}', 'υ' => '\u{F075}',
        'ω' => '\u{F077}', 'ξ' => '\u{F078}', 'ψ' => '\u{F079}', 'ζ' => '\u{F07A}',
        _ => return None,
    };
    Some(pua)
}

pub(crate) fn is_typographic_space(ch: char) -> bool {
    matches!(ch, '\u{2000}'..='\u{200A}' | '\u{202F}')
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

pub(super) fn is_emoji_char(ch: char) -> bool {
    // Text-presentation checkboxes, dingbat check/cross marks, and arrow bullets
    // (`Emoji_Presentation=No`) resolve to `Segoe UI Symbol` / Wingdings in MS Word
    // rather than `Segoe UI Emoji`.
    if matches!(
        ch,
        '\u{2610}'..='\u{2612}' | '\u{2713}'..='\u{2718}' | '\u{2794}'..='\u{27AF}'
    ) {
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

#[inline]
fn fvar_u16(b: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([b[off], b[off + 1]])
}

#[inline]
fn fvar_fixed(b: &[u8], off: usize) -> f32 {
    i32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]) as f32 / 65536.0
}

fn is_style_only_token(tok: &str) -> bool {
    matches!(tok, "regular" | "normal" | "roman" | "bold" | "italic" | "oblique")
}

/// Resolves OpenType `fvar` variation coordinates for a variable font request
/// `(family, bold, italic)`. Returns `(non_default_coords, matched_named_subfamily)`.
pub(crate) fn resolve_variable_coords_for_request(
    bytes: &[u8],
    face_index: u32,
    family: &str,
    bold: bool,
    italic: bool,
) -> (Vec<([u8; 4], f32)>, bool) {
    let Ok(face) = Face::parse(bytes, face_index) else {
        return (Vec::new(), false);
    };
    if !face.is_variable() {
        return (Vec::new(), false);
    }
    let Some(fvar) = face.raw_face().table(ttf_parser::Tag::from_bytes(b"fvar")) else {
        return (Vec::new(), false);
    };
    if fvar.len() < 16 {
        return (Vec::new(), false);
    }
    let axes_off = fvar_u16(fvar, 4) as usize;
    let axis_cnt = fvar_u16(fvar, 8) as usize;
    let axis_sz = fvar_u16(fvar, 10) as usize;
    let inst_cnt = fvar_u16(fvar, 12) as usize;
    let inst_sz = fvar_u16(fvar, 14) as usize;
    if axis_cnt == 0 || axis_sz < 20 {
        return (Vec::new(), false);
    }
    let Some(inst_base) = axis_cnt.checked_mul(axis_sz).and_then(|n| axes_off.checked_add(n)) else {
        return (Vec::new(), false);
    };
    if inst_base > fvar.len() {
        return (Vec::new(), false);
    }

    let mut axes: Vec<([u8; 4], f32, f32, f32)> = Vec::with_capacity(axis_cnt);
    for i in 0..axis_cnt {
        let o = axes_off + i * axis_sz;
        let tag = [fvar[o], fvar[o + 1], fvar[o + 2], fvar[o + 3]];
        let mn = fvar_fixed(fvar, o + 4);
        let df = fvar_fixed(fvar, o + 8);
        let mx = fvar_fixed(fvar, o + 12);
        axes.push((tag, mn, df, mx));
    }

    let mut base_families: Vec<String> = Vec::new();
    let mut name_by_id: HashMap<u16, String> = HashMap::new();
    for entry in face.names() {
        let Some(raw) = entry.to_string() else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if matches!(entry.name_id, name_id::FAMILY | name_id::TYPOGRAPHIC_FAMILY) {
            if !base_families.contains(&low) {
                base_families.push(low.clone());
            }
        } else if entry.name_id >= 256 && trimmed.is_ascii() {
            let is_win_en = entry.platform_id == ttf_parser::PlatformId::Windows
                && entry.language_id == 0x0409;
            if is_win_en || !name_by_id.contains_key(&entry.name_id) {
                name_by_id.insert(entry.name_id, low);
            }
        }
    }

    // Derive requested subfamily suffix relative to the variable font's base family name(s).
    let req_low = family.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
    let mut req_sub = String::new();
    let mut best_prefix_len = 0usize;
    for base in &base_families {
        let trimmed_root = base.strip_suffix(" text").unwrap_or(base.as_str());
        for root in [base.as_str(), trimmed_root] {
            if req_low == root && root.len() >= best_prefix_len {
                best_prefix_len = root.len();
                req_sub.clear();
            } else if let Some(rest) = req_low.strip_prefix(root) {
                if let Some(rest) = rest.strip_prefix(' ') {
                    if root.len() > best_prefix_len {
                        best_prefix_len = root.len();
                        req_sub = rest.trim().to_string();
                    }
                }
            }
        }
    }

    let req_tokens: Vec<&str> = req_sub
        .split_whitespace()
        .filter(|t| !is_style_only_token(t))
        .collect();
    let explicit_bold = bold || req_sub.split_whitespace().any(|t| t == "bold");
    let explicit_italic = italic || req_sub.split_whitespace().any(|t| matches!(t, "italic" | "oblique"));
    let target_weight: f32 = if explicit_bold {
        700.0
    } else if req_tokens.iter().any(|t| matches!(*t, "semibold" | "demibold")) {
        600.0
    } else if req_tokens.iter().any(|t| *t == "medium") {
        500.0
    } else if req_tokens.iter().any(|t| matches!(*t, "semilight" | "demilight")) {
        350.0
    } else if req_tokens.iter().any(|t| *t == "light") {
        300.0
    } else if req_tokens.iter().any(|t| matches!(*t, "extralight" | "ultralight")) {
        200.0
    } else {
        400.0
    };
    let req_non_weight_tokens: Vec<&str> = req_tokens
        .iter()
        .copied()
        .filter(|t| {
            !matches!(
                *t,
                "semibold" | "demibold" | "medium" | "semilight" | "demilight" | "light" | "extralight" | "ultralight"
            )
        })
        .collect();

    let mut best_inst: Option<(i32, Vec<([u8; 4], f32)>)> = None;
    if inst_sz >= 4 + axis_cnt * 4 {
        for i in 0..inst_cnt {
            let Some(off) = i.checked_mul(inst_sz).and_then(|n| inst_base.checked_add(n)) else {
                break;
            };
            if off + 4 + axis_cnt * 4 > fvar.len() {
                break;
            }
            let sub_id = fvar_u16(fvar, off);
            let Some(inst_name) = name_by_id.get(&sub_id) else {
                continue;
            };
            let inst_all_tokens: Vec<&str> = inst_name.split_whitespace().collect();
            let inst_non_style: Vec<&str> = inst_all_tokens
                .iter()
                .copied()
                .filter(|t| !is_style_only_token(t))
                .collect();
            let inst_non_weight: Vec<&str> = inst_non_style
                .iter()
                .copied()
                .filter(|t| {
                    !matches!(
                        *t,
                        "semibold" | "demibold" | "medium" | "semilight" | "demilight" | "light" | "extralight" | "ultralight"
                    )
                })
                .collect();

            let mut coords = Vec::with_capacity(axis_cnt);
            let mut inst_wght = 400.0f32;
            for (j, &(tag, _, _, _)) in axes.iter().enumerate() {
                let val = fvar_fixed(fvar, off + 4 + j * 4);
                if &tag == b"wght" {
                    inst_wght = val;
                }
                coords.push((tag, val));
            }

            // Require all requested non-weight tokens (e.g. "condensed", "heading", "display") to match.
            if !req_non_weight_tokens.is_empty() {
                if !req_non_weight_tokens
                    .iter()
                    .all(|rt| inst_non_weight.contains(rt))
                    || inst_non_weight.len() != req_non_weight_tokens.len()
                {
                    continue;
                }
            } else {
                // Default base family request: accept only empty non-weight set or "text" optical cut.
                if !(inst_non_weight.is_empty()
                    || (inst_non_weight.len() == 1 && inst_non_weight[0] == "text"))
                {
                    continue;
                }
            }

            let inst_is_italic = inst_all_tokens
                .iter()
                .any(|t| matches!(*t, "italic" | "oblique"));
            let wght_diff = (inst_wght - target_weight).abs().round() as i32;
            let italic_pen = if inst_is_italic == explicit_italic { 0 } else { 500 };
            let extra_pen = if req_non_weight_tokens.is_empty() && !inst_non_weight.is_empty() {
                10
            } else {
                0
            };
            let score = italic_pen + wght_diff * 4 + extra_pen;
            if best_inst.as_ref().is_none_or(|(bs, _)| score < *bs) {
                best_inst = Some((score, coords));
            }
        }
    }

    let raw_coords = if let Some((_, coords)) = best_inst {
        coords
    } else if explicit_bold {
        axes.iter()
            .filter(|&&(tag, _, _, mx)| &tag == b"wght" && mx >= 600.0)
            .map(|&(tag, mn, _, mx)| (tag, 700.0_f32.clamp(mn, mx)))
            .collect()
    } else {
        Vec::new()
    };

    let mut non_default: Vec<([u8; 4], f32)> = Vec::new();
    for (tag, val) in raw_coords {
        if let Some(&(_, mn, df, mx)) = axes.iter().find(|&&(t, _, _, _)| t == tag) {
            let clamped = val.clamp(mn, mx);
            if (clamped - df).abs() > 1e-3 {
                non_default.push((tag, clamped));
            }
        }
    }
    let matched_subfamily = !req_tokens.is_empty() && !non_default.is_empty();
    (non_default, matched_subfamily)
}
