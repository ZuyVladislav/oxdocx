//! Metric-Matched Shaping: кроссплатформенное сопоставление числовых метрик (OpenType OS/2,
//! hmtx `x_advance` и `MATH` MathConstants) при рендеринге открытыми шрифтами-заменителями
//! (Liberation, Carlito, Caladea, New Computer Modern Math, DejaVu) в отсутствие системных шрифтов.
//!
//! Содержит ИСКЛЮЧИТЕЛЬНО компактные числовые таблицы ширин и вертикальных метрик (0 байт контуров
//! или проприетарных шрифтов, лицензия Apache-2.0). При наличии оригинального шрифта в системе
//! (`requested_family == actual_family`) немедленно возвращает `None` с нулевым влиянием на рендер.

use typst_library::layout::{Abs, Corner, Em};
use typst_library::text::{
    BottomEdge, BottomEdgeMetric, FontInstance, MathConstants, TopEdge, TopEdgeMetric,
};

static TABLE_BYTES: &[u8] = include_bytes!("metric_tables.bin");
static LATO_TABLE_BYTES: &[u8] = include_bytes!("metric_lato.bin");
const LATO_FAMILY_ID: u8 = 17;
static OPEN_SANS_TABLE_BYTES: &[u8] = include_bytes!("metric_open_sans.bin");
const OPEN_SANS_FAMILY_ID: u8 = 200;
const OPEN_SANS_SEMIBOLD_FAMILY_ID: u8 = 201;

// Satellite DCMM table (<= 32 KB) with numeric OS/2, hhea, and hmtx widths for
// additional Office Latin and CJK families without growing metric_match_office.bin.
static EXT_TABLE_BYTES: &[u8] = include_bytes!("metric_match_ext.bin");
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
static EXT2_TABLE_BYTES: &[u8] = include_bytes!("metric_match_ext2.bin");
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
static EXT3_TABLE_BYTES: &[u8] = include_bytes!("metric_match_ext3.bin");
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
static OFFICE_TABLE_BYTES: &[u8] = include_bytes!("metric_match_office.bin");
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

const HDR_SIZE: usize = 32;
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

/// Числовые метрики одного математического глифа `Cambria Math` (в `Em`).
#[derive(Debug, Clone, Copy)]
pub struct CambriaMathGlyph {
    pub x_advance: Em,
    pub italics_correction: Em,
    pub ascent: Em,
    pub descent: Em,
}

/// Эталонные числовые константы OpenType `MATH` таблицы `Cambria Math` (52 числовых параметра).
pub const CAMBRIA_MATH_CONSTANTS: MathConstants = MathConstants {
    space_width: Em::new(0.22021484),
    script_percent_scale_down: 73,
    script_script_percent_scale_down: 60,
    display_operator_min_height: Em::new(1.46484375),
    axis_height: Em::new(0.28564453),
    accent_base_height: Em::new(0.47656250),
    flattened_accent_base_height: Em::new(0.61035156),
    subscript_shift_down: Em::new(0.20410156),
    subscript_top_max: Em::new(0.37109375),
    subscript_baseline_drop_min: Em::new(0.15625000),
    superscript_shift_up: Em::new(0.36621094),
    superscript_shift_up_cramped: Em::new(0.30029297),
    superscript_bottom_min: Em::new(0.11669922),
    superscript_baseline_drop_max: Em::new(0.22460938),
    sub_superscript_gap_min: Em::new(0.14648438),
    superscript_bottom_max_with_subscript: Em::new(0.37353516),
    space_after_script: Em::new(0.04150391),
    upper_limit_gap_min: Em::new(0.06494141),
    upper_limit_baseline_rise_min: Em::new(0.24414062),
    lower_limit_gap_min: Em::new(0.06494141),
    lower_limit_baseline_drop_min: Em::new(0.60546875),
    stack_top_shift_up: Em::new(0.45898438),
    stack_top_display_style_shift_up: Em::new(0.75683594),
    stack_bottom_shift_down: Em::new(0.37597656),
    stack_bottom_display_style_shift_down: Em::new(0.66894531),
    stack_gap_min: Em::new(0.19531250),
    stack_display_style_gap_min: Em::new(0.32226562),
    fraction_numerator_shift_up: Em::new(0.58593750),
    fraction_numerator_display_style_shift_up: Em::new(0.75683594),
    fraction_denominator_shift_down: Em::new(0.50292969),
    fraction_denominator_display_style_shift_down: Em::new(0.66894531),
    fraction_numerator_gap_min: Em::new(0.06494141),
    fraction_num_display_style_gap_min: Em::new(0.12695312),
    fraction_rule_thickness: Em::new(0.06494141),
    fraction_denominator_gap_min: Em::new(0.06494141),
    fraction_denom_display_style_gap_min: Em::new(0.12695312),
    skewed_fraction_vertical_gap: Em::new(0.06494141),
    skewed_fraction_horizontal_gap: Em::new(0.39062500),
    overbar_vertical_gap: Em::new(0.16845703),
    overbar_rule_thickness: Em::new(0.06494141),
    overbar_extra_ascender: Em::new(0.06494141),
    underbar_vertical_gap: Em::new(0.16845703),
    underbar_rule_thickness: Em::new(0.06494141),
    underbar_extra_descender: Em::new(0.06494141),
    radical_vertical_gap: Em::new(0.08105469),
    radical_display_style_vertical_gap: Em::new(0.16845703),
    radical_rule_thickness: Em::new(0.06494141),
    radical_extra_ascender: Em::new(0.06494141),
    radical_kern_before_degree: Em::new(0.06494141),
    radical_kern_after_degree: Em::new(-0.31250000),
    radical_degree_bottom_raise_percent: 0.6500,
};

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

fn same_family(requested: &str, actual: &str) -> bool {
    requested.eq_ignore_ascii_case(actual)
        || super::east_asian_font::ms_japanese_family(requested).is_some_and(|family| {
            super::east_asian_font::ms_japanese_family(actual) == Some(family)
        })
}

#[inline]
fn family_id(name: &str) -> Option<u8> {
    let n = name.trim();
    if let Some(family) = super::east_asian_font::ms_japanese_family(n) {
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
    } else if n.eq_ignore_ascii_case("BIZ UDPゴシック (embedded metrics)") {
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
        KAITI_FAMILY_ID
        | FANGSONG_FAMILY_ID
        | MS_PGOTHIC_FAMILY_ID
        | MS_UI_GOTHIC_FAMILY_ID
        | MS_PMINCHO_FAMILY_ID
        | SIMHEI_FAMILY_ID => &[
            "",
            "Noto Sans SC",
            "Noto Sans JP",
            "Noto Sans TC",
            "Noto Sans KR",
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
        UNIVERS_FAMILY_ID => &["Carlito", "Liberation Sans", "DejaVu Sans"],
        BIZ_UDP_GOTHIC_FAMILY_ID => &[
            "",
            "Noto Sans JP",
            "Carlito",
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
pub(super) fn symbol_pua_to_unicode(c: char) -> Option<char> {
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

fn symbol_advance_em(c: char) -> Option<Em> {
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
    (adv != 0xFFFF).then(|| Em::new(adv as f64 / SYMBOL_UPEM))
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
pub(super) fn is_dejavu_fallback_symbol(c: char) -> bool {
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
            | '\u{2460}'..='\u{2473}'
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
pub fn lookup_text_advance(
    requested_family: &str,
    actual_family: &str,
    bold: bool,
    italic: bool,
    c: char,
) -> Option<Em> {
    use unicode_script::{Script, UnicodeScript};

    // The reference width tables have no Arabic or Hebrew shaping profiles.
    // Keep the advances Rustybuzz has assigned to these script clusters.
    if same_family(requested_family, actual_family)
        || matches!(c.script(), Script::Arabic | Script::Hebrew)
    {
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
        if let Some(mg) = lookup_cambria_math_glyph(c) {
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
        return Some(Em::new(adv as f64 / prof.upem as f64));
    }
    if let Some((adv, upem)) = lookup_ext_supplement_adv(fid, bold, italic, c) {
        return Some(Em::new(adv as f64 / upem as f64));
    }
    if fid == BASKERVILLE_OLD_FACE_FAMILY_ID
        && let Some((fallback, advance)) = baskerville_latin_fallback(bold, italic, c)
    {
        return Some(Em::new(f64::from(advance) / f64::from(fallback.upem)));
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
            return Some(Em::new(adv as f64 / prof.upem as f64));
        }
    }
    if prof.cjk_adv > 0 && is_cjk_fullwidth_symbol(fid, c) {
        return Some(Em::new(prof.cjk_adv as f64 / prof.upem as f64));
    }
    if is_open_math_font(actual_family) {
        if let Some(mg) = lookup_cambria_math_glyph(c) {
            return Some(mg.x_advance);
        }
    }
    if actual_family.is_empty() && is_cjk_fullwidth(c) {
        return Some(Em::new(1.0));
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
    lookup_text_advance(requested_family, actual_family, bold, italic, c).is_some()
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
pub fn lookup_text_kern(
    requested_family: &str,
    actual_family: &str,
    bold: bool,
    italic: bool,
    left: char,
    right: char,
) -> Option<Em> {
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
        return (!both_fallback).then_some(Em::zero());
    }
    if !matches!(fid, 18..=20 | APTOS_LIGHT_FAMILY_ID..=APTOS_EXTRABOLD_FAMILY_ID) {
        return None;
    }
    // Never leak foreign Carlito/Liberation GPOS kerning onto Aptos metric-matched
    // advances when a character pair falls outside the compact AKRN alphabet.
    let (Some(li), Some(ri)) = (akrn_char_index(left), akrn_char_index(right)) else {
        return Some(Em::zero());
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
    Some(Em::new((q * scale) as f64 / upem))
}

/// Возвращает вертикальные границы `(top, bottom)` в `Abs` для `ShapedText::measure` при подмене
/// запрошенного MS-шрифта на открытый аналог или при системном fallback отсутствующего в открытом
/// шрифте глифа (например, `₽` U+20BD: отсутствует в Liberation Serif -> DejaVu Serif, но есть в TNR).
pub fn lookup_text_edges(
    requested_family: &str,
    actual_family: &str,
    bold: bool,
    italic: bool,
    c: Option<char>,
    top_edge: TopEdge,
    bottom_edge: BottomEdge,
    size: Abs,
) -> Option<(Abs, Abs)> {
    if same_family(requested_family, actual_family) {
        return None;
    }
    // The OFL David Libre regular and bold faces use hhea edges of
    // 1528 and -449 at 2048 units per em. Keep that line box when Noto
    // Sans Hebrew paints a run declared as David with default edges.
    if requested_family.eq_ignore_ascii_case("David")
        && actual_family.eq_ignore_ascii_case("Noto Sans Hebrew")
        && matches!(top_edge, TopEdge::Metric(TopEdgeMetric::Ascender))
        && matches!(bottom_edge, BottomEdge::Metric(BottomEdgeMetric::Descender))
    {
        return Some((
            Em::new(1528.0 / 2048.0).at(size),
            Em::new(449.0 / 2048.0).at(size),
        ));
    }
    if let Some(ch) = c
        && matches!(ch, '\u{0900}'..='\u{097F}')
        && !actual_family.eq_ignore_ascii_case("Mangal")
        && !requested_family.eq_ignore_ascii_case("Nirmala UI")
        && matches!(top_edge, TopEdge::Metric(TopEdgeMetric::Ascender))
        && matches!(bottom_edge, BottomEdge::Metric(BottomEdgeMetric::Descender))
    {
        if let Some(prof) = find_profile(56, bold, false)
            && prof.upem > 0
        {
            let up = prof.upem as f64;
            return Some((
                Em::new(prof.asc as f64 / up).at(size),
                Em::new(-(prof.desc as f64) / up).at(size),
            ));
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
        && matches!(top_edge, TopEdge::Metric(TopEdgeMetric::Ascender))
        && matches!(bottom_edge, BottomEdge::Metric(BottomEdgeMetric::Descender))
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
                return Some((
                    Em::new(prof.asc as f64 / up).at(size),
                    Em::new(-(prof.desc as f64) / up).at(size),
                ));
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
            lookup_cambria_math_glyph(ch).is_some()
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
                && lookup_cambria_math_glyph(ch).is_some()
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
        c.and_then(lookup_cambria_math_glyph)
            .filter(|mg| mg.ascent > Em::zero() || mg.descent > Em::zero())
    } else {
        None
    };
    let top = match top_edge {
        TopEdge::Metric(m) => match m {
            TopEdgeMetric::Ascender => Em::new(prof.asc as f64 / up).at(size),
            TopEdgeMetric::CapHeight => Em::new(prof.cap_h as f64 / up).at(size),
            TopEdgeMetric::XHeight => Em::new(prof.x_h as f64 / up).at(size),
            TopEdgeMetric::Baseline => Abs::zero(),
            TopEdgeMetric::Bounds => cm_bounds?.ascent.at(size),
        },
        TopEdge::Length(l) => l.at(size),
    };
    let bottom = match bottom_edge {
        BottomEdge::Metric(m) => match m {
            BottomEdgeMetric::Descender => Em::new(-(prof.desc as f64) / up).at(size),
            BottomEdgeMetric::Baseline => Abs::zero(),
            BottomEdgeMetric::Bounds => cm_bounds?.descent.at(size),
        },
        BottomEdge::Length(l) => -l.at(size),
    };
    Some((top, bottom))
}

/// Эталонные числовые ступени `MathVariants` (`VerticalGlyphConstruction`:
/// `(variant_advance, horiz_advance, ascent, descent)` в `em`) из OpenType `MATH` `Cambria Math`.
/// Позволяет точно воспроизводить дискретные ступени высоты растягиваемых скобок, сумм,
/// интегралов и корней при рендере открытыми OpenType MATH шрифтами.
pub fn lookup_cambria_vert_variant(
    c: char,
    short_target_em: f64,
) -> Option<(Em, Em, Em, bool)> {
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
    for &(adv, ha, asc, desc) in table {
        if short_target_em <= adv {
            return Some((Em::new(ha), Em::new(asc), Em::new(desc), apply_w));
        }
    }
    if !has_asm {
        let &(_, ha, asc, desc) = table.last()?;
        return Some((Em::new(ha), Em::new(asc), Em::new(desc), apply_w));
    }
    None
}

/// Эталонные вертикальные габариты `(ascent, descent)` в `em` для горизонтально растягиваемых
/// математических скобок `Cambria Math` (`⏟` U+23DF, `⏞` U+23DE).
pub fn lookup_cambria_horiz_vmetrics(c: char) -> Option<(Em, Em)> {
    match c {
        '⏟' => Some((Em::new(-0.1777), Em::new(0.4893))),
        '⏞' => Some((Em::new(0.8340), Em::new(-0.5225))),
        _ => None,
    }
}

/// Бинарный поиск поглифных метрик `Cambria Math` в таблице `DCMM` (O(log N), 0 аллокаций).
pub fn lookup_cambria_math_glyph(c: char) -> Option<CambriaMathGlyph> {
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
            return Some(CambriaMathGlyph {
                x_advance: Em::new(adv),
                italics_correction: Em::new(ital),
                ascent: Em::new(ymax.max(0.0)),
                descent: Em::new((-ymin).max(0.0)),
            });
        }
    }
    None
}

/// Бинарный поиск полных поглифных метрик `Cambria Math` для OpenType GSUB `ssty`
/// (`ssty_level = 1` Script, `ssty_level = 2` ScriptScript), включая `x_advance`,
/// `italics_correction`, `ascent` и `descent`. При `ssty_level == 0` или отсутствии
/// `ssty`-варианта откатывается к базовому `lookup_cambria_math_glyph(c)`.
pub fn lookup_cambria_math_glyph_ssty(c: char, ssty_level: u8) -> Option<CambriaMathGlyph> {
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
                        return Some(CambriaMathGlyph {
                            x_advance: Em::new(adv as f64 / 2048.0),
                            italics_correction: Em::new(ital),
                            ascent: Em::new(ymax.max(0.0)),
                            descent: Em::new((-ymin).max(0.0)),
                        });
                    }
                    break;
                }
            }
        }
    }
    lookup_cambria_math_glyph(c).or_else(|| {
        // Combining accents lie wholly above the baseline. Keep the
        // signed lower edge so accent layout uses ink thickness, including
        // when the substitute font has a different mark position.
        let (y_min, y_max) = match c {
            '\u{0302}' => (1070.0, 1442.0),
            '\u{0304}' => (1188.0, 1313.0),
            _ => return None,
        };
        Some(CambriaMathGlyph {
            x_advance: Em::zero(),
            italics_correction: Em::zero(),
            ascent: Em::new(y_max / 2048.0),
            descent: Em::new(-y_min / 2048.0),
        })
    })
}

/// Бинарный поиск ширины глифа `Cambria Math` для OpenType GSUB `ssty` (`level = 1` Script,
/// `level = 2` ScriptScript).
pub fn lookup_cambria_ssty_advance(c: char, ssty_level: u32) -> Option<Em> {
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
                return Some(Em::new(adv as f64 / 2048.0));
            }
            return None;
        }
    }
    None
}

/// Бинарный поиск углового математического кернинга (`MATH -> MathKernInfo`) из `Cambria Math`
/// с учетом уровня `ssty_level` (`0` = базовый глиф, `1` = Script, `2` = ScriptScript).
/// Возвращает `Em::zero()`, если у символа в `Cambria Math` нет кернинга (чтобы не подмешивать
/// чужой кернинг открытого MATH-шрифта).
pub fn lookup_cambria_math_kern(c: char, ssty_level: u8, corner: Corner, height: Em) -> Em {
    if TABLE_BYTES.len() < HDR_SIZE || &TABLE_BYTES[0..4] != b"DCMM" {
        return Em::zero();
    }
    let count = rd_u32(24) as usize;
    let base = rd_u32(28) as usize;
    if count == 0 || base + count * KERN_ENTRY_SIZE > TABLE_BYTES.len() {
        return Em::zero();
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
                Corner::TopRight => 0usize,
                Corner::TopLeft => 1,
                Corner::BottomRight => 2,
                Corner::BottomLeft => 3,
            };
            let coff = off + 4 + corner_idx * 10;
            let h0 = rd_i16(coff) as f64 / 2048.0;
            let h1 = rd_i16(coff + 2) as f64 / 2048.0;
            let v0 = rd_i16(coff + 4);
            let v1 = rd_i16(coff + 6);
            let v2 = rd_i16(coff + 8);
            let h = height.get();
            let chosen = if h <= h0 {
                v0
            } else if h <= h1 {
                v1
            } else {
                v2
            };
            return Em::new(chosen as f64 / 2048.0);
        }
    }
    Em::zero()
}

/// Возвращает `true`, если запрошена математическая гарнитура `Cambria Math`, но фактически
/// загружен открытый MATH-шрифт (например, `New Computer Modern Math`, `DejaVu Math TeX Gyre`,
/// `Libertinus Math` или `STIX Two Math`).
#[inline]
pub fn is_cambria_math_substituted(requested_first: Option<&str>, actual_family: &str) -> bool {
    requested_first.is_some_and(|r| r.eq_ignore_ascii_case("Cambria Math"))
        && !actual_family.eq_ignore_ascii_case("Cambria Math")
}

/// Возвращает `CAMBRIA_MATH_CONSTANTS` при подмене `Cambria Math` на открытый MATH-шрифт,
/// иначе нативные `font.math()`.
#[inline]
pub fn effective_math_constants(font: &FontInstance, cambria_sub: bool) -> &MathConstants {
    if cambria_sub {
        &CAMBRIA_MATH_CONSTANTS
    } else {
        font.math()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cambria_math_combining_accents_keep_signed_ink_edges() {
        for (accent, thickness) in [('\u{0302}', 372.0), ('\u{0304}', 125.0)] {
            let glyph = lookup_cambria_math_glyph_ssty(accent, 0).unwrap();
            assert_eq!(glyph.x_advance, Em::zero());
            assert!(glyph.descent < Em::zero());
            assert_eq!(glyph.ascent + glyph.descent, Em::new(thickness / 2048.0));
        }
    }

    #[test]
    fn metric_table_header_and_size_within_150kb_budget() {
        assert!(TABLE_BYTES.len() >= HDR_SIZE);
        assert!(
            TABLE_BYTES.len() <= 150 * 1024,
            "metric_tables.bin must stay <= 150 KB, got {} bytes",
            TABLE_BYTES.len()
        );
        assert!(
            OFFICE_TABLE_BYTES.len() <= 96 * 1024,
            "metric_match_office.bin must stay <= 96 KB, got {} bytes",
            OFFICE_TABLE_BYTES.len()
        );
        assert_eq!(&TABLE_BYTES[0..4], b"DCMM");
        assert_eq!(&OFFICE_TABLE_BYTES[0..4], b"DCMM");
    }

    #[test]
    fn native_font_match_returns_none_and_open_substitute_returns_numeric_advance() {
        assert!(lookup_text_advance("Times New Roman", "Times New Roman", false, false, 'А').is_none());
        assert!(lookup_text_advance("Calibri", "Calibri", true, false, 'A').is_none());

        let adv_tnr = lookup_text_advance("Times New Roman", "Liberation Serif", false, false, 'А')
            .expect("Cyrillic A must exist in Times New Roman profile");
        assert!(adv_tnr.get() > 0.4 && adv_tnr.get() < 1.2);

        let adv_cal = lookup_text_advance("Calibri", "Carlito", false, false, 'm')
            .expect("Latin m must exist in Calibri profile");
        assert!(adv_cal.get() > 0.5 && adv_cal.get() < 1.2);

        let adv_tahoma = lookup_text_advance("Tahoma", "Liberation Sans", false, false, 'Ж')
            .expect("Cyrillic Zhe must exist in Tahoma profile");
        assert!(adv_tahoma.get() > 0.5 && adv_tahoma.get() < 1.4);
    }

    #[test]
    fn office_profiles_match_open_substitutes_and_preserve_native_faces() {
        assert!(lookup_text_advance("Aptos", "", false, false, 'A').is_none());
        assert!(lookup_text_advance("Aptos", "Calibri", false, false, 'A').is_none());
        for (family, fallback) in [
            ("Aptos", "Intos"),
            ("Aptos", "Carlito"),
            ("Aptos Display", "Intos Display"),
            ("Aptos Display", "Carlito"),
            ("Aptos Narrow", "Intos Narrow"),
            ("Aptos Narrow", "Liberation Sans Narrow"),
            ("Aptos Narrow", "Carlito"),
            ("Aptos Serif", "Caladea"),
            ("Franklin Gothic Book", "Carlito"),
            ("Franklin Gothic Demi", "Carlito"),
            ("Gadugi", "Carlito"),
            ("Cascadia Code", "Liberation Mono"),
            ("Corbel", "Carlito"),
            ("Candara", "Carlito"),
            ("Constantia", "Caladea"),
            ("Book Antiqua", "Caladea"),
            ("Palatino Linotype", "Caladea"),
            ("Garamond", "Linux Libertine G"),
            ("Segoe UI", "Carlito"),
            ("Segoe UI Light", "Carlito"),
            ("Segoe UI Semilight", "Liberation Sans"),
            ("Segoe UI Semibold", "Carlito"),
            ("Segoe UI Variable", "Carlito"),
        ] {
            for (bold, italic) in [(false, false), (true, true)] {
                assert!(lookup_text_advance(family, family, bold, italic, 'A').is_none());
                let a = lookup_text_advance(family, fallback, bold, italic, 'A').unwrap();
                assert!((0.3..0.9).contains(&a.get()), "{family}");
                let v = lookup_vertical_metrics(family, bold, italic).unwrap();
                assert!((1.0..1.6).contains(&v.word_single_ratio), "{family}");
            }
        }
        assert!(lookup_text_advance("Segoe UI Semilight", "Segoe UI", false, false, 'A').is_none());
        assert!(lookup_text_advance("Segoe UI Variable", "Carlito", false, false, 'A')
            != lookup_text_advance("Segoe UI Variable", "Carlito", true, false, 'A'));
        let aptos = lookup_vertical_metrics("Aptos", false, false).unwrap();
        assert_eq!(aptos.word_single_ratio, 2500.0 / 2048.0);
    }

    #[test]
    fn extended_office_and_cjk_profiles_match_advances_and_zwsp_edges() {
        for (family, fallback, ch) in [
            ("Century Gothic", "Carlito", 'A'),
            ("Century", "Liberation Serif", 'A'),
            ("Arial Narrow", "Liberation Sans Narrow", 'A'),
            ("Arial Narrow", "Liberation Sans", 'A'),
            ("Aptos Narrow", "Intos", 'A'),
            ("MS Gothic", "DejaVu Sans", 'A'),
            ("MS Gothic", "DejaVu Sans", '☐'),
            ("MS Gothic", "DejaVu Sans", '漢'),
            ("Bookman Old Style", "Liberation Serif", 'A'),
            ("Gill Sans MT", "Carlito", 'A'),
            ("Garamond", "Linux Libertine G", '«'),
            ("Garamond", "Linux Libertine G", 'ł'),
            ("Garamond", "Linux Libertine G", 'œ'),
            ("Garamond", "Linux Libertine G", 'ı'),
        ] {
            assert!(lookup_text_advance(family, family, false, false, ch).is_none());
            let adv = lookup_text_advance(family, fallback, false, false, ch)
                .unwrap_or_else(|| panic!("missing advance for {family}->{fallback} '{ch}'"));
            assert!(adv.get() > 0.2 && adv.get() <= 1.2, "{family} '{ch}': {}", adv.get());
        }
        // Native Windows Arial/Aptos narrow faces must not be double-adjusted.
        assert!(lookup_text_advance("Arial Narrow", "Arial", false, false, 'A').is_none());
        assert!(lookup_text_advance("Aptos Narrow", "Aptos", false, false, 'A').is_none());

        // MS Gothic ballot box U+2610 has 1.0em square advance and 1.0em line box.
        let ballot = lookup_text_advance("MS Gothic", "DejaVu Sans", false, false, '☐').unwrap();
        assert!((ballot.get() - 1.0).abs() < 1e-6);

        // Garamond Bold+Italic matches Windows GARAIT.TTF widths (narrower than Bold).
        let g_it = lookup_text_advance("Garamond", "Linux Libertine G", false, true, 'a').unwrap();
        let g_bi = lookup_text_advance("Garamond", "Linux Libertine G", true, true, 'a').unwrap();
        assert_eq!(g_it, g_bi);

        // Zero-width ignorables must not break metric-matched line edges.
        let size = Abs::pt(12.0);
        let asc = TopEdge::Metric(TopEdgeMetric::Ascender);
        let desc = BottomEdge::Metric(BottomEdgeMetric::Descender);
        let e_a = lookup_text_edges("Garamond", "Linux Libertine G", false, false, Some('a'), asc, desc, size);
        let e_zw = lookup_text_edges("Garamond", "Linux Libertine G", false, false, Some('\u{200B}'), asc, desc, size);
        assert_eq!(e_a, e_zw);
        assert!(e_zw.is_some());
    }

    #[test]
    fn localized_ms_japanese_names_select_the_same_metric_profiles() {
        for (alias, family) in [
            ("ｍｓゴシック", "MS Gothic"),
            ("ＭＳ　Ｐゴシック", "MS PGothic"),
            ("ｍｓ明朝", "MS Mincho"),
            ("ＭＳ　ｐ明朝", "MS PMincho"),
        ] {
            assert_eq!(family_id(alias), family_id(family));
            assert!(family_id(alias).is_some());
            assert!(same_family(alias, family));
        }
        assert_ne!(family_id("ＭＳゴシック"), family_id("ＭＳＰゴシック"));
        assert_ne!(family_id("ＭＳ明朝"), family_id("ＭＳＰ明朝"));
    }

    #[test]
    fn david_substitute_preserves_the_default_line_box() {
        let size = Abs::pt(13.0);
        let ascender = TopEdge::Metric(TopEdgeMetric::Ascender);
        let descender = BottomEdge::Metric(BottomEdgeMetric::Descender);
        for bold in [false, true] {
            assert_eq!(
                lookup_text_edges(
                    "David", "Noto Sans Hebrew", bold, false, Some('\u{05d0}'),
                    ascender, descender, size,
                ),
                Some((Em::new(1528.0 / 2048.0).at(size), Em::new(449.0 / 2048.0).at(size))),
            );
        }
        assert!(lookup_text_edges(
            "David", "David", false, false, None, ascender, descender, size,
        ).is_none());
        assert!(lookup_text_edges(
            "David", "Noto Sans Hebrew", false, false, None,
            TopEdge::Metric(TopEdgeMetric::Baseline), descender, size,
        ).is_none());
        assert!(lookup_text_edges(
            "Miriam", "Noto Sans Hebrew", false, false, None, ascender, descender, size,
        ).is_none());
    }

    #[test]
    fn open_math_fallback_matches_cambria_math_metrics_in_text_runs() {
        // Математический курсив '𝑘' (U+1D458) отсутствует в Times New Roman;
        // при системном fallback на New Computer Modern Math должны подставиться метрики Cambria Math.
        let adv = lookup_text_advance("Times New Roman", "New Computer Modern Math", false, false, '𝑘')
            .expect("math italic k must fall back to Cambria Math advance");
        assert!(adv.get() > 0.3 && adv.get() < 0.9);

        let edges = lookup_text_edges(
            "Times New Roman",
            "New Computer Modern Math",
            false,
            false,
            Some('𝑘'),
            TopEdge::Metric(TopEdgeMetric::Ascender),
            BottomEdge::Metric(BottomEdgeMetric::Descender),
            Abs::pt(10.0),
        )
        .expect("math italic k fallback must resolve Cambria Math vertical edges");
        assert!((edges.0.to_pt() + edges.1.to_pt() - 10.0).abs() < 0.05);

        // На Windows, где fallback идет в нативный Cambria Math, подмена не срабатывает.
        assert!(lookup_text_advance("Times New Roman", "Cambria Math", false, false, '𝑘').is_none());
    }

    #[test]
    fn cambria_math_glyphs_ssty_variants_and_kern_resolve() {
        let mg = lookup_cambria_math_glyph('∑').expect("summation glyph must exist");
        assert!(mg.x_advance.get() > 0.5);
        assert!(mg.ascent.get() > 0.5);

        let ssty1 = lookup_cambria_ssty_advance('𝑘', 1).expect("ssty level 1 must exist for math k");
        let ssty2 = lookup_cambria_ssty_advance('𝑘', 2).expect("ssty level 2 must exist for math k");
        assert!(ssty1.get() > 0.3 && ssty2.get() > 0.3);

        let paren = lookup_cambria_vert_variant('(', 1.5).expect("paren variant must exist");
        assert!(paren.1.get() > 0.7 && paren.2.get() > 0.2);

        let _k = lookup_cambria_math_kern('𝑉', 0, Corner::BottomRight, Em::new(0.2));
        let k_j1 = lookup_cambria_math_kern('𝑗', 1, Corner::TopLeft, Em::new(0.5));
        assert!(k_j1.get() < -0.05, "ssty1 math italic j must carry negative TopLeft kern");
        let mg2 = lookup_cambria_math_glyph_ssty('2', 2).expect("ssty2 digit 2 must exist");
        let mg0 = lookup_cambria_math_glyph('2').expect("base digit 2 must exist");
        assert!(mg2.ascent < mg0.ascent, "ssty2 digit 2 ascent must be lower than base");
        assert_eq!(CAMBRIA_MATH_CONSTANTS.script_percent_scale_down, 73);
        assert!(is_cambria_math_substituted(Some("Cambria Math"), "New Computer Modern Math"));
        assert!(!is_cambria_math_substituted(Some("Cambria Math"), "Cambria Math"));
    }

    #[test]
    fn vertical_metrics_cover_core_families() {
        for fam in ["Times New Roman", "Arial", "Calibri", "Cambria", "Tahoma", "Cambria Math"] {
            let vm = lookup_vertical_metrics(fam, false, false)
                .unwrap_or_else(|| panic!("vertical metrics missing for {fam}"));
            assert!(vm.word_single_ratio > 1.0 && vm.word_single_ratio < 1.5);
            assert!(vm.typst_box_ratio > 0.7 && vm.typst_box_ratio < 1.3);
        }
    }

    #[test]
    fn mono_advance_preserves_zwsp_and_cjk_while_matching_latin_cyrillic() {
        // Courier New -> Liberation Mono: ASCII/Кириллица берут 0.6em моноширинную метрику.
        let adv_s = lookup_text_advance("Courier New", "Liberation Mono", false, false, 'S')
            .expect("Latin S must resolve Courier New mono advance");
        assert!((adv_s.get() - 0.6001).abs() < 0.01, "expected ~0.60em, got {}", adv_s.get());

        // Zero-width символы и CJK не должны перезаписываться моноширинной 0.6em шириной.
        assert!(lookup_text_advance("Courier New", "Liberation Mono", false, false, '\u{200B}').is_none());
        assert!(lookup_text_advance("Courier New", "Liberation Mono", false, false, '中').is_none());
    }

    #[test]
    fn cjk_tofu_fallback_resolves_fullwidth_advance_and_malgun_gothic() {
        // При отсутствии CJK-глифа (actual_family = "") fullwidth-символы получают 1.0em.
        let comma = lookup_text_advance("Times New Roman", "", false, false, '，')
            .expect("fullwidth CJK comma tofu must resolve 1.0em");
        assert!((comma.get() - 1.0).abs() < 1e-6);

        let han = lookup_text_advance("Malgun Gothic", "", false, false, '中')
            .expect("CJK ideograph tofu must resolve 1.0em");
        assert!((han.get() - 1.0).abs() < 1e-6);

        // Профиль Malgun Gothic для латиницы/цифр на Open-Fonts.
        let adv_malgun = lookup_text_advance("Malgun Gothic", "Liberation Sans", false, false, 'A')
            .expect("Malgun Gothic Latin A must exist in DCMM v3");
        assert!(adv_malgun.get() > 0.45 && adv_malgun.get() < 0.9);
    }

    #[test]
    fn aptos_akrn_resolves_accurately_for_open_substitutes() {
        // Aptos AKRN: отрицательный кернинг пар на Carlito, None на нативном Aptos и Intos.
        let kp = lookup_text_kern("Aptos", "Carlito", false, false, 'P', '.')
            .expect("Aptos P. kern must exist on Carlito");
        assert!(kp.get() < -0.10, "expected negative P. kern, got {}", kp.get());
        let kt = lookup_text_kern("Aptos", "Carlito", false, false, 'T', 'o')
            .expect("Aptos To kern must exist on Carlito");
        assert!(kt.get() < -0.05, "expected negative To kern, got {}", kt.get());
        assert!(lookup_text_kern("Aptos", "Aptos", false, false, 'P', '.').is_none());
        assert!(lookup_text_kern("Aptos", "Intos", false, false, 'P', '.').is_none());
        assert!(lookup_text_kern("Aptos Display", "Intos Display", false, false, 'P', '.').is_none());
    }

    #[test]
    fn proportional_cjk_metrics_keep_kana_and_punctuation_advances() {
        let embedded = "BIZ UDPゴシック (embedded metrics)";
        let cjk = |c| lookup_text_advance(embedded, "Noto Sans JP", false, false, c);
        assert_eq!(cjk('漢'), Some(Em::one()));
        assert_eq!(cjk('（'), Some(Em::new(0.5)));
        assert_eq!(cjk('。'), Some(Em::new(1229.0 / 2048.0)));
        assert!(cjk('あ').is_some_and(|advance| advance < Em::one()));
        assert_eq!(lookup_vertical_metrics(embedded, false, false).unwrap().word_single_ratio, 1.0);
        assert!(lookup_text_advance("BIZ UDPGothic", "Noto Sans JP", false, false, '。').is_none());
    }

    #[test]
    fn univers_metrics_apply_to_open_substitutes_only() {
        let substitute = lookup_text_advance("Univers", "Carlito", false, false, 'a');
        assert_eq!(substitute, Some(Em::new(1139.0 / 2048.0)));
        assert!(lookup_text_advance("Univers", "Univers", false, false, 'a').is_none());
        let metrics = lookup_vertical_metrics("Univers", false, false).unwrap();
        assert_eq!(metrics.word_single_ratio, 2537.0 / 2048.0);
        assert_eq!(metrics.ascent_ratio, 1505.0 / 2048.0);
    }

    #[test]
    fn cjk_profiles_match_noto_sans_cjk_substitutes() {
        let asc = TopEdge::Metric(TopEdgeMetric::Ascender);
        let desc = BottomEdge::Metric(BottomEdgeMetric::Descender);
        let sz = Abs::pt(12.0);
        // SimSun -> Noto Sans SC must use SimSun's 1.0em vertical line box (not Noto's ~1.45em).
        let (t, b) = lookup_text_edges("SimSun", "Noto Sans SC", false, false, Some('中'), asc, desc, sz)
            .expect("SimSun edges must apply on Noto Sans SC");
        assert!(((t + b).to_pt() - 12.0).abs() < 0.05, "expected 12.0pt box, got {}", (t + b).to_pt());
        // Extended CJK families (SimSun, DengXian, PMingLiU, Meiryo, Meiryo UI, Yu Mincho, Gulim) resolve.
        for (req, sub) in [
            ("宋体", "Noto Sans SC"),
            ("等线", "Noto Sans SC"),
            ("新細明體", "Noto Sans TC"),
            ("PMingLiU", "Noto Serif TC"),
            ("Meiryo", "Noto Sans JP"),
            ("Meiryo UI", "Noto Sans JP"),
            ("Yu Mincho", "Noto Sans JP"),
            ("Gulim", "Noto Sans KR"),
        ] {
            let adv = lookup_text_advance(req, sub, false, false, '中')
                .unwrap_or_else(|| panic!("missing CJK advance for {req} -> {sub}"));
            assert!((adv.get() - 1.0).abs() < 1e-4);
        }
    }
}

#[cfg(test)]
mod lato_tests {
    use super::*;

    #[test]
    fn lato_profile_corrects_substitute_advances_and_line_box() {
        let metrics = lookup_vertical_metrics("Lato", false, false).unwrap();
        assert_eq!(metrics.word_single_ratio, 1.2);
        assert_eq!(metrics.typst_box_ratio, 1.0);
        assert_eq!(
            lookup_text_advance("Lato", "Arial", false, false, '\u{410}'),
            lookup_text_advance("Lato", "Liberation Sans", false, false, '\u{410}')
        );
        assert!(lookup_text_advance("Lato", "Arial", false, false, '\u{410}').is_some());
        assert!(lookup_text_advance("Lato", "Lato", false, false, '\u{410}').is_none());
        assert!(lookup_text_advance("Lato", "Arial", false, false, '\u{3042}').is_none());
    }

    #[test]
    fn open_sans_profile_corrects_substitute_advances_and_line_box() {
        let vm = lookup_vertical_metrics("Open Sans", false, false).unwrap();
        assert!((vm.word_single_ratio - 2789.0 / 2048.0).abs() < 1e-6);
        assert!((vm.typst_box_ratio - 2059.0 / 2048.0).abs() < 1e-6);
        assert_eq!(
            lookup_text_advance("Open Sans", "Arial", false, false, 'A'),
            lookup_text_advance("Open Sans", "Liberation Sans", false, false, 'A')
        );
        let reg_a = lookup_text_advance("Open Sans", "Arial", false, false, 'A').unwrap();
        let sb_a = lookup_text_advance("Open Sans Semibold", "Arial", false, false, 'A').unwrap();
        let bold_a = lookup_text_advance("Open Sans", "Arial", true, false, 'A').unwrap();
        assert!(reg_a < sb_a && sb_a < bold_a);
        assert!(lookup_text_advance("Open Sans", "Open Sans", false, false, 'A').is_none());
        assert!(lookup_text_advance("Open Sans", "Arial", false, false, '\u{3042}').is_none());
        let (top, bot) = lookup_text_edges(
            "Open Sans",
            "Arial",
            false,
            false,
            Some('A'),
            TopEdge::Metric(TopEdgeMetric::Ascender),
            BottomEdge::Metric(BottomEdgeMetric::Descender),
            Abs::pt(12.0),
        )
        .unwrap();
        assert!(((top + bot).to_pt() - 12.0 * (2059.0 / 2048.0)).abs() < 0.02);
    }

    #[test]
    fn mangal_devanagari_fallback_resolves_vertical_edges_and_advances() {
        let sz = Abs::pt(14.0);
        let (t, b) = lookup_text_edges(
            "Times New Roman",
            "New Computer Modern Math",
            false,
            false,
            Some('\u{0915}'),
            TopEdge::Metric(TopEdgeMetric::Ascender),
            BottomEdge::Metric(BottomEdgeMetric::Descender),
            sz,
        )
        .expect("Devanagari fallback should use Mangal vertical edges");
        assert!(((t + b).to_pt() - 23.515625).abs() < 0.05);
        assert!(lookup_text_advance("Mangal", "", false, false, '\u{0915}').is_some());
        assert!(lookup_text_edges(
            "Times New Roman",
            "Mangal",
            false,
            false,
            Some('\u{0915}'),
            TopEdge::Metric(TopEdgeMetric::Ascender),
            BottomEdge::Metric(BottomEdgeMetric::Descender),
            sz,
        )
        .is_none());
    }

    #[test]
    fn symbol_pua_and_open_segoe_substitutes_match_native_metrics() {
        assert_eq!(symbol_pua_to_unicode('\u{F020}'), Some(' '));
        assert_eq!(symbol_pua_to_unicode('\u{F0B4}'), Some('\u{00D7}'));
        assert_eq!(symbol_pua_to_unicode('\u{F061}'), Some('\u{03B1}'));
        assert!(symbol_pua_to_unicode('A').is_none());

        let sp = lookup_text_advance("Symbol", "DejaVu Serif", false, false, '\u{F020}')
            .expect("Symbol space advance");
        assert!((sp.get() - 512.0 / 2048.0).abs() < 1e-4);
        let mul = lookup_text_advance("Symbol", "DejaVu Serif", false, false, '\u{F0B4}')
            .expect("Symbol multiply advance");
        assert!((mul.get() - 1124.0 / 2048.0).abs() < 1e-4);
        assert!(lookup_text_advance("Symbol", "Symbol", false, false, '\u{F0B4}').is_none());

        let sz = Abs::pt(12.0);
        let sym_vm = lookup_vertical_metrics("Symbol", false, false).expect("Symbol vertical");
        let (st, sb) = lookup_text_edges(
            "Symbol",
            "DejaVu Serif",
            false,
            false,
            Some('\u{F0B4}'),
            TopEdge::Metric(TopEdgeMetric::Ascender),
            BottomEdge::Metric(BottomEdgeMetric::Descender),
            sz,
        )
        .expect("Symbol vertical edges");
        assert!(((st + sb).to_pt() - 12.0 * sym_vm.typst_box_ratio).abs() < 0.05);

        assert!(lookup_text_advance("Segoe UI", "Carlito OpenSegoeUI", false, false, 'A').is_some());
    }

    #[test]
    fn satellite_ext_table_header_and_size_within_32kb_budget() {
        assert!(EXT_TABLE_BYTES.len() >= HDR_SIZE);
        assert!(
            EXT_TABLE_BYTES.len() <= 32 * 1024,
            "metric_match_ext.bin must stay <= 32 KB, got {} bytes",
            EXT_TABLE_BYTES.len()
        );
        assert_eq!(&EXT_TABLE_BYTES[0..4], b"DCMM");
    }

    #[test]
    fn satellite_ext_profiles_resolve_metrics_and_advances() {
        let ab = lookup_vertical_metrics("Arial Black", false, false).unwrap();
        assert!((ab.word_single_ratio - 2888.0 / 2048.0).abs() < 1e-6);
        assert!(lookup_text_advance("Arial Black", "Liberation Sans", true, false, 'A').is_some());
        assert!(lookup_text_advance("Arial Black", "Arial Black", false, false, 'A').is_none());
        assert!(lookup_text_advance("Arial Black", "Arial", false, false, 'A').is_none());

        let eb_r = lookup_vertical_metrics("Ebrima", false, false).unwrap();
        let eb_b = lookup_vertical_metrics("Ebrima", true, false).unwrap();
        assert!((eb_r.word_single_ratio - 2781.0 / 2048.0).abs() < 1e-6);
        assert!((eb_b.word_single_ratio - 2613.0 / 2048.0).abs() < 1e-6);
        assert!(lookup_text_advance("Ebrima", "Carlito", false, false, 'A').is_some());
        assert!(lookup_text_advance("Ebrima", "Liberation Serif", false, false, 'A').is_some());
        assert!(lookup_text_advance("Ebrima", "Ebrima", false, false, 'A').is_none());

        for fam in ["Aptos Light", "Aptos SemiBold", "Aptos ExtraBold"] {
            let vm = lookup_vertical_metrics(fam, false, false).unwrap();
            assert!((vm.word_single_ratio - 2500.0 / 2048.0).abs() < 1e-6);
            assert!(lookup_text_advance(fam, "Intos", false, false, 'A').is_some());
            assert!(lookup_text_advance(fam, "Carlito", false, false, 'A').is_some());
            assert!(lookup_text_kern(fam, "Carlito", false, false, 'P', '.').is_some());
            assert!(lookup_text_kern(fam, "Intos", false, false, 'P', '.').is_none());
        }

        for (fam, alias) in [("KaiTi", "楷体"), ("FangSong", "仿宋")] {
            let vm = lookup_vertical_metrics(fam, false, false).unwrap();
            assert!((vm.word_single_ratio - 1.0).abs() < 1e-6);
            assert!((vm.ascent_ratio - 220.0 / 256.0).abs() < 1e-6);
            assert!((vm.descent_ratio - 36.0 / 256.0).abs() < 1e-6);
            let adv = lookup_text_advance(alias, "Noto Sans SC", false, false, '说').unwrap();
            assert!((adv.get() - 1.0).abs() < 1e-6);
            assert!(lookup_text_advance(fam, "SimSun", false, false, '说').is_none());
        }

        // Monospace and additional canonical Office satellite families.
        let ltype = lookup_vertical_metrics("Lucida Sans Typewriter", false, false).unwrap();
        assert!((ltype.word_single_ratio - 2406.0 / 2048.0).abs() < 1e-6);
        assert!((ltype.typst_box_ratio - 1579.0 / 2048.0).abs() < 1e-6);
        assert!(lookup_text_advance("Lucida Sans Typewriter", "Liberation Mono", false, false, 'M').is_some());
        assert!(lookup_text_advance("Lucida Console", "Liberation Mono", false, false, 'M').is_some());
        assert!(lookup_text_advance("Lucida Console", "Lucida Console", false, false, 'M').is_none());

        for (fam, sub) in [
            ("Colonna MT", "Liberation Serif"),
            ("Comic Sans MS", "Carlito"),
            ("Impact", "Liberation Sans"),
            ("Open Sans Light", "Liberation Sans"),
        ] {
            let vm = lookup_vertical_metrics(fam, false, false)
                .unwrap_or_else(|| panic!("missing vertical metrics for {fam}"));
            assert!(vm.word_single_ratio > 1.0 && vm.word_single_ratio < 1.8, "{fam}");
            let adv = lookup_text_advance(fam, sub, false, false, 'A')
                .unwrap_or_else(|| panic!("missing advance for {fam} -> {sub}"));
            assert!((0.4..1.0).contains(&adv.get()), "{fam}");
            assert!(lookup_text_advance(fam, fam, false, false, 'A').is_none());
        }

        // Proportional Japanese CJK families preserve distinct Latin widths vs MS Gothic.
        let pg_a = lookup_text_advance("MS PGothic", "Noto Sans JP", false, false, 'A').unwrap();
        let pg_i = lookup_text_advance("MS PGothic", "Noto Sans JP", false, false, 'i').unwrap();
        assert!(pg_a.get() > pg_i.get() + 0.3);
        let pm_a = lookup_text_advance("MS PMincho", "Noto Sans JP", false, false, 'A').unwrap();
        let pm_i = lookup_text_advance("MS PMincho", "Noto Sans JP", false, false, 'i').unwrap();
        assert!(pm_a.get() > pm_i.get() + 0.3);

        // SimHei uses 1.0em single-line height (256/256), distinct from SimSun (292/256).
        let sh_vm = lookup_vertical_metrics("SimHei", false, false).unwrap();
        assert!((sh_vm.word_single_ratio - 1.0).abs() < 1e-6);
        let sh_cjk = lookup_text_advance("黑体", "Noto Sans SC", false, false, '中').unwrap();
        assert!((sh_cjk.get() - 1.0).abs() < 1e-6);

        // Segoe UI Semilight supplement covers Latin-Ext-A ('œ'), guillemets, and thin space,
        // and Garamond retains its vertical line box on non-breaking hyphen (U+2011).
        let oe = lookup_text_advance("Segoe UI Semilight", "Carlito", false, false, 'œ').unwrap();
        assert!((oe.get() - 0.9243).abs() < 0.01);
        let guil = lookup_text_advance("Segoe UI Semilight", "Carlito", false, false, '«').unwrap();
        assert!((guil.get() - 0.4854).abs() < 0.01);
        let thin_sp = lookup_text_advance("Segoe UI Semilight", "Carlito", false, false, '\u{2009}').unwrap();
        assert!((thin_sp.get() - 0.2002).abs() < 0.01);
        let asc = TopEdge::Metric(TopEdgeMetric::Ascender);
        let desc = BottomEdge::Metric(BottomEdgeMetric::Descender);
        let gara_vm = lookup_vertical_metrics("Garamond", false, false).unwrap();
        let (gt, gb) = lookup_text_edges("Garamond", "Linux Libertine G", false, false, Some('\u{2011}'), asc, desc, Abs::pt(12.0))
            .expect("U+2011 on Linux Libertine G must retain Garamond vertical edges");
        assert!(((gt + gb).to_pt() - 12.0 * gara_vm.typst_box_ratio).abs() < 0.02);
        let (st, sb) = lookup_text_edges("Segoe UI Semilight", "Carlito", false, false, Some('œ'), asc, desc, Abs::pt(12.0))
            .expect("U+0153 on Carlito must retain Segoe UI Semilight vertical edges");
        let s_vm = lookup_vertical_metrics("Segoe UI Semilight", false, false).unwrap();
        assert!(((st + sb).to_pt() - 12.0 * s_vm.typst_box_ratio).abs() < 0.02);
    }

    #[test]
    fn open_cjk_substitutes_cover_newcm_math_libertinus_and_ms_gothic_symbols() {
        let asc = TopEdge::Metric(TopEdgeMetric::Ascender);
        let desc = BottomEdge::Metric(BottomEdgeMetric::Descender);
        let sz = Abs::pt(12.0);

        // Hiragana 'の' (U+306E) falling back to New Computer Modern Math gets 1.0em.
        for fam in ["MS Gothic", "MS-PGothic", "Yu Mincho", "SimSun", "KaiTi"] {
            let adv = lookup_text_advance(fam, "New Computer Modern Math", false, false, 'の')
                .unwrap_or_else(|| panic!("missing U+306E advance for {fam} -> NewCMMath"));
            assert!((adv.get() - 1.0).abs() < 1e-6);
        }
        // Reference mark '※' (U+203B) and right quote '’' (U+2019) under Libertinus Serif.
        let ref_mark = lookup_text_advance("MS Gothic", "Libertinus Serif", false, false, '※')
            .expect("U+203B must resolve 1.0em for MS Gothic on Libertinus Serif");
        assert!((ref_mark.get() - 1.0).abs() < 1e-6);
        let dx_quote = lookup_text_advance("DengXian", "Libertinus Serif", false, false, '’')
            .expect("U+2019 must resolve for DengXian on Libertinus Serif");
        assert!(dx_quote.get() > 0.15 && dx_quote.get() < 0.5);

        // MS Gothic vertical edges cover ballot boxes and squares (☐/◼/◻/○).
        for ch in ['☐', '◼', '◻', '○', '※'] {
            let (t, b) = lookup_text_edges("MS Gothic", "DejaVu Sans", false, false, Some(ch), asc, desc, sz)
                .unwrap_or_else(|| panic!("missing MS Gothic edges for {ch:?}"));
            assert!(((t + b).to_pt() - 12.0).abs() < 0.05);
        }
    }

    #[test]
    fn dejavu_fallback_symbols_clamp_vertical_edges_to_requested_latin_family() {
        let asc = TopEdge::Metric(TopEdgeMetric::Ascender);
        let desc = BottomEdge::Metric(BottomEdgeMetric::Descender);
        let sz = Abs::pt(10.5);
        let tnr_vm = lookup_vertical_metrics("Times New Roman", false, false).unwrap();
        for (actual, ch) in [
            ("DejaVu Serif", '∥'),
            ("DejaVu Serif", '⊥'),
            ("DejaVu Serif", '⟩'),
            ("DejaVu Serif", '⟨'),
            ("DejaVu Serif", 'ℏ'),
            ("DejaVu Serif", '₊'),
            ("DejaVu Sans", '≪'),
        ] {
            let (t, b) = lookup_text_edges("Times New Roman", actual, false, false, Some(ch), asc, desc, sz)
                .unwrap_or_else(|| panic!("missing clamped edges for {actual} {ch:?}"));
            assert!(((t + b).to_pt() - 10.5 * tnr_vm.typst_box_ratio).abs() < 0.02);
        }
        let arial_vm = lookup_vertical_metrics("Arial", false, false).unwrap();
        let (t, b) = lookup_text_edges("Arial", "DejaVu Sans", false, false, Some('☐'), asc, desc, Abs::pt(14.0))
            .expect("checkbox U+2610 on DejaVu Sans must clamp to Arial edges");
        assert!(((t + b).to_pt() - 14.0 * arial_vm.typst_box_ratio).abs() < 0.02);
        // Non-symbol Arabic/CJK characters must not be clamped by the Latin DejaVu branch.
        assert!(lookup_text_edges("Times New Roman", "DejaVu Sans", false, false, Some('ع'), asc, desc, sz).is_none());
    }

    #[test]
    fn satellite_ext2_table_budget_and_profiles_resolve() {
        assert!(EXT2_TABLE_BYTES.len() >= HDR_SIZE);
        assert!(
            EXT2_TABLE_BYTES.len() <= 32 * 1024,
            "metric_match_ext2.bin must stay <= 32 KB, got {} bytes",
            EXT2_TABLE_BYTES.len()
        );
        assert_eq!(&EXT2_TABLE_BYTES[0..4], b"DCMM");

        for (fam, sub) in [
            ("Ubuntu", "Liberation Sans"),
            ("Avenir Next LT Pro", "Carlito"),
            ("Avenir Next LT Pro Light", "Carlito"),
            ("Avenir Next LT Pro Demi", "Carlito"),
            ("Fira Sans", "Liberation Sans"),
            ("Fira Sans Light", "Liberation Sans"),
            ("Fira Sans Medium", "Liberation Sans"),
            ("Fira Sans SemiBold", "Liberation Sans"),
            ("Tenorite", "Carlito"),
            ("Tenorite Display", "Carlito"),
            ("Perpetua", "Liberation Serif"),
            ("Arial Nova", "Liberation Sans"),
        ] {
            let vm = lookup_vertical_metrics(fam, false, false)
                .unwrap_or_else(|| panic!("missing vertical metrics for {fam}"));
            assert!(vm.word_single_ratio > 1.0 && vm.word_single_ratio < 1.5, "{fam}");
            let adv = lookup_text_advance(fam, sub, false, false, 'A')
                .unwrap_or_else(|| panic!("missing advance for {fam} -> {sub}"));
            assert!((0.4..1.0).contains(&adv.get()), "{fam}");
            assert!(lookup_text_advance(fam, fam, false, false, 'A').is_none());
        }

        // Noto Sans JP/SC fallback for CJK ideographs under Latin families clamps
        // to the compact 1.0em MS Gothic/SimSun line box rather than Noto's 1.45em.
        let asc = TopEdge::Metric(TopEdgeMetric::Ascender);
        let desc = BottomEdge::Metric(BottomEdgeMetric::Descender);
        let (jt, jb) = lookup_text_edges("Century", "Noto Sans JP", false, false, Some('日'), asc, desc, Abs::pt(10.5))
            .expect("Noto Sans JP fallback under Century must clamp vertical edges");
        assert!(((jt + jb).to_pt() - 10.5).abs() < 0.05);
        let (st, sb) = lookup_text_edges("Times New Roman", "Noto Sans SC", false, false, Some('中'), asc, desc, Abs::pt(10.5))
            .expect("Noto Sans SC fallback under TNR must clamp vertical edges");
        assert!(((st + sb).to_pt() - 10.5).abs() < 0.05);
    }

    #[test]
    fn open_sans_stypo_aptos_latin1_kern_and_cjk_circled_symbols_match_office() {
        // Open Sans uses OS/2 sTypoAscender=1567 / sTypoDescender=-492 (1.0054em box).
        let os_vm = lookup_vertical_metrics("Open Sans", false, false).unwrap();
        assert!((os_vm.ascent_ratio - 1567.0 / 2048.0).abs() < 1e-4);
        assert!((os_vm.descent_ratio - 492.0 / 2048.0).abs() < 1e-4);
        assert!((os_vm.word_single_ratio - 2789.0 / 2048.0).abs() < 1e-4);

        // Aptos AKRN maps Latin-1 accented letters to ASCII bases and zeroes out
        // unmapped pairs so foreign Carlito GPOS kerning never leaks onto Aptos runs.
        assert_eq!(
            lookup_text_kern("Aptos", "Carlito", false, false, '\u{2019}', 'é'),
            lookup_text_kern("Aptos", "Carlito", false, false, '\u{2019}', 'e')
        );
        assert_eq!(
            lookup_text_kern("Aptos", "Carlito", false, false, 'é', 't'),
            lookup_text_kern("Aptos", "Carlito", false, false, 'e', 't')
        );
        assert_eq!(
            lookup_text_kern("Aptos", "Carlito", false, false, 'Д', 'А'),
            Some(Em::zero())
        );
        assert!(lookup_text_kern("Aptos", "Intos", false, false, 'A', 'V').is_none());

        // CJK print faces keep circled digits and geometric shapes at 1.0em.
        let asc = TopEdge::Metric(TopEdgeMetric::Ascender);
        let desc = BottomEdge::Metric(BottomEdgeMetric::Descender);
        for (fam, sub, ch) in [
            ("MS Mincho", "Carlito", '①'),
            ("MS Mincho", "Liberation Serif", '○'),
            ("MS Mincho", "DejaVu Serif", '△'),
            ("Yu Gothic", "Carlito", '⑤'),
            ("SimSun", "DejaVu Serif", '◎'),
        ] {
            let adv = lookup_text_advance(fam, sub, false, false, ch)
                .unwrap_or_else(|| panic!("expected 1.0em advance for {fam} -> {sub} {ch:?}"));
            assert!((adv.get() - 1.0).abs() < 1e-3, "{fam} {ch:?} adv={adv:?}");
            assert!(
                lookup_text_edges(fam, sub, false, false, Some(ch), asc, desc, Abs::pt(12.0)).is_some(),
                "expected vertical edges for {fam} -> {sub} {ch:?}"
            );
        }
        // Proportional UI CJK faces (MS YaHei) still keep circled digits at 1.0em,
        // without overriding narrower geometric circle widths.
        assert_eq!(lookup_text_advance("Microsoft YaHei", "Carlito", false, false, '①'), Some(Em::one()));
        assert!(lookup_text_advance("Microsoft YaHei", "Liberation Serif", false, false, '○').is_none());
    }

    #[test]
    fn satellite_ext3_table_budget_and_profiles_resolve() {
        assert!(EXT3_TABLE_BYTES.len() >= HDR_SIZE);
        assert!(
            EXT3_TABLE_BYTES.len() <= 32 * 1024,
            "metric_match_ext3.bin must stay <= 32 KB, got {} bytes",
            EXT3_TABLE_BYTES.len()
        );
        assert_eq!(&EXT3_TABLE_BYTES[0..4], b"DCMM");

        for (fam, sub) in [
            ("Baskerville Old Face", "Liberation Serif"),
            ("EB Garamond", "Linux Libertine G"),
            ("Amasis MT Pro", "Liberation Serif"),
        ] {
            let vm = lookup_vertical_metrics(fam, false, false)
                .unwrap_or_else(|| panic!("missing vertical metrics for {fam}"));
            assert!(vm.word_single_ratio > 1.0 && vm.word_single_ratio < 1.5, "{fam}");
            let adv = lookup_text_advance(fam, sub, false, false, 'A')
                .unwrap_or_else(|| panic!("missing advance for {fam} -> {sub}"));
            assert!((0.4..1.0).contains(&adv.get()), "{fam}");
            assert!(lookup_text_advance(fam, fam, false, false, 'A').is_none());
        }
        assert_eq!(
            lookup_text_advance("Amasis MT Pro", "Liberation Serif", true, false, 'A'),
            Some(Em::new(0.708)),
        );

        for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
            let advance = lookup_text_advance("Ubuntu", "Liberation Sans", bold, italic, '\u{03a9}')
                .expect("missing Ubuntu Greek advance");
            assert!((0.5..1.0).contains(&advance.get()));
            assert!(lookup_text_advance("Ubuntu", "Ubuntu", bold, italic, '\u{03a9}').is_none());
        }

        // Halfwidth katakana and arrows are not full-em East Asian glyphs.
        for bold in [false, true] {
            for ch in ['\u{ff76}', '\u{ffe9}'] {
                assert_eq!(
                    lookup_text_advance("Yu Gothic", "Carlito", bold, false, ch),
                    Some(Em::new(0.5)),
                );
                assert!(lookup_text_advance("Yu Gothic", "Yu Gothic", bold, false, ch).is_none());
            }
        }

        let family = "Baskerville Old Face";
        let substitute = "Liberation Serif";
        let size = Abs::pt(11.0);
        let ascender = TopEdge::Metric(TopEdgeMetric::Ascender);
        let descender = BottomEdge::Metric(BottomEdgeMetric::Descender);
        let edges = |ch| lookup_text_edges(
            family, substitute, false, false, Some(ch), ascender, descender, size,
        ).unwrap();
        assert_eq!(edges('g').1, Em::new(366.0 / 2048.0).at(size));
        assert_eq!(edges('\u{011f}').1, Em::new(539.0 / 2048.0).at(size));
        assert_eq!(
            lookup_text_advance(family, substitute, false, false, '\u{011f}'),
            Some(Em::new(917.0 / 2048.0)),
        );
        assert_eq!(
            lookup_text_kern(family, substitute, false, false, 'A', 'V'),
            Some(Em::zero()),
        );
        for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(
                lookup_text_advance(family, substitute, bold, italic, '\u{00A0}'),
                Some(Em::new(512.0 / 2048.0)),
            );
        }
    }
}
