//! Metric-Matched Shaping: кроссплатформенное сопоставление числовых метрик (OpenType OS/2,
//! hmtx `x_advance` и `MATH` MathConstants) при рендеринге открытыми шрифтами-заменителями
//! (Liberation, Carlito, Caladea, New Computer Modern Math, DejaVu) в отсутствие системных шрифтов.
//!
//! Содержит ИСКЛЮЧИТЕЛЬНО компактные числовые таблицы ширин и вертикальных метрик (0 байт контуров
//! или проприетарных шрифтов, лицензия Apache-2.0). При наличии оригинального шрифта в системе
//! (`requested_family == actual_family`) немедленно возвращает `None` с нулевым влиянием на рендер.

pub static TABLE_BYTES: &[u8] = include_bytes!("metric_tables.bin");
static LATO_TABLE_BYTES: &[u8] = include_bytes!("metric_lato.bin");
const LATO_FAMILY_ID: u8 = 17;
static OPEN_SANS_TABLE_BYTES: &[u8] = include_bytes!("metric_open_sans.bin");
const OPEN_SANS_FAMILY_ID: u8 = 200;
const OPEN_SANS_SEMIBOLD_FAMILY_ID: u8 = 201;

// Satellite DCMM table (<= 32 KB) with numeric OS/2, hhea, and hmtx widths for
// additional Office Latin and CJK families without growing metric_match_office.bin.
pub static EXT_TABLE_BYTES: &[u8] = include_bytes!("metric_match_ext.bin");
const ARIAL_BLACK_FAMILY_ID: u8 = 210;
const EBRIMA_FAMILY_ID: u8 = 211;
const APTOS_LIGHT_FAMILY_ID: u8 = 212;
const APTOS_SEMIBOLD_FAMILY_ID: u8 = 213;
const APTOS_EXTRABOLD_FAMILY_ID: u8 = 214;
const KAITI_FAMILY_ID: u8 = 215;
const FANGSONG_FAMILY_ID: u8 = 216;
const LUCIDA_SANS_TYPEWRITER_FAMILY_ID: u8 = 217;
const LUCIDA_CONSOLE_FAMILY_ID: u8 = 218;
const COLONNA_MT_FAMILY_ID: u8 = 219;
const COMIC_SANS_MS_FAMILY_ID: u8 = 220;
const IMPACT_FAMILY_ID: u8 = 221;
const OPEN_SANS_LIGHT_FAMILY_ID: u8 = 222;
const MS_PGOTHIC_FAMILY_ID: u8 = 223;
const MS_UI_GOTHIC_FAMILY_ID: u8 = 224;
const MS_PMINCHO_FAMILY_ID: u8 = 225;
const SIMHEI_FAMILY_ID: u8 = 226;

// Second <= 32 KB satellite DCMM table for additional CloudFonts and Office
// families (Ubuntu, Avenir Next LT Pro, Fira Sans, Tenorite, Perpetua, Arial Nova).
pub static EXT2_TABLE_BYTES: &[u8] = include_bytes!("metric_match_ext2.bin");
const UBUNTU_FAMILY_ID: u8 = 227;
const AVENIR_NEXT_LT_PRO_FAMILY_ID: u8 = 228;
const AVENIR_NEXT_LT_PRO_LIGHT_FAMILY_ID: u8 = 229;
const AVENIR_NEXT_LT_PRO_DEMI_FAMILY_ID: u8 = 230;
const FIRA_SANS_FAMILY_ID: u8 = 231;
const FIRA_SANS_LIGHT_FAMILY_ID: u8 = 232;
const FIRA_SANS_MEDIUM_FAMILY_ID: u8 = 233;
const FIRA_SANS_SEMIBOLD_FAMILY_ID: u8 = 234;
const TENORITE_FAMILY_ID: u8 = 235;
const TENORITE_DISPLAY_FAMILY_ID: u8 = 236;
const PERPETUA_FAMILY_ID: u8 = 237;
const ARIAL_NOVA_FAMILY_ID: u8 = 238;

// Third <= 32 KB satellite DCMM table for Baskerville Old Face, EB Garamond,
// and Amasis MT Pro. It also holds supplemental advances for Book Antiqua,
// Gill Sans MT, Ubuntu, Yu Gothic, and the Garamond fallback for Baskerville.
pub static EXT3_TABLE_BYTES: &[u8] = include_bytes!("metric_match_ext3.bin");
const BASKERVILLE_OLD_FACE_FAMILY_ID: u8 = 239;
const EB_GARAMOND_FAMILY_ID: u8 = 240;
const BASKERVILLE_LATIN_FALLBACK_ID: u8 = 241;
const AMASIS_MT_PRO_FAMILY_ID: u8 = 242;

// Numeric advances and line metrics for proportional Latin and Japanese faces.
static PROPORTIONAL_TABLE_BYTES: &[u8] = include_bytes!("metric_match_proportional.bin");
const UNIVERS_FAMILY_ID: u8 = 243;
const BIZ_UDP_GOTHIC_FAMILY_ID: u8 = 244;

// Numeric OS/2, hhea and hmtx data in the same DCMM format as the main table.
// The Segoe UI Variable profiles use the default optical size at weights 400 and 700.
pub static OFFICE_TABLE_BYTES: &[u8] = include_bytes!("metric_match_office.bin");
const OFFICE_FAMILIES: &[&str] = &[
    "Aptos",
    "Aptos Display",
    "Aptos Narrow",
    "Book Antiqua",
    "Garamond",
    "Segoe UI Light",
    "Segoe UI Semilight",
    "Segoe UI Semibold",
    "Segoe UI Variable",
    "Century Gothic",
    "Century",
    "Arial Narrow",
    "MS Gothic",
    "Bookman Old Style",
    "Gill Sans MT",
    "Aptos Serif",
    "Franklin Gothic Book",
    "Franklin Gothic Demi",
    "Franklin Gothic Medium",
    "Gadugi",
    "Cascadia Code",
    "Corbel",
    "Candara",
    "Constantia",
    "Century Schoolbook",
    "Lucida Sans Unicode",
    "Britannic Bold",
    "SimSun",
    "Microsoft YaHei",
    "Yu Gothic",
    "DengXian",
    "Nirmala UI",
    "Batang",
    "PMingLiU",
    "Yu Mincho",
    "Meiryo",
    "Meiryo UI",
    "Gulim",
    "Mangal",
];
const OFFICE_FIRST_ID: u8 = 18;
const YU_GOTHIC_FAMILY_ID: u8 = 47;
const PMINGLIU_FAMILY_ID: u8 = 51;

pub const HDR_SIZE: usize = 32;
const PROF_HDR_SIZE: usize = 32;
const SEG_ENTRY_SIZE: usize = 12;
const MATH_ENTRY_SIZE: usize = 12;
const SSTY_ENTRY_SIZE: usize = 20;
const KERN_ENTRY_SIZE: usize = 44;

/// Вертикальные OS/2 + hhea метрики шрифта (в долях `em`), используемые как в `src/metrics.rs`,
/// так и в `ShapedText::measure` при Metric-Matched Shaping.
#[derive(Debug, Clone, Copy)]
pub struct ProfileVertMetrics {
    pub word_single_ratio: f64,
    pub typst_box_ratio: f64,
    pub ascent_ratio: f64,
    pub descent_ratio: f64,
    pub win_ascent_ratio: f64,
    pub win_descent_ratio: f64,
    pub cap_height_ratio: f64,
    pub x_height_ratio: f64,
}

/// Numeric metrics of a single `Cambria Math` glyph (in `em`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CambriaMathGlyphEm {
    pub x_advance: f64,
    pub italics_correction: f64,
    pub ascent: f64,
    pub descent: f64,
}

/// Corner selector for OpenType `MATH -> MathKernInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MathKernCorner {
    TopRight,
    TopLeft,
    BottomRight,
    BottomLeft,
}

/// Top vertical edge selector for metric-matched line boxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopEdgeKind {
    Ascender,
    CapHeight,
    XHeight,
    Baseline,
    Bounds,
    Custom,
}

/// Bottom vertical edge selector for metric-matched line boxes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BottomEdgeKind {
    Descender,
    Baseline,
    Bounds,
    Custom,
}

#[inline]
fn is_arabic_or_hebrew_script(c: char) -> bool {
    matches!(
        c as u32,
        0x0590..=0x05FF
            | 0x0600..=0x06FF
            | 0x0750..=0x077F
            | 0x0870..=0x08FF
            | 0xFB1D..=0xFB4F
            | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFF
            | 0x10E60..=0x10E7F
            | 0x10EC0..=0x10EFF
            | 0x1EE00..=0x1EEFF
    )
}

#[inline]
fn rd_u16(off: usize) -> u16 {
    u16::from_le_bytes([TABLE_BYTES[off], TABLE_BYTES[off + 1]])
}

#[inline]
fn rd_i16(off: usize) -> i16 {
    i16::from_le_bytes([TABLE_BYTES[off], TABLE_BYTES[off + 1]])
}

#[inline]
fn rd_u32(off: usize) -> u32 {
    u32::from_le_bytes([
        TABLE_BYTES[off],
        TABLE_BYTES[off + 1],
        TABLE_BYTES[off + 2],
        TABLE_BYTES[off + 3],
    ])
}

pub fn same_family(requested: &str, actual: &str) -> bool {
    requested.eq_ignore_ascii_case(actual)
        || crate::east_asian_font::ms_japanese_family(requested).is_some_and(|family| {
            crate::east_asian_font::ms_japanese_family(actual) == Some(family)
        })
}

#[inline]
pub fn family_id(name: &str) -> Option<u8> {
    let n = name.trim();
    if let Some(family) = crate::east_asian_font::ms_japanese_family(n) {
        return Some(match family {
            "MS PGothic" => MS_PGOTHIC_FAMILY_ID,
            "MS UI Gothic" => MS_UI_GOTHIC_FAMILY_ID,
            "MS PMincho" => MS_PMINCHO_FAMILY_ID,
            _ => 30, // The fixed-pitch Gothic and Mincho faces share a metric profile.
        });
    }
    if n.eq_ignore_ascii_case("Times New Roman") {
        Some(0)
    } else if n.eq_ignore_ascii_case("Arial") {
        Some(1)
    } else if n.eq_ignore_ascii_case("Calibri") {
        Some(2)
    } else if n.eq_ignore_ascii_case("Calibri Light") {
        Some(3)
    } else if n.eq_ignore_ascii_case("Cambria") {
        Some(4)
    } else if n.eq_ignore_ascii_case("Tahoma") {
        Some(5)
    } else if n.eq_ignore_ascii_case("Consolas") {
        Some(6)
    } else if n.eq_ignore_ascii_case("Courier New") {
        Some(7)
    } else if n.eq_ignore_ascii_case("Verdana") {
        Some(8)
    } else if n.eq_ignore_ascii_case("Georgia") {
        Some(9)
    } else if n.eq_ignore_ascii_case("Segoe UI") {
        Some(10)
    } else if n.eq_ignore_ascii_case("Trebuchet MS") {
        Some(11)
    } else if n.eq_ignore_ascii_case("Palatino Linotype") {
        Some(12)
    } else if n.eq_ignore_ascii_case("Malgun Gothic") {
        Some(13)
    } else if n.eq_ignore_ascii_case("Microsoft JhengHei") {
        Some(14)
    } else if n.eq_ignore_ascii_case("Symbol") {
        Some(15)
    } else if n.eq_ignore_ascii_case("Cambria Math") {
        Some(16)
    } else if n.eq_ignore_ascii_case("Lato") {
        Some(LATO_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Open Sans") {
        Some(OPEN_SANS_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Open Sans Light") {
        Some(OPEN_SANS_LIGHT_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Open Sans Semibold") {
        Some(OPEN_SANS_SEMIBOLD_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Arial Black") || n.eq_ignore_ascii_case("Arial-Black") {
        Some(ARIAL_BLACK_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Ebrima") {
        Some(EBRIMA_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Aptos Light") {
        Some(APTOS_LIGHT_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Aptos SemiBold") {
        Some(APTOS_SEMIBOLD_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Aptos ExtraBold") || n.eq_ignore_ascii_case("Aptos Black") {
        Some(APTOS_EXTRABOLD_FAMILY_ID)
    } else if matches!(n, "楷体" | "楷體" | "楷体_GB2312" | "楷體_GB2312" | "標楷體")
        || n.eq_ignore_ascii_case("KaiTi")
        || n.eq_ignore_ascii_case("KaiTi_GB2312")
        || n.eq_ignore_ascii_case("STKaiti")
        || n.eq_ignore_ascii_case("DFKai-SB")
    {
        Some(KAITI_FAMILY_ID)
    } else if matches!(n, "仿宋" | "仿宋_GB2312")
        || n.eq_ignore_ascii_case("FangSong")
        || n.eq_ignore_ascii_case("FangSong_GB2312")
        || n.eq_ignore_ascii_case("STFangsong")
    {
        Some(FANGSONG_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Lucida Sans Typewriter") {
        Some(LUCIDA_SANS_TYPEWRITER_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Lucida Console") {
        Some(LUCIDA_CONSOLE_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Colonna MT") || n.eq_ignore_ascii_case("ColonnaMT") {
        Some(COLONNA_MT_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Comic Sans MS") {
        Some(COMIC_SANS_MS_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Impact") {
        Some(IMPACT_FAMILY_ID)
    } else if matches!(n, "黑体" | "黑體") || n.eq_ignore_ascii_case("SimHei") {
        Some(SIMHEI_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Ubuntu") {
        Some(UBUNTU_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Avenir Next LT Pro") {
        Some(AVENIR_NEXT_LT_PRO_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Avenir Next LT Pro Light") {
        Some(AVENIR_NEXT_LT_PRO_LIGHT_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Avenir Next LT Pro Demi")
        || n.eq_ignore_ascii_case("Avenir Next LT Pro DemiBold")
    {
        Some(AVENIR_NEXT_LT_PRO_DEMI_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Fira Sans") {
        Some(FIRA_SANS_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Fira Sans Light") {
        Some(FIRA_SANS_LIGHT_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Fira Sans Medium") {
        Some(FIRA_SANS_MEDIUM_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Fira Sans SemiBold") {
        Some(FIRA_SANS_SEMIBOLD_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Tenorite") {
        Some(TENORITE_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Tenorite Display") {
        Some(TENORITE_DISPLAY_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Perpetua") {
        Some(PERPETUA_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Arial Nova") {
        Some(ARIAL_NOVA_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Baskerville Old Face") {
        Some(BASKERVILLE_OLD_FACE_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("EB Garamond") {
        Some(EB_GARAMOND_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Amasis MT Pro") {
        Some(AMASIS_MT_PRO_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Univers") {
        Some(UNIVERS_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("BIZ UDPGothic")
        || n.eq_ignore_ascii_case("BIZ-UDPGothic")
        || n == "BIZ UDPゴシック"
        || n.eq_ignore_ascii_case("BIZ UDPゴシック (embedded metrics)")
    {
        Some(BIZ_UDP_GOTHIC_FAMILY_ID)
    } else if n.eq_ignore_ascii_case("Cascadia Mono") {
        Some(38)
    } else if matches!(n, "宋体" | "宋體" | "新宋体" | "新宋體")
        || n.eq_ignore_ascii_case("NSimSun")
    {
        Some(45)
    } else if matches!(n, "微软雅黑" | "微軟雅黑") {
        Some(46)
    } else if matches!(n, "游ゴシック") {
        Some(YU_GOTHIC_FAMILY_ID)
    } else if matches!(n, "等线" | "等線") {
        Some(48)
    } else if matches!(n, "新細明體" | "新细明体" | "細明體") || n.eq_ignore_ascii_case("MingLiU") {
        Some(PMINGLIU_FAMILY_ID)
    } else if matches!(n, "游明朝") {
        Some(52)
    } else if matches!(n, "メイリオ") || n.eq_ignore_ascii_case("Meiryo-Bold") {
        Some(53)
    } else if matches!(n, "굴림") || n.eq_ignore_ascii_case("GulimChe") {
        Some(55)
    } else {
        OFFICE_FAMILIES
            .iter()
            .position(|family| n.eq_ignore_ascii_case(family))
            .map(|index| OFFICE_FIRST_ID + index as u8)
    }
}

#[derive(Clone, Copy)]
struct ProfileView {
    table: &'static [u8],
    upem: u16,
    asc: i16,
    desc: i16,
    cap_h: i16,
    x_h: i16,
    win_asc: u16,
    win_desc: u16,
    word_single: u16,
    mono_adv: u16,
    cjk_adv: u16,
    num_segs: u16,
    seg_dir_off: usize,
}

#[inline]
fn profile_u16(table: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([table[off], table[off + 1]])
}

#[inline]
fn profile_i16(table: &[u8], off: usize) -> i16 {
    profile_u16(table, off).cast_signed()
}

#[inline]
fn profile_u32(table: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([table[off], table[off + 1], table[off + 2], table[off + 3]])
}

fn find_profile_in_table(
    table: &'static [u8],
    fam_id: u8,
    bold: bool,
    italic: bool,
) -> Option<ProfileView> {
    if table.len() < HDR_SIZE || &table[0..4] != b"DCMM" {
        return None;
    }
    let num_profiles = profile_u16(table, 6) as usize;
    let target_style = (if bold { 1u8 } else { 0u8 }) | (if italic { 2u8 } else { 0u8 });
    let fallbacks = [
        target_style,
        if bold { 1 } else { 0 },
        if italic { 2 } else { 0 },
        0,
    ];
    for wanted in fallbacks {
        for i in 0..num_profiles {
            let off = HDR_SIZE + i * PROF_HDR_SIZE;
            if off + PROF_HDR_SIZE > table.len() {
                break;
            }
            if table[off] == fam_id && table[off + 1] == wanted {
                return Some(ProfileView {
                    table,
                    upem: profile_u16(table, off + 4),
                    asc: profile_i16(table, off + 6),
                    desc: profile_i16(table, off + 8),
                    cap_h: profile_i16(table, off + 10),
                    x_h: profile_i16(table, off + 12),
                    win_asc: profile_u16(table, off + 14),
                    win_desc: profile_u16(table, off + 16),
                    word_single: profile_u16(table, off + 18),
                    mono_adv: profile_u16(table, off + 20),
                    cjk_adv: profile_u16(table, off + 22),
                    num_segs: profile_u16(table, off + 24),
                    seg_dir_off: profile_u32(table, off + 26) as usize,
                });
            }
        }
    }
    None
}

fn find_profile(fam_id: u8, bold: bool, italic: bool) -> Option<ProfileView> {
    let table = match fam_id {
        LATO_FAMILY_ID => LATO_TABLE_BYTES,
        OPEN_SANS_FAMILY_ID | OPEN_SANS_SEMIBOLD_FAMILY_ID => OPEN_SANS_TABLE_BYTES,
        ARIAL_BLACK_FAMILY_ID..=SIMHEI_FAMILY_ID => EXT_TABLE_BYTES,
        UBUNTU_FAMILY_ID..=ARIAL_NOVA_FAMILY_ID => EXT2_TABLE_BYTES,
        BASKERVILLE_OLD_FACE_FAMILY_ID | EB_GARAMOND_FAMILY_ID | AMASIS_MT_PRO_FAMILY_ID => {
            EXT3_TABLE_BYTES
        }
        UNIVERS_FAMILY_ID | BIZ_UDP_GOTHIC_FAMILY_ID => PROPORTIONAL_TABLE_BYTES,
        OFFICE_FIRST_ID.. => OFFICE_TABLE_BYTES,
        _ => TABLE_BYTES,
    };
    let mut prof = find_profile_in_table(table, fam_id, bold, italic)?;
    // Open Sans uses OS/2 sTypoAscender=1567 and sTypoDescender=-492 (upem=2048);
    // the prebuilt table stores winAscent/winDescent (2189/-600), which inflates
    // Typst's sTypo ascender/descender box and collapses paragraph leading.
    if matches!(fam_id, OPEN_SANS_FAMILY_ID | OPEN_SANS_SEMIBOLD_FAMILY_ID)
        && prof.upem == 2048
        && prof.asc == 2189
        && prof.desc == -600
    {
        prof.asc = 1567;
        prof.desc = -492;
    }
    Some(prof)
}

fn lookup_ext_supplement_adv(fam_id: u8, bold: bool, italic: bool, c: char) -> Option<(u16, u16)> {
    let table = if matches!(fam_id, 23..=25) {
        EXT_TABLE_BYTES
    } else if matches!(fam_id, 21 | 32 | YU_GOTHIC_FAMILY_ID | UBUNTU_FAMILY_ID) {
        EXT3_TABLE_BYTES
    } else {
        return None;
    };
    let prof = find_profile_in_table(table, fam_id, bold, italic)?;
    if prof.upem == 0 {
        return None;
    }
    let adv = lookup_profile_cp_adv(&prof, c)?;
    Some((adv, prof.upem))
}

fn baskerville_latin_fallback(
    bold: bool,
    italic: bool,
    c: char,
) -> Option<(ProfileView, u16)> {
    let profile = find_profile_in_table(EXT3_TABLE_BYTES, BASKERVILLE_LATIN_FALLBACK_ID, bold, italic)?;
    let advance = lookup_profile_cp_adv(&profile, c)?;
    Some((profile, advance))
}

#[inline]
fn is_cjk_fullwidth(c: char) -> bool {
    let u = c as u32;
    (0x3000..=0x30FF).contains(&u)
        || (0x3400..=0x4DBF).contains(&u)
        || (0x4E00..=0x9FFF).contains(&u)
        || (0xAC00..=0xD7AF).contains(&u)
        || (0xF900..=0xFAFF).contains(&u)
        || (0xFF01..=0xFF60).contains(&u)
}

fn lookup_profile_cp_adv(prof: &ProfileView, c: char) -> Option<u16> {
    if matches!(
        c,
        '\u{00AD}' | '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}'
    ) {
        return None;
    }
    if prof.mono_adv > 0 {
        let u = c as u32;
        if (0x0020..=0x04FF).contains(&u) || (0x2000..=0x25FF).contains(&u) {
            return Some(prof.mono_adv);
        }
        return None;
    }
    let cp = c as u32;
    let mut lo = 0usize;
    let mut hi = prof.num_segs as usize;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let eoff = prof.seg_dir_off + mid * SEG_ENTRY_SIZE;
        let sc = profile_u32(prof.table, eoff);
        let slen = profile_u16(prof.table, eoff + 4) as u32;
        if cp < sc {
            hi = mid;
        } else if cp >= sc + slen {
            lo = mid + 1;
        } else {
            let doff = profile_u32(prof.table, eoff + 8) as usize + ((cp - sc) as usize) * 2;
            if doff + 2 <= prof.table.len() {
                let v = profile_u16(prof.table, doff);
                if v != 0xFFFF {
                    return Some(v);
                }
            }
            break;
        }
    }
    // Proportional Japanese faces have individual kana and punctuation widths
    // alongside the common em-wide advance for ideographs.
    (prof.cjk_adv > 0 && is_cjk_fullwidth(c)).then_some(prof.cjk_adv)
}

/// Sum the unkerned advances for simple Latin or Cyrillic text. A missing
/// family, style or glyph leaves line breaking to the normal layout path.
pub fn simple_word_advance(family: &str, bold: bool, italic: bool, text: &str) -> Option<f64> {
    profile_text_advance(family, bold, italic, text, |c| {
        c.is_ascii_alphabetic() || matches!(c, 'А'..='я')
    })
}

/// Sum unkerned profile advances for Latin or Cyrillic text with ASCII
/// spacing, digits and punctuation. Other scripts and missing glyphs have
/// no additive width here and use ordinary shaping.
pub fn simple_text_advance(family: &str, bold: bool, italic: bool, text: &str) -> Option<f64> {
    profile_text_advance(family, bold, italic, text, |c| {
        matches!(c, ' '..='~') || (matches!(c, '\u{0400}'..='\u{04ff}') && c.is_alphabetic())
    })
}

fn profile_text_advance(
    family: &str,
    bold: bool,
    italic: bool,
    text: &str,
    supported: impl Fn(char) -> bool,
) -> Option<f64> {
    let profile = find_profile(family_id(family)?, bold, italic)?;
    if profile.upem == 0 || text.is_empty() {
        return None;
    }
    let width = text.chars().try_fold(0.0, |acc, c| {
        if !supported(c) {
            return None;
        }
        Some(acc + f64::from(lookup_profile_cp_adv(&profile, c)?))
    })?;
    Some(width / f64::from(profile.upem))
}

/// Возвращает вертикальные OS/2 + hhea метрики шрифта из таблицы `DCMM`.
pub fn lookup_vertical_metrics(
    family: &str,
    bold: bool,
    italic: bool,
) -> Option<ProfileVertMetrics> {
    let fid = family_id(family)?;
    let prof = find_profile(fid, bold, italic)?;
    let up = prof.upem as f64;
    if up <= 0.0 {
        return None;
    }
    let asc_r = prof.asc as f64 / up;
    let desc_r = (prof.desc as f64).abs() / up;
    Some(ProfileVertMetrics {
        word_single_ratio: prof.word_single as f64 / up,
        typst_box_ratio: (prof.asc as f64 - prof.desc as f64) / up,
        ascent_ratio: asc_r,
        descent_ratio: desc_r,
        win_ascent_ratio: prof.win_asc as f64 / up,
        win_descent_ratio: prof.win_desc as f64 / up,
        cap_height_ratio: prof.cap_h as f64 / up,
        x_height_ratio: prof.x_h as f64 / up,
    })
}

// Match additional profiles to the substitute families they were measured for.
// Some native weight faces share the shorter Typst WWS family name.
fn matches_office_substitute(family: u8, actual: &str) -> bool {
    if family == PMINGLIU_FAMILY_ID && actual.eq_ignore_ascii_case("Noto Serif TC") {
        return true;
    }
    let substitutes: &[&str] = match family {
        18 => &[
            "Intos",
            "Carlito OpenText",
            "Carlito",
            "Liberation Sans",
            "DejaVu Sans",
        ],
        19 => &[
            "Intos Display",
            "Intos",
            "Carlito OpenDisplay",
            "Carlito",
            "Liberation Sans",
            "DejaVu Sans",
        ],
        20 => &[
            "Intos Narrow",
            "Intos",
            "Carlito OpenNarrow",
            "Liberation Sans Narrow",
            "Carlito",
            "Liberation Sans",
            "DejaVu Sans",
        ],
        21 => &[
            "Caladea OpenSerif",
            "Caladea",
            "Liberation Serif",
            "DejaVu Serif",
        ],
        33 | 41 => &["Caladea", "Liberation Serif", "DejaVu Serif"],
        22 => &["Linux Libertine G", "Liberation Serif", "DejaVu Serif"],
        23..=27 => &[
            "Carlito OpenSegoeUI",
            "Carlito",
            "Liberation Sans",
            "DejaVu Sans",
        ],
        32 | 34..=37 | 39 | 40 | 43 | 44 | 49 => {
            &["Carlito", "Liberation Sans", "DejaVu Sans"]
        }
        28 | 31 | 42 => &["Liberation Serif", "DejaVu Serif", "Caladea", "Libertinus Serif"],
        29 => &["Liberation Sans Narrow", "Liberation Sans", "Carlito", "DejaVu Sans"],
        30 | 45..=48 | 50..=55 => &[
            "",
            "Noto Sans SC",
            "Noto Sans JP",
            "Noto Sans TC",
            "Noto Sans KR",
            "SimSun",
            "Microsoft YaHei",
            "MS Gothic",
            "Yu Gothic",
            "Microsoft JhengHei",
            "Malgun Gothic",
            "Times New Roman",
            "Arial",
            "Calibri",
            "Segoe UI",
            "DejaVu Sans",
            "DejaVu Serif",
            "Liberation Sans",
            "Liberation Serif",
            "Carlito",
            "New Computer Modern Math",
            "Libertinus Serif",
        ],
        38 => &["Liberation Mono", "DejaVu Sans Mono"],
        56 => &[
            "",
            "Nirmala UI",
            "Noto Sans",
            "Noto Sans Devanagari",
            "Lohit Devanagari",
            "New Computer Modern Math",
            "DejaVu Sans",
            "Liberation Serif",
            "Liberation Sans",
            "Carlito",
        ],
        OPEN_SANS_FAMILY_ID | OPEN_SANS_SEMIBOLD_FAMILY_ID => {
            &["Arial", "Liberation Sans", "DejaVu Sans", "Carlito"]
        }
        ARIAL_BLACK_FAMILY_ID => &["Liberation Sans", "Carlito", "DejaVu Sans"],
        EBRIMA_FAMILY_ID => &["Carlito", "Liberation Sans", "DejaVu Sans", "Liberation Serif"],
        APTOS_LIGHT_FAMILY_ID | APTOS_SEMIBOLD_FAMILY_ID | APTOS_EXTRABOLD_FAMILY_ID => &[
            "Intos",
            "Carlito OpenText",
            "Carlito",
            "Liberation Sans",
            "DejaVu Sans",
            "Liberation Serif",
        ],
        KAITI_FAMILY_ID | FANGSONG_FAMILY_ID => &[
            "",
            "Noto Sans SC",
            "Noto Sans JP",
            "Noto Sans TC",
            "Noto Sans KR",
            "Times New Roman",
            "Arial",
            "Calibri",
            "Segoe UI",
            "DejaVu Sans",
            "DejaVu Serif",
            "Liberation Sans",
            "Liberation Serif",
            "Carlito",
            "New Computer Modern Math",
            "Libertinus Serif",
        ],
        MS_PGOTHIC_FAMILY_ID
        | MS_UI_GOTHIC_FAMILY_ID
        | MS_PMINCHO_FAMILY_ID
        | SIMHEI_FAMILY_ID => &[
            "",
            "Noto Sans SC",
            "Noto Sans JP",
            "Noto Sans TC",
            "Noto Sans KR",
            "SimSun",
            "Microsoft YaHei",
            "MS Gothic",
            "Yu Gothic",
            "Microsoft JhengHei",
            "Malgun Gothic",
            "Times New Roman",
            "Arial",
            "Calibri",
            "Segoe UI",
            "DejaVu Sans",
            "DejaVu Serif",
            "Liberation Sans",
            "Liberation Serif",
            "Carlito",
            "New Computer Modern Math",
            "Libertinus Serif",
        ],
        LUCIDA_SANS_TYPEWRITER_FAMILY_ID | LUCIDA_CONSOLE_FAMILY_ID => {
            &["Liberation Mono", "DejaVu Sans Mono"]
        }
        COLONNA_MT_FAMILY_ID => &["Liberation Serif", "Caladea", "DejaVu Serif"],
        COMIC_SANS_MS_FAMILY_ID | IMPACT_FAMILY_ID => {
            &["Carlito", "Liberation Sans", "DejaVu Sans"]
        }
        OPEN_SANS_LIGHT_FAMILY_ID => &["Arial", "Liberation Sans", "DejaVu Sans", "Carlito"],
        UBUNTU_FAMILY_ID
        | FIRA_SANS_FAMILY_ID
        | FIRA_SANS_LIGHT_FAMILY_ID
        | FIRA_SANS_MEDIUM_FAMILY_ID
        | FIRA_SANS_SEMIBOLD_FAMILY_ID
        | ARIAL_NOVA_FAMILY_ID => &["Arial", "Liberation Sans", "Carlito", "DejaVu Sans"],
        AVENIR_NEXT_LT_PRO_FAMILY_ID
        | AVENIR_NEXT_LT_PRO_LIGHT_FAMILY_ID
        | AVENIR_NEXT_LT_PRO_DEMI_FAMILY_ID
        | TENORITE_FAMILY_ID
        | TENORITE_DISPLAY_FAMILY_ID => {
            &["Calibri", "Carlito", "Liberation Sans", "DejaVu Sans", "Arial"]
        }
        PERPETUA_FAMILY_ID => &["Liberation Serif", "Caladea", "DejaVu Serif", "Times New Roman"],
        BASKERVILLE_OLD_FACE_FAMILY_ID | AMASIS_MT_PRO_FAMILY_ID => {
            &["Liberation Serif", "Caladea", "DejaVu Serif", "Times New Roman"]
        }
        EB_GARAMOND_FAMILY_ID => &[
            "Linux Libertine G",
            "Liberation Serif",
            "DejaVu Serif",
            "Times New Roman",
        ],
        UNIVERS_FAMILY_ID => &["Calibri", "Arial", "Times New Roman", "Carlito", "Liberation Sans", "DejaVu Sans"],
        BIZ_UDP_GOTHIC_FAMILY_ID => &[
            "",
            "Noto Sans JP",
            "Yu Gothic",
            "MS Gothic",
            "MS PGothic",
            "Times New Roman",
            "Arial",
            "Calibri",
            "Carlito",
            "Liberation Sans",
            "Liberation Serif",
            "DejaVu Sans",
        ],
        _ => return family < OFFICE_FIRST_ID,
    };
    substitutes.iter().any(|name| actual.eq_ignore_ascii_case(name))
}

// Adobe/Microsoft Symbol (platform 3, encoding 0) hmtx advances at 2048 upem
// for byte codes 0x20..=0xFF (0xFFFF = unmapped).
const SYMBOL_UPEM: f64 = 2048.0;
const SYMBOL_ADVANCES: [u16; 224] = [
    /* 0x20 */  512,  682, 1460, 1024, 1124, 1706, 1593,  899,  682,  682, 1024, 1124,  512, 1124,  512,  569,
    /* 0x30 */ 1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024, 1024,  569,  569, 1124, 1124, 1124,  909,
    /* 0x40 */ 1124, 1479, 1366, 1479, 1253, 1251, 1563, 1235, 1479,  682, 1292, 1479, 1405, 1821, 1479, 1479,
    /* 0x50 */ 1573, 1518, 1139, 1212, 1251, 1413,  899, 1573, 1321, 1628, 1251,  682, 1767,  682, 1348, 1024,
    /* 0x60 */ 1024, 1292, 1124, 1124, 1012,  899, 1067,  842, 1235,  674, 1235, 1124, 1124, 1180, 1067, 1124,
    /* 0x70 */ 1124, 1067, 1124, 1235,  899, 1180, 1460, 1405, 1010, 1405, 1012,  983,  410,  983, 1124, 0xFFFF,
    /* 0x80 */ 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF,
    /* 0x90 */ 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF,
    /* 0xA0 */ 0xFFFF, 1270,  506, 1124,  342, 1460, 1024, 1542, 1542, 1542, 1542, 2134, 2021, 1235, 2021, 1235,
    /* 0xB0 */  819, 1124,  842, 1124, 1124, 1460, 1012,  942, 1124, 1124, 1124, 1124, 2048, 1235, 2048, 1348,
    /* 0xC0 */ 1686, 1405, 1628, 2021, 1573, 1573, 1686, 1573, 1573, 1460, 1460, 1460, 1460, 1460, 1460, 1460,
    /* 0xD0 */ 1573, 1460, 1618, 1618, 1823, 1686, 1124,  512, 1460, 1235, 1235, 2134, 2021, 1235, 2021, 1235,
    /* 0xE0 */ 1012,  674, 1618, 1618, 1610, 1460,  786,  786,  786,  786,  786,  786, 1012, 1012, 1012, 1012,
    /* 0xF0 */ 0xFFFF,  674,  561, 1405, 1405, 1405,  786,  786,  786,  786,  786,  786, 1012, 1012, 1012, 0xFFFF,
];

/// Translates a Microsoft Symbol PUA scalar (`U+F020..=U+F0FE`) to its standard Unicode
/// equivalent so Open fonts without legacy Symbol PUA cmaps render readable glyphs.
pub fn symbol_pua_to_unicode(c: char) -> Option<char> {
    let u = c as u32;
    if !(0xF020..=0xF0FE).contains(&u) {
        return None;
    }
    let b = (u - 0xF000) as u8;
    match b {
        0x20 => Some(' '),
        0x21 => Some('!'),
        0x22 => Some('∀'),
        0x23 => Some('#'),
        0x24 => Some('∃'),
        0x25 => Some('%'),
        0x26 => Some('&'),
        0x27 => Some('∋'),
        0x28 => Some('('),
        0x29 => Some(')'),
        0x2A => Some('∗'),
        0x2B => Some('+'),
        0x2C => Some(','),
        0x2D => Some('−'),
        0x2E => Some('.'),
        0x2F => Some('/'),
        0x30..=0x39 => Some(b as char),
        0x3A => Some(':'),
        0x3B => Some(';'),
        0x3C => Some('<'),
        0x3D => Some('='),
        0x3E => Some('>'),
        0x3F => Some('?'),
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
        0x5B => Some('['),
        0x5C => Some('∴'),
        0x5D => Some(']'),
        0x5E => Some('⊥'),
        0x5F => Some('_'),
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
        0x7B => Some('{'),
        0x7C => Some('|'),
        0x7D => Some('}'),
        0x7E => Some('∼'),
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
        0xD2 | 0xE2 => Some('®'),
        0xD3 | 0xE3 => Some('©'),
        0xD4 | 0xE4 => Some('™'),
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

fn symbol_advance_em(c: char) -> Option<f64> {
    let u = c as u32;
    let byte = if (0xF020..=0xF0FF).contains(&u) {
        (u - 0xF000) as u8
    } else if (0x20..=0x7E).contains(&u) {
        u as u8
    } else {
        match c {
            '∀' => 0x22, '∃' => 0x24, '∋' => 0x27, '∗' => 0x2A, '−' => 0x2D, '≅' => 0x40,
            'Α' => 0x41, 'Β' => 0x42, 'Χ' => 0x43, 'Δ' => 0x44, 'Ε' => 0x45, 'Φ' => 0x46,
            'Γ' => 0x47, 'Η' => 0x48, 'Ι' => 0x49, 'ϑ' => 0x4A, 'Κ' => 0x4B, 'Λ' => 0x4C,
            'Μ' => 0x4D, 'Ν' => 0x4E, 'Ο' => 0x4F, 'Π' => 0x50, 'Θ' => 0x51, 'Ρ' => 0x52,
            'Σ' => 0x53, 'Τ' => 0x54, 'Υ' => 0x55, 'ς' => 0x56, 'Ω' => 0x57, 'Ξ' => 0x58,
            'Ψ' => 0x59, 'Ζ' => 0x5A, '∴' => 0x5C, '⊥' => 0x5E, 'α' => 0x61, 'β' => 0x62,
            'χ' => 0x63, 'δ' => 0x64, 'ε' => 0x65, 'φ' => 0x66, 'γ' => 0x67, 'η' => 0x68,
            'ι' => 0x69, 'ϕ' => 0x6A, 'κ' => 0x6B, 'λ' => 0x6C, 'μ' => 0x6D, 'ν' => 0x6E,
            'ο' => 0x6F, 'π' => 0x70, 'θ' => 0x71, 'ρ' => 0x72, 'σ' => 0x73, 'τ' => 0x74,
            'υ' => 0x75, 'ϖ' => 0x76, 'ω' => 0x77, 'ξ' => 0x78, 'ψ' => 0x79, 'ζ' => 0x7A,
            '∼' => 0x7E, '′' => 0xA2, '≤' => 0xA3, '∞' => 0xA5, '↔' => 0xAB, '←' => 0xAC,
            '↑' => 0xAD, '→' => 0xAE, '↓' => 0xAF, '°' => 0xB0, '±' => 0xB1, '″' => 0xB2,
            '≥' => 0xB3, '×' => 0xB4, '∝' => 0xB5, '∂' => 0xB6, '•' => 0xB7, '÷' => 0xB8,
            '≠' => 0xB9, '≡' => 0xBA, '≈' => 0xBB, '…' => 0xBC, '∅' => 0xC6, '∩' => 0xC7,
            '∪' => 0xC8, '⊃' => 0xC9, '⊇' => 0xCA, '⊄' => 0xCB, '⊂' => 0xCC, '⊆' => 0xCD,
            '∈' => 0xCE, '∉' => 0xCF, '∠' => 0xD0, '∇' => 0xD1, '∏' => 0xD5, '√' => 0xD6,
            '⋅' => 0xD7, '¬' => 0xD8, '∧' => 0xD9, '∨' => 0xDA, '⇔' => 0xDB, '⇐' => 0xDC,
            '⇑' => 0xDD, '⇒' => 0xDE, '⇓' => 0xDF, '◊' => 0xE0, '⟨' => 0xE1, '∑' => 0xE5,
            '⟩' => 0xF1, '∫' => 0xF2,
            _ => return None,
        }
    };
    let adv = SYMBOL_ADVANCES.get((byte as usize).checked_sub(0x20)?).copied()?;
    (adv != 0xFFFF).then(|| adv as f64 / SYMBOL_UPEM)
}

/// Возвращает `true`, если фактически загруженный шрифт является открытым MATH-шрифтом-заменителем
/// (например, при системном fallback математического символа из текстового абзаца на Linux).
#[inline]
fn is_open_math_font(actual_family: &str) -> bool {
    !actual_family.eq_ignore_ascii_case("Cambria Math")
        && (actual_family.contains("Math") || actual_family.contains("math"))
}

/// Returns `true` for non-RTL, non-CJK, non-Devanagari mathematical, technical,
/// superscript/subscript, or geometric symbols whose fallback into DejaVu Serif
/// or DejaVu Sans should keep the requested Latin/Cyrillic face's vertical edges.
#[inline]
pub fn is_dejavu_fallback_symbol(c: char) -> bool {
    let u = c as u32;
    (0x2070..=0x27FF).contains(&u) || (0x2900..=0x2BFF).contains(&u)
}

/// Returns `true` for standard Latin, Cyrillic, general punctuation, and currency
/// code points that may be omitted from compact Office width segments while still
/// belonging to the requested Latin/Cyrillic face's vertical line box.
#[inline]
fn is_latin_text_edge_char(c: char) -> bool {
    let u = c as u32;
    (0x00A0..=0x024F).contains(&u)
        || (0x0400..=0x04FF).contains(&u)
        || (0x2000..=0x206F).contains(&u)
        || (0x20A0..=0x20CF).contains(&u)
        || matches!(u, 0x2116 | 0x2122)
}

#[inline]
fn is_ms_gothic_square_symbol(c: char) -> bool {
    matches!(c, '\u{203B}' | '\u{25FB}' | '\u{25FC}' | '\u{2610}' | '\u{25CB}')
}

/// Returns `true` for East Asian circled numerals, enclosed forms, and geometric
/// symbols that are fullwidth (1.0em) in Windows CJK faces while Open fallback
/// faces (Carlito, DejaVu, Liberation) paint them at non-1.0em widths.
#[inline]
fn is_cjk_fullwidth_symbol(fid: u8, c: char) -> bool {
    if matches!(
        c,
        '\u{203B}'
            | '\u{2460}'..='\u{2487}'
            | '\u{3000}'
            | '\u{3007}'
            | '\u{3012}'
            | '\u{3200}'..='\u{33FF}'
            | '\u{FE30}'..='\u{FE4F}'
    ) {
        return true;
    }
    // Proportional UI CJK faces (Malgun Gothic, MS JhengHei, MS YaHei, DengXian)
    // keep narrower ~0.6em geometric shapes; classic print CJK faces (MS Mincho,
    // MS Gothic, SimSun, Yu Gothic, Yu Mincho, Meiryo, PMingLiU, KaiTi, FangSong,
    // SimHei, Gulim) assign full 1.0em advances to geometric/arrow symbols.
    if !matches!(fid, 13 | 14 | 46 | 48) {
        return matches!(
            c,
            '\u{00B1}'
                | '\u{00D7}'
                | '\u{00F7}'
                | '\u{2190}'..='\u{2193}'
                | '\u{25A0}'
                | '\u{25A1}'
                | '\u{25B2}'
                | '\u{25B3}'
                | '\u{25BC}'
                | '\u{25BD}'
                | '\u{25C6}'
                | '\u{25C7}'
                | '\u{25CB}'
                | '\u{25CE}'
                | '\u{25CF}'
                | '\u{25FB}'
                | '\u{25FC}'
                | '\u{2605}'
                | '\u{2606}'
                | '\u{2610}'
        );
    }
    false
}

/// Возвращает эталонный `x_advance` в `Em` при подмене запрошенного шрифта `requested_family`
/// на открытый шрифт `actual_family`. На системе с оригинальным шрифтом возвращает `None`.
pub fn lookup_text_advance_em(
    requested_family: &str,
    actual_family: &str,
    bold: bool,
    italic: bool,
    c: char,
) -> Option<f64> {
    // The reference width tables have no Arabic or Hebrew shaping profiles.
    // Keep the advances Rustybuzz has assigned to these script clusters.
    if same_family(requested_family, actual_family) || is_arabic_or_hebrew_script(c) {
        return None;
    }
    let fid = family_id(requested_family)?;
    if !matches_office_substitute(fid, actual_family) {
        return None;
    }
    if fid == 15 {
        if let Some(adv) = symbol_advance_em(c) {
            return Some(adv);
        }
    }
    if fid == 16 {
        // Cambria Math в текстовом потоке (MATH_FB_CHARS, U+1D400..1D7FF и т.д.).
        if let Some(mg) = lookup_cambria_math_glyph_em(c) {
            return Some(mg.x_advance);
        }
    }
    let prof = find_profile(fid, bold, italic)?;
    if prof.upem == 0 {
        return None;
    }
    // Keep Baskerville's native space normalization when shaping a substitute.
    // Its hmtx NBSP is wider than the ordinary space used by the native path.
    let c = if fid == BASKERVILLE_OLD_FACE_FAMILY_ID && c == '\u{00A0}' { ' ' } else { c };
    if let Some(adv) = lookup_profile_cp_adv(&prof, c) {
        return Some(adv as f64 / prof.upem as f64);
    }
    if let Some((adv, upem)) = lookup_ext_supplement_adv(fid, bold, italic, c) {
        return Some(adv as f64 / upem as f64);
    }
    if fid == BASKERVILLE_OLD_FACE_FAMILY_ID
        && let Some((fallback, advance)) = baskerville_latin_fallback(bold, italic, c)
    {
        return Some(f64::from(advance) / f64::from(fallback.upem));
    }
    // Typographic hyphen / NBSP / figure-dash width fallbacks when omitted from
    // compact Office width tables.
    if let Some(alias) = match c {
        '\u{2010}' | '\u{2011}' => Some('-'),
        '\u{00A0}' => Some(' '),
        '\u{2012}' => Some('\u{2013}'),
        _ => None,
    } {
        if let Some(adv) = lookup_profile_cp_adv(&prof, alias) {
            return Some(adv as f64 / prof.upem as f64);
        }
    }
    if prof.cjk_adv > 0 && is_cjk_fullwidth_symbol(fid, c) {
        return Some(prof.cjk_adv as f64 / prof.upem as f64);
    }
    if is_open_math_font(actual_family) {
        if let Some(mg) = lookup_cambria_math_glyph_em(c) {
            return Some(mg.x_advance);
        }
    }
    if actual_family.is_empty() && is_cjk_fullwidth(c) {
        return Some(1.0);
    }
    None
}

/// Проверяет, имеет ли запрошенный шрифт подмену и покрывает ли символ `c` (для `nbsp_delta`).
pub fn is_text_advance_matched(
    requested_family: &str,
    actual_family: &str,
    bold: bool,
    italic: bool,
    c: char,
) -> bool {
    lookup_text_advance_em(requested_family, actual_family, bold, italic, c).is_some()
}

#[inline]
fn akrn_char_index(c: char) -> Option<usize> {
    let base = match c {
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' => 'A',
        'Ç' => 'C',
        'È' | 'É' | 'Ê' | 'Ë' => 'E',
        'Ì' | 'Í' | 'Î' | 'Ï' => 'I',
        'Ñ' => 'N',
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' => 'O',
        'Ù' | 'Ú' | 'Û' | 'Ü' => 'U',
        'Ý' => 'Y',
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
        'ç' => 'c',
        'è' | 'é' | 'ê' | 'ë' => 'e',
        'ì' | 'í' | 'î' | 'ï' => 'i',
        'ñ' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => 'o',
        'ù' | 'ú' | 'û' | 'ü' => 'u',
        'ý' | 'ÿ' => 'y',
        _ => c,
    };
    let u = base as u32;
    if (0x20..=0x7E).contains(&u) {
        Some((u - 0x20) as usize)
    } else {
        match u {
            0x2013 => Some(95),
            0x2014 => Some(96),
            0x2018 => Some(97),
            0x2019 => Some(98),
            0x201C => Some(99),
            0x201D => Some(100),
            0x2026 => Some(101),
            _ => None,
        }
    }
}

/// Возвращает парный GPOS kerning-сдвиг (в `Em`) для семейств `Aptos` / `Aptos Display` / `Aptos Narrow`
/// при рендеринге открытым шрифтом без встроенных пар Aptos (например, `Carlito` в Open 53).
/// Для нативного `Aptos` и `Intos*` (содержащего оригинальные пары Aptos) возвращает `None`.
pub fn lookup_text_kern_em(
    requested_family: &str,
    actual_family: &str,
    bold: bool,
    italic: bool,
    left: char,
    right: char,
) -> Option<f64> {
    if same_family(requested_family, actual_family)
        || actual_family.len() >= 5 && actual_family[..5].eq_ignore_ascii_case("Intos")
    {
        return None;
    }
    let fid = family_id(requested_family)?;
    if !matches_office_substitute(fid, actual_family) {
        return None;
    }
    if fid == BASKERVILLE_OLD_FACE_FAMILY_ID {
        // The original face has no pair kerning. In particular, the
        // substitute must not kern across the original font's fallback boundary.
        let both_fallback = baskerville_latin_fallback(bold, italic, left).is_some()
            && baskerville_latin_fallback(bold, italic, right).is_some();
        return (!both_fallback).then_some(0.0);
    }
    if !matches!(fid, 18..=20 | APTOS_LIGHT_FAMILY_ID..=APTOS_EXTRABOLD_FAMILY_ID) {
        return None;
    }
    // Never leak foreign Carlito/Liberation GPOS kerning onto Aptos metric-matched
    // advances when a character pair falls outside the compact AKRN alphabet.
    let (Some(li), Some(ri)) = (akrn_char_index(left), akrn_char_index(right)) else {
        return Some(0.0);
    };
    let table = OFFICE_TABLE_BYTES;
    if table.len() < HDR_SIZE || &table[0..4] != b"DCMM" {
        return None;
    }
    let akrn_off = profile_u32(table, 28) as usize;
    if akrn_off == 0 || akrn_off + 8 > table.len() || &table[akrn_off..akrn_off + 4] != b"AKRN" {
        return None;
    }
    let num_styles = table[akrn_off + 4] as usize;
    let n_alpha = table[akrn_off + 5] as usize;
    if li >= n_alpha || ri >= n_alpha || num_styles == 0 {
        return None;
    }
    let style_idx = ((if bold { 1 } else { 0 }) | (if italic { 2 } else { 0 })).min(num_styles - 1);
    let rel_off_pos = akrn_off + 8 + style_idx * 4;
    if rel_off_pos + 4 > table.len() {
        return None;
    }
    let blob_off = akrn_off + profile_u32(table, rel_off_pos) as usize;
    if blob_off + 5 + n_alpha * 2 > table.len() {
        return None;
    }
    let n_left = table[blob_off] as usize;
    let n_right = table[blob_off + 1] as usize;
    let scale = table[blob_off + 2] as i32;
    let upem = profile_u16(table, blob_off + 3) as f64;
    if upem <= 0.0 || n_left == 0 || n_right == 0 {
        return None;
    }
    let lmap_off = blob_off + 5;
    let rmap_off = lmap_off + n_alpha;
    let mat_off = rmap_off + n_alpha;
    let lc = table[lmap_off + li] as usize;
    let rc = table[rmap_off + ri] as usize;
    if lc >= n_left || rc >= n_right {
        return None;
    }
    let cell = mat_off + lc * n_right + rc;
    if cell >= table.len() {
        return None;
    }
    let q = table[cell] as i8 as i32;
    Some((q * scale) as f64 / upem)
}

/// Возвращает вертикальные границы `(top, bottom)` в `Abs` для `ShapedText::measure` при подмене
/// запрошенного MS-шрифта на открытый аналог или при системном fallback отсутствующего в открытом
/// шрифте глифа (например, `₽` U+20BD: отсутствует в Liberation Serif -> DejaVu Serif, но есть в TNR).
pub fn lookup_text_edges_em(
    requested_family: &str,
    actual_family: &str,
    bold: bool,
    italic: bool,
    c: Option<char>,
    top_edge: TopEdgeKind,
    bottom_edge: BottomEdgeKind,
) -> Option<(Option<f64>, Option<f64>)> {
    if same_family(requested_family, actual_family) {
        return None;
    }
    // The OFL David Libre regular and bold faces use hhea edges of
    // 1528 and -449 at 2048 units per em. Keep that line box when Noto
    // Sans Hebrew paints a run declared as David with default edges.
    if requested_family.eq_ignore_ascii_case("David")
        && actual_family.eq_ignore_ascii_case("Noto Sans Hebrew")
        && top_edge == TopEdgeKind::Ascender
        && bottom_edge == BottomEdgeKind::Descender
    {
        return Some((Some(1528.0 / 2048.0), Some(449.0 / 2048.0)));
    }
    if let Some(ch) = c
        && matches!(ch, '\u{0900}'..='\u{097F}')
        && !actual_family.eq_ignore_ascii_case("Mangal")
        && !requested_family.eq_ignore_ascii_case("Nirmala UI")
        && top_edge == TopEdgeKind::Ascender
        && bottom_edge == BottomEdgeKind::Descender
    {
        if let Some(prof) = find_profile(56, bold, false)
            && prof.upem > 0
        {
            let up = prof.upem as f64;
            return Some((Some(prof.asc as f64 / up), Some(-(prof.desc as f64) / up)));
        }
    }
    // Clamp tall Noto Sans CJK hhea boxes (~1.448em) when a non-CJK face falls back
    // to Noto Sans JP/SC/TC/KR for a fullwidth CJK character on Open profiles.
    if let Some(ch) = c
        && is_cjk_fullwidth(ch)
        && matches!(
            actual_family,
            "Noto Sans JP" | "Noto Sans SC" | "Noto Sans TC" | "Noto Sans KR"
        )
        && top_edge == TopEdgeKind::Ascender
        && bottom_edge == BottomEdgeKind::Descender
    {
        let fid_opt = family_id(requested_family);
        let is_cjk_req = fid_opt
            .and_then(|f| find_profile(f, bold, italic))
            .is_some_and(|p| p.cjk_adv > 0);
        if !is_cjk_req {
            let target_fid = if actual_family.eq_ignore_ascii_case("Noto Sans KR") {
                13 // Malgun Gothic
            } else {
                30 // MS Gothic / SimSun 1.0em (220/256, 36/256)
            };
            if let Some(prof) = find_profile(target_fid, false, false)
                && prof.upem > 0
            {
                let up = prof.upem as f64;
                return Some((Some(prof.asc as f64 / up), Some(-(prof.desc as f64) / up)));
            }
        }
    }
    let mut fid = family_id(requested_family)?;
    if !matches_office_substitute(fid, actual_family) {
        return None;
    }
    let mut prof = find_profile(fid, bold, italic)?;
    if prof.upem == 0 {
        return None;
    }
    // Если передан конкретный символ, подменяем вертикальные границы только если символ
    // действительно присутствует в оригинальном шрифте (или это Cambria Math / моноширинный / CJK).
    // Если символ отсутствует в текстовом шрифте и попал в открытый MATH-шрифт (системный fallback
    // на Linux, где на Windows используется Cambria Math), применяем вертикальные метрики Cambria Math.
    if let Some(ch) = c {
        let covered = if matches!(
            ch,
            '\u{00AD}' | '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}'
        ) {
            true
        } else if fid == 15 {
            symbol_advance_em(ch).is_some()
        } else if fid == 16 {
            lookup_cambria_math_glyph_em(ch).is_some()
        } else if fid == 30 && is_ms_gothic_square_symbol(ch) {
            true
        } else if prof.cjk_adv > 0 && is_cjk_fullwidth_symbol(fid, ch) {
            true
        } else {
            lookup_profile_cp_adv(&prof, ch).is_some()
                || lookup_ext_supplement_adv(fid, bold, italic, ch).is_some()
        };
        if !covered {
            if fid == BASKERVILLE_OLD_FACE_FAMILY_ID
                && let Some((fallback, _)) = baskerville_latin_fallback(bold, italic, ch)
            {
                prof = fallback;
            } else if fid != 16
                && is_open_math_font(actual_family)
                && lookup_cambria_math_glyph_em(ch).is_some()
            {
                fid = 16;
                prof = find_profile(16, false, false)?;
                if prof.upem == 0 {
                    return None;
                }
            } else if actual_family.is_empty() && is_cjk_fullwidth(ch) {
                // Fullwidth CJK-символ (напр. U+FF0C '，') при отсутствии CJK-шрифта на Linux:
                // воспроизводим вертикальные метрики системного CJK-fallback (Malgun Gothic).
                fid = 13;
                prof = find_profile(13, false, false)?;
                if prof.upem == 0 {
                    return None;
                }
            } else if (actual_family.eq_ignore_ascii_case("DejaVu Serif")
                || actual_family.eq_ignore_ascii_case("DejaVu Sans"))
                && is_dejavu_fallback_symbol(ch)
                && fid != 15
                && fid != 16
                && fid != 56
                && prof.cjk_adv == 0
            {
                // Clamp rare math, subscript/superscript, and checkbox fallback glyphs in
                // DejaVu Serif/Sans to the requested Latin/Cyrillic face's vertical edges
                // so DejaVu's taller 1.164em line box does not inflate line heights.
            } else if !actual_family.is_empty()
                && !is_open_math_font(actual_family)
                && fid != 15
                && fid != 16
                && fid != 56
                && prof.cjk_adv == 0
                && is_latin_text_edge_char(ch)
            {
                // Keep the requested Latin/Cyrillic face's vertical edges for standard
                // Latin/Cyrillic/punctuation scalars omitted from compact Office width
                // segments (e.g. non-breaking hyphen, thin space, guillemets, oe ligature).
            } else {
                return None;
            }
        }
    }

    let up = prof.upem as f64;
    let cm_bounds = if fid == 16 {
        c.and_then(lookup_cambria_math_glyph_em)
            .filter(|mg| mg.ascent > 0.0 || mg.descent > 0.0)
    } else {
        None
    };
    let top = match top_edge {
        TopEdgeKind::Ascender => Some(prof.asc as f64 / up),
        TopEdgeKind::CapHeight => Some(prof.cap_h as f64 / up),
        TopEdgeKind::XHeight => Some(prof.x_h as f64 / up),
        TopEdgeKind::Baseline => Some(0.0),
        TopEdgeKind::Bounds => Some(cm_bounds?.ascent),
        TopEdgeKind::Custom => None,
    };
    let bottom = match bottom_edge {
        BottomEdgeKind::Descender => Some(-(prof.desc as f64) / up),
        BottomEdgeKind::Baseline => Some(0.0),
        BottomEdgeKind::Bounds => Some(cm_bounds?.descent),
        BottomEdgeKind::Custom => None,
    };
    Some((top, bottom))
}

/// Эталонные числовые ступени `MathVariants` (`VerticalGlyphConstruction`:
/// `(variant_advance, horiz_advance, ascent, descent)` в `em`) из OpenType `MATH` `Cambria Math`.
/// Позволяет точно воспроизводить дискретные ступени высоты растягиваемых скобок, сумм,
/// интегралов и корней при рендере открытыми OpenType MATH шрифтами.
pub fn lookup_cambria_vert_variant_em(
    c: char,
    short_target_em: f64,
) -> Option<(f64, f64, f64, bool)> {
    // (adv_y, adv_x, ascent, descent)
    const PAREN: &[(f64, f64, f64, f64)] = &[
        (0.9268, 0.4150, 0.7056, 0.2207),
        (1.2085, 0.4492, 0.8896, 0.3184),
        (1.6499, 0.4902, 1.1108, 0.5386),
        (1.9761, 0.4941, 1.2734, 0.7021),
        (2.5503, 0.5737, 1.5610, 0.9888),
        (2.9556, 0.6094, 1.7632, 1.1919),
        (3.7173, 0.6816, 2.1445, 1.5723),
        (4.3364, 0.7334, 2.4536, 1.8823),
    ];
    const BRACKET: &[(f64, f64, f64, f64)] = &[
        (0.9316, 0.3501, 0.7075, 0.2236),
        (1.2085, 0.3560, 0.8896, 0.3184),
        (1.6411, 0.3652, 1.1064, 0.5342),
        (1.9897, 0.3789, 1.2803, 0.7090),
        (2.5244, 0.3838, 1.5479, 0.9761),
        (2.9663, 0.3989, 1.7686, 1.1973),
        (3.6680, 0.4082, 2.1191, 1.5483),
        (4.2749, 0.4214, 2.4229, 1.8516),
    ];
    const BRACE: &[(f64, f64, f64, f64)] = &[
        (0.9316, 0.3872, 0.7075, 0.2236),
        (1.2026, 0.3872, 0.8867, 0.3154),
        (1.6392, 0.4238, 1.1050, 0.5337),
        (1.9937, 0.3872, 1.2822, 0.7109),
        (2.5308, 0.4980, 1.5508, 0.9795),
        (2.9707, 0.3965, 1.7710, 1.1992),
        (3.6851, 0.5947, 2.1279, 1.5566),
        (4.2974, 0.6455, 2.4341, 1.8628),
    ];
    const BAR: &[(f64, f64, f64, f64)] = &[
        (0.9092, 0.3164, 0.6987, 0.2100),
        (1.2085, 0.3164, 0.8896, 0.3184),
        (1.6411, 0.3208, 1.1060, 0.5347),
        (1.9897, 0.3228, 1.2803, 0.7090),
        (2.5239, 0.3291, 1.5474, 0.9761),
        (2.9663, 0.3315, 1.7686, 1.1973),
        (3.6680, 0.3403, 2.1191, 1.5483),
        (4.2754, 0.3462, 2.4229, 1.8521),
    ];
    const SUM: &[(f64, f64, f64, f64)] = &[
        (0.9092, 0.7085, 0.6987, 0.2100),
        (1.1289, 1.1343, 0.8496, 0.2788),
        (1.9097, 1.3257, 1.2402, 0.6689),
        (2.8862, 2.0811, 1.7285, 1.1572),
        (4.1943, 2.8989, 2.3828, 1.8110),
    ];
    const PROD: &[(f64, f64, f64, f64)] = &[
        (0.9092, 0.8120, 0.6987, 0.2100),
        (1.1284, 1.0098, 0.8496, 0.2783),
        (1.9097, 1.5088, 1.2402, 0.6689),
        (2.8862, 2.1489, 1.7285, 1.1572),
        (4.1948, 2.9189, 2.3828, 1.8115),
    ];
    const INTEGRAL: &[(f64, f64, f64, f64)] = &[
        (1.0830, 0.5864, 0.8770, 0.2056),
        (1.3521, 0.5942, 0.9604, 0.3911),
        (2.1514, 0.8066, 1.3584, 0.7925),
        (3.2144, 1.0342, 1.8833, 1.3306),
        (4.6191, 1.3037, 2.5830, 2.0356),
    ];
    const RADICAL: &[(f64, f64, f64, f64)] = &[
        (0.9629, 0.6567, 0.9209, 0.0415),
        (1.2422, 0.7427, 0.9634, 0.2783),
        (2.2310, 0.7505, 1.4321, 0.7983),
        (3.3345, 0.7646, 1.9937, 1.3403),
        (4.4575, 0.7676, 2.5552, 1.9019),
        (5.5806, 0.7490, 3.1167, 2.4634),
    ];
    const ANGLE: &[(f64, f64, f64, f64)] = &[
        (0.9141, 0.3594, 0.7012, 0.2124),
        (1.1968, 0.3594, 0.8838, 0.3125),
        (1.9326, 0.3594, 1.2520, 0.6802),
        (2.9053, 0.3853, 1.7378, 1.1670),
        (4.2090, 0.4199, 2.3896, 1.8188),
    ];

    // (variants, has_assembly, apply_width)
    let (table, has_asm, apply_w) = match c {
        '(' | ')' => (PAREN, true, true),
        '[' | ']' => (BRACKET, true, true),
        '{' | '}' => (BRACE, true, true),
        '|' => (BAR, true, true),
        '∑' => (SUM, false, true),
        '∏' => (PROD, false, true),
        '∫' => (INTEGRAL, true, true),
        '√' => (RADICAL, true, false),
        '⟨' | '⟩' => (ANGLE, false, true),
        _ => return None,
    };
    let mut prev: Option<(f64, f64, f64, f64)> = None;
    for &(adv, ha, asc, desc) in table {
        if short_target_em <= adv {
            // Follow TeX/Word `delimiterFactor` (~90%) consistently with `math_layout.rs`:
            // keep the previous pre-designed variant for parentheses and curly braces when it
            // already covers >=90% of the fenced content height and the next step jumps further.
            if matches!(c, '(' | ')' | '{' | '}') {
                if let Some((prev_adv, prev_ha, prev_asc, prev_desc)) = prev {
                    if prev_adv >= short_target_em * 0.88
                        && (short_target_em - prev_adv) * 1.5 < (adv - short_target_em)
                    {
                        return Some((prev_ha, prev_asc, prev_desc, apply_w));
                    }
                }
            }
            return Some((ha, asc, desc, apply_w));
        }
        prev = Some((adv, ha, asc, desc));
    }
    if !has_asm {
        let &(_, ha, asc, desc) = table.last()?;
        return Some((ha, asc, desc, apply_w));
    }
    None
}

/// Эталонные вертикальные габариты `(ascent, descent)` в `em` для горизонтально растягиваемых
/// математических скобок `Cambria Math` (`⏟` U+23DF, `⏞` U+23DE).
pub fn lookup_cambria_horiz_vmetrics_em(c: char) -> Option<(f64, f64)> {
    match c {
        '⏟' => Some((-0.1777, 0.4893)),
        '⏞' => Some((0.8340, -0.5225)),
        _ => None,
    }
}

/// Бинарный поиск поглифных метрик `Cambria Math` в таблице `DCMM` (O(log N), 0 аллокаций).
pub fn lookup_cambria_math_glyph_em(c: char) -> Option<CambriaMathGlyphEm> {
    if TABLE_BYTES.len() < HDR_SIZE || &TABLE_BYTES[0..4] != b"DCMM" {
        return None;
    }
    let count = rd_u32(8) as usize;
    let base = rd_u32(12) as usize;
    if count == 0 || base + count * MATH_ENTRY_SIZE > TABLE_BYTES.len() {
        return None;
    }
    let target = c as u32;
    let mut lo = 0usize;
    let mut hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let off = base + mid * MATH_ENTRY_SIZE;
        let cp = rd_u32(off);
        if target < cp {
            hi = mid;
        } else if target > cp {
            lo = mid + 1;
        } else {
            let adv = rd_u16(off + 4) as f64 / 2048.0;
            let ital = rd_i16(off + 6) as f64 / 2048.0;
            let ymax = rd_i16(off + 8) as f64 / 2048.0;
            let ymin = rd_i16(off + 10) as f64 / 2048.0;
            return Some(CambriaMathGlyphEm {
                x_advance: adv,
                italics_correction: ital,
                ascent: ymax.max(0.0),
                descent: (-ymin).max(0.0),
            });
        }
    }
    None
}

/// Бинарный поиск полных поглифных метрик `Cambria Math` для OpenType GSUB `ssty`
/// (`ssty_level = 1` Script, `ssty_level = 2` ScriptScript), включая `x_advance`,
/// `italics_correction`, `ascent` и `descent`. При `ssty_level == 0` или отсутствии
/// `ssty`-варианта откатывается к базовому `lookup_cambria_math_glyph_em(c)`.
pub fn lookup_cambria_math_glyph_ssty_em(c: char, ssty_level: u8) -> Option<CambriaMathGlyphEm> {
    if ssty_level > 0 && TABLE_BYTES.len() >= HDR_SIZE && &TABLE_BYTES[0..4] == b"DCMM" {
        let count = rd_u32(16) as usize;
        let base = rd_u32(20) as usize;
        if count > 0 && base + count * SSTY_ENTRY_SIZE <= TABLE_BYTES.len() {
            let target = c as u32;
            let mut lo = 0usize;
            let mut hi = count;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let off = base + mid * SSTY_ENTRY_SIZE;
                let cp = rd_u32(off);
                if target < cp {
                    hi = mid;
                } else if target > cp {
                    lo = mid + 1;
                } else {
                    let foff = if ssty_level >= 2 { off + 12 } else { off + 4 };
                    let adv = rd_u16(foff);
                    if adv > 0 {
                        let ital = rd_i16(foff + 2) as f64 / 2048.0;
                        let ymax = rd_i16(foff + 4) as f64 / 2048.0;
                        let ymin = rd_i16(foff + 6) as f64 / 2048.0;
                        return Some(CambriaMathGlyphEm {
                            x_advance: adv as f64 / 2048.0,
                            italics_correction: ital,
                            ascent: ymax.max(0.0),
                            descent: (-ymin).max(0.0),
                        });
                    }
                    break;
                }
            }
        }
    }
    lookup_cambria_math_glyph_em(c).or_else(|| {
        // Combining accents lie wholly above the baseline. Keep the
        // signed lower edge so accent layout uses ink thickness, including
        // when the substitute font has a different mark position.
        let (y_min, y_max) = match c {
            '\u{0302}' => (1070.0, 1442.0),
            '\u{0304}' => (1188.0, 1313.0),
            _ => return None,
        };
        Some(CambriaMathGlyphEm {
            x_advance: 0.0,
            italics_correction: 0.0,
            ascent: y_max / 2048.0,
            descent: -y_min / 2048.0,
        })
    })
}

/// Бинарный поиск ширины глифа `Cambria Math` для OpenType GSUB `ssty` (`level = 1` Script,
/// `level = 2` ScriptScript).
pub fn lookup_cambria_ssty_advance_em(c: char, ssty_level: u32) -> Option<f64> {
    if ssty_level == 0 {
        return None;
    }
    let lvl = ssty_level.min(2) as u8;
    if TABLE_BYTES.len() < HDR_SIZE || &TABLE_BYTES[0..4] != b"DCMM" {
        return None;
    }
    let count = rd_u32(16) as usize;
    let base = rd_u32(20) as usize;
    if count == 0 || base + count * SSTY_ENTRY_SIZE > TABLE_BYTES.len() {
        return None;
    }
    let target = c as u32;
    let mut lo = 0usize;
    let mut hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let off = base + mid * SSTY_ENTRY_SIZE;
        let cp = rd_u32(off);
        if target < cp {
            hi = mid;
        } else if target > cp {
            lo = mid + 1;
        } else {
            let foff = if lvl >= 2 { off + 12 } else { off + 4 };
            let adv = rd_u16(foff);
            if adv > 0 {
                return Some(adv as f64 / 2048.0);
            }
            return None;
        }
    }
    None
}

/// Бинарный поиск углового математического кернинга (`MATH -> MathKernInfo`) из `Cambria Math`
/// с учетом уровня `ssty_level` (`0` = базовый глиф, `1` = Script, `2` = ScriptScript).
/// Возвращает `0.0`, если у символа в `Cambria Math` нет кернинга (чтобы не подмешивать
/// чужой кернинг открытого MATH-шрифта).
pub fn lookup_cambria_math_kern_em(c: char, ssty_level: u8, corner: MathKernCorner, height_em: f64) -> f64 {
    if TABLE_BYTES.len() < HDR_SIZE || &TABLE_BYTES[0..4] != b"DCMM" {
        return 0.0;
    }
    let count = rd_u32(24) as usize;
    let base = rd_u32(28) as usize;
    if count == 0 || base + count * KERN_ENTRY_SIZE > TABLE_BYTES.len() {
        return 0.0;
    }
    let target = (c as u32) | ((ssty_level.min(2) as u32) << 24);
    let mut lo = 0usize;
    let mut hi = count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let off = base + mid * KERN_ENTRY_SIZE;
        let cp = rd_u32(off);
        if target < cp {
            hi = mid;
        } else if target > cp {
            lo = mid + 1;
        } else {
            let corner_idx = match corner {
                MathKernCorner::TopRight => 0usize,
                MathKernCorner::TopLeft => 1,
                MathKernCorner::BottomRight => 2,
                MathKernCorner::BottomLeft => 3,
            };
            let coff = off + 4 + corner_idx * 10;
            let h0 = rd_i16(coff) as f64 / 2048.0;
            let h1 = rd_i16(coff + 2) as f64 / 2048.0;
            let v0 = rd_i16(coff + 4);
            let v1 = rd_i16(coff + 6);
            let v2 = rd_i16(coff + 8);
            let h = height_em;
            let chosen = if h <= h0 {
                v0
            } else if h <= h1 {
                v1
            } else {
                v2
            };
            return chosen as f64 / 2048.0;
        }
    }
    0.0
}

/// Возвращает `true`, если запрошена математическая гарнитура `Cambria Math`, но фактически
/// загружен открытый MATH-шрифт (например, `New Computer Modern Math`, `DejaVu Math TeX Gyre`,
/// `Libertinus Math` или `STIX Two Math`).
#[inline]
pub fn is_cambria_math_substituted(requested_first: Option<&str>, actual_family: &str) -> bool {
    requested_first.is_some_and(|r| r.eq_ignore_ascii_case("Cambria Math"))
        && !actual_family.eq_ignore_ascii_case("Cambria Math")
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dcmm_tables_and_profiles_available_without_typst() {
        assert!(TABLE_BYTES.len() >= HDR_SIZE);
        assert_eq!(&TABLE_BYTES[0..4], b"DCMM");
        assert_eq!(&OFFICE_TABLE_BYTES[0..4], b"DCMM");
        for fam in ["Times New Roman", "Calibri", "Cambria", "Arial", "Aptos", "SimSun", "Mangal"] {
            let vm = lookup_vertical_metrics(fam, false, false)
                .unwrap_or_else(|| panic!("missing vertical metrics for {fam}"));
            assert!(vm.word_single_ratio > 0.9 && vm.word_single_ratio < 2.0);
        }
        assert!(simple_text_advance("Times New Roman", false, false, "Hello").unwrap() > 1.5);
        assert!(lookup_text_advance_em("Times New Roman", "Liberation Serif", false, false, 'А').is_some());
        assert!(lookup_text_advance_em("Times New Roman", "Liberation Serif", false, false, 'ا').is_none());
        assert!(lookup_cambria_math_glyph_em('∑').is_some());
    }
}
