//! Полный движок нумерации и маркированных списков word/numbering.xml (включая numStyleLink и pStyle).
use crate::styles::{PPr, PPrPatch, RPr, RPrPatch, StyleResolver, TabStop, document_rel_part};
use crate::xml_util::{attr_w, child_w, int_attr, is_w, onoff};
use roxmltree::{Document, Node};
use std::collections::{HashMap, HashSet};

const ROMAN_VALS: &[(i64, &str)] = &[
    (1000, "M"),
    (900, "CM"),
    (500, "D"),
    (400, "CD"),
    (100, "C"),
    (90, "XC"),
    (50, "L"),
    (40, "XL"),
    (10, "X"),
    (9, "IX"),
    (5, "V"),
    (4, "IV"),
    (1, "I"),
];

const RUS_LOWER: &str = "абвгдежзиклмнопрстуфхцчшщэюя";
const HEBREW_ALPHA: &str = "אבגדהוזחטיכלמנסעפצקרשת";
const ARABIC_ALPHA: &str = "أبتثجحخدذرزسشصضطظعغفقكلمنهوي";
const ARABIC_ABJAD: &str = "أبجدهوزحطيكلمنسعفصقرشتثخذضظغ";
const IDEOGRAPH_TRADITIONAL: &str = "甲乙丙丁戊己庚辛壬癸";
const IDEOGRAPH_ZODIAC: &str = "子丑寅卯辰巳午未申酉戌亥";
const AIUEO_FULLWIDTH: &str = "アイウエオカキクケコサシスセソタチツテトナニヌネノハヒフヘホマミムメモヤユヨラリルレロワヲン";
const AIUEO_HALFWIDTH: &str = "ｱｲｳｴｵｶｷｸｹｺｻｼｽｾｿﾀﾁﾂﾃﾄﾅﾆﾇﾈﾉﾊﾋﾌﾍﾎﾏﾐﾑﾒﾓﾔﾕﾖﾗﾘﾙﾚﾛﾜｦﾝ";
const IROHA_FULLWIDTH: &str = "イロハニホヘトチリヌルヲワカヨタレソツネナラムウヰノオクヤマケフコエテアサキユメミシヱヒモセスン";
const IROHA_HALFWIDTH: &str = "ｲﾛﾊﾆﾎﾍﾄﾁﾘﾇﾙｦﾜｶﾖﾀﾚｿﾂﾈﾅﾗﾑｳヰﾉｵｸﾔﾏｹﾌｺｴﾃｱｻｷﾕﾒﾐｼヱﾋﾓｾｽﾝ";

pub fn to_hebrew1(n: i64) -> String {
    if n <= 0 {
        return n.to_string();
    }
    const ONES: [&str; 10] = ["", "א", "ב", "ג", "ד", "ה", "ו", "ז", "ח", "ט"];
    const TENS: [&str; 10] = ["", "י", "כ", "ל", "מ", "נ", "ס", "ע", "פ", "צ"];
    const HUNDREDS: [&str; 10] = [
        "", "ק", "ר", "ש", "ת", "תק", "תר", "תש", "תת", "תתק",
    ];
    let mut out = String::new();
    let mut rem = n;
    if rem >= 1000 {
        let thousands = rem / 1000;
        if thousands < 10 {
            out.push_str(ONES[thousands as usize]);
            out.push('\'');
        } else {
            out.push_str(&to_hebrew1(thousands));
            out.push('\'');
        }
        rem %= 1000;
    }
    let h = (rem / 100) as usize;
    if h > 0 {
        out.push_str(HUNDREDS[h]);
    }
    rem %= 100;
    // Standard Hebrew gematria avoids spelling divine names (15 = טו, 16 = טז).
    match rem {
        15 => out.push_str("טו"),
        16 => out.push_str("טז"),
        _ => {
            let t = (rem / 10) as usize;
            let o = (rem % 10) as usize;
            out.push_str(TENS[t]);
            out.push_str(ONES[o]);
        }
    }
    out
}

fn to_cyclic(n: i64, alphabet: &str) -> String {
    if n <= 0 {
        return n.to_string();
    }
    let chars: Vec<char> = alphabet.chars().collect();
    let idx = ((n - 1) as usize) % chars.len();
    chars[idx].to_string()
}

fn to_enclosed_circle(n: i64) -> String {
    match n {
        1..=20 => char::from_u32(0x2460 + (n - 1) as u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| n.to_string()),
        21..=35 => char::from_u32(0x3251 + (n - 21) as u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| n.to_string()),
        36..=50 => char::from_u32(0x32B1 + (n - 36) as u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| n.to_string()),
        _ => n.to_string(),
    }
}

fn to_cjk_counting(n: i64, traditional_myriad: bool) -> String {
    if n <= 0 {
        return n.to_string();
    }
    let mut label = to_cjk_counting_native(n as u64);
    // MS-OI29500, ST_NumberFormat: between ten thousand and one
    // hundred thousand Word omits the bridging zero after the myriad.
    if (10_000..100_000).contains(&n) {
        label = label.replace("万零", "万");
    }
    if traditional_myriad {
        label = label.replace('万', "萬");
    }
    label
}

fn to_cjk_counting_native(n: u64) -> String {
    const DIGITS: [char; 10] = ['零', '一', '二', '三', '四', '五', '六', '七', '八', '九'];
    const SMALL: [&str; 4] = ["", "十", "百", "千"];
    const GROUPS: [&str; 3] = ["", "万", "亿"];
    if n == 0 {
        return "零".to_string();
    }
    fn four_digits(v: u64, is_top: bool) -> String {
        let mut s = String::new();
        let mut zero_pending = false;
        for pos in (0..4).rev() {
            let d = ((v / 10u64.pow(pos)) % 10) as usize;
            if d == 0 {
                if !s.is_empty() {
                    zero_pending = true;
                }
            } else {
                if zero_pending {
                    s.push('零');
                    zero_pending = false;
                }
                if !(is_top && pos == 1 && d == 1 && s.is_empty()) {
                    s.push(DIGITS[d]);
                }
                s.push_str(SMALL[pos as usize]);
            }
        }
        s
    }
    let mut rem = n;
    let mut chunks = Vec::new();
    while rem > 0 {
        chunks.push(rem % 10_000);
        rem /= 10_000;
    }
    let mut out = String::new();
    let mut need_zero = false;
    for (idx, &v) in chunks.iter().enumerate().rev() {
        if v == 0 {
            if !out.is_empty() {
                need_zero = true;
            }
            continue;
        }
        if !out.is_empty() && (need_zero || v < 1000) {
            out.push('零');
        }
        need_zero = false;
        out.push_str(&four_digits(v, idx + 1 == chunks.len()));
        if idx < GROUPS.len() {
            out.push_str(GROUPS[idx]);
        }
    }
    out
}

fn to_fullwidth_decimal(n: i64) -> String {
    n.to_string()
        .chars()
        .map(|c| match c {
            '0'..='9' => char::from_u32(0xFF10 + (c as u32 - '0' as u32)).unwrap_or(c),
            '-' => '－',
            _ => c,
        })
        .collect()
}

fn to_arabic_indic(n: i64) -> String {
    n.to_string()
        .chars()
        .map(|c| match c {
            '0'..='9' => char::from_u32(0x0660 + (c as u32 - '0' as u32)).unwrap_or(c),
            _ => c,
        })
        .collect()
}

fn to_english_ordinal(n: i64) -> String {
    let abs = n.unsigned_abs();
    let suffix = if (11..=13).contains(&(abs % 100)) {
        "th"
    } else {
        match abs % 10 {
            1 => "st",
            2 => "nd",
            3 => "rd",
            _ => "th",
        }
    };
    format!("{n}{suffix}")
}

fn to_english_cardinal(n: i64) -> String {
    const BELOW_20: [&str; 20] = [
        "Zero", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine", "Ten",
        "Eleven", "Twelve", "Thirteen", "Fourteen", "Fifteen", "Sixteen", "Seventeen", "Eighteen",
        "Nineteen",
    ];
    const TENS: [&str; 10] = [
        "", "", "Twenty", "Thirty", "Forty", "Fifty", "Sixty", "Seventy", "Eighty", "Ninety",
    ];
    if n < 0 || n >= 1000 {
        return n.to_string();
    }
    let n = n as usize;
    if n < 20 {
        return BELOW_20[n].to_string();
    }
    if n < 100 {
        let t = TENS[n / 10];
        let o = n % 10;
        return if o == 0 {
            t.to_string()
        } else {
            format!("{t}-{}", BELOW_20[o].to_ascii_lowercase())
        };
    }
    let h = format!("{} hundred", BELOW_20[n / 100]);
    let rem = n % 100;
    if rem == 0 {
        h
    } else {
        format!("{h} {}", to_english_cardinal(rem as i64).to_ascii_lowercase())
    }
}

fn to_english_ordinal_text(n: i64) -> String {
    const ORD_BELOW_20: [&str; 20] = [
        "Zeroth", "First", "Second", "Third", "Fourth", "Fifth", "Sixth", "Seventh", "Eighth",
        "Ninth", "Tenth", "Eleventh", "Twelfth", "Thirteenth", "Fourteenth", "Fifteenth",
        "Sixteenth", "Seventeenth", "Eighteenth", "Nineteenth",
    ];
    const ORD_TENS: [&str; 10] = [
        "", "", "Twentieth", "Thirtieth", "Fortieth", "Fiftieth", "Sixtieth", "Seventieth",
        "Eightieth", "Ninetieth",
    ];
    const TENS: [&str; 10] = [
        "", "", "Twenty", "Thirty", "Forty", "Fifty", "Sixty", "Seventy", "Eighty", "Ninety",
    ];
    if n < 0 || n >= 1000 {
        return to_english_ordinal(n);
    }
    let n = n as usize;
    if n < 20 {
        return ORD_BELOW_20[n].to_string();
    }
    if n < 100 {
        let o = n % 10;
        return if o == 0 {
            ORD_TENS[n / 10].to_string()
        } else {
            format!("{}-{}", TENS[n / 10], ORD_BELOW_20[o].to_ascii_lowercase())
        };
    }
    let h = format!("{} hundred", to_english_cardinal((n / 100) as i64));
    let rem = n % 100;
    if rem == 0 {
        format!("{h}th")
    } else {
        format!("{h} {}", to_english_ordinal_text(rem as i64).to_ascii_lowercase())
    }
}

pub fn to_roman(n: i64, lower: bool) -> String {
    if n <= 0 {
        return n.to_string();
    }
    let mut out = String::new();
    let mut rem = n;
    for &(val, sym) in ROMAN_VALS {
        while rem >= val {
            out.push_str(sym);
            rem -= val;
        }
    }
    if lower {
        out.to_ascii_lowercase()
    } else {
        out
    }
}

pub fn to_alpha(n: i64, alphabet: &str) -> String {
    if n <= 0 {
        return n.to_string();
    }
    let chars: Vec<char> = alphabet.chars().collect();
    let len = chars.len() as i64;
    let idx = ((n - 1) % len) as usize;
    let rep = ((n - 1) / len + 1) as usize;
    std::iter::repeat_n(chars[idx], rep).collect()
}

pub fn format_counter(n: i64, num_fmt: &str) -> String {
    match num_fmt.to_ascii_lowercase().as_str() {
        "decimal" | "decimalhalfwidth" => n.to_string(),
        "decimalzero" => format!("{n:02}"),
        "decimalfullwidth" | "decimalfullwidth2" => to_fullwidth_decimal(n),
        "decimalenclosedcircle" | "decimalenclosedcirclechinese" => to_enclosed_circle(n),
        "decimalenclosedparen" => match n {
            1..=20 => char::from_u32(0x2474 + (n - 1) as u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| format!("({n})")),
            _ => format!("({n})"),
        },
        "decimalenclosedfullstop" => match n {
            1..=20 => char::from_u32(0x2488 + (n - 1) as u32)
                .map(|c| c.to_string())
                .unwrap_or_else(|| format!("{n}.")),
            _ => format!("{n}."),
        },
        "numberindash" => format!("- {n} -"),
        "chinesecounting"
        | "chinesecountingthousand"
        | "japanesecounting"
        | "japanesedigitaltenthousand"
            if n > 0 =>
        {
            to_cjk_counting(n, false)
        }
        "taiwanesecounting" | "taiwanesecountingthousand" if n > 0 => to_cjk_counting(n, true),
        "ideographtraditional" => to_cyclic(n, IDEOGRAPH_TRADITIONAL),
        "ideographzodiac" => to_cyclic(n, IDEOGRAPH_ZODIAC),
        "aiueofullwidth" => to_alpha(n, AIUEO_FULLWIDTH),
        "aiueo" => to_alpha(n, AIUEO_HALFWIDTH),
        "irohafullwidth" => to_alpha(n, IROHA_FULLWIDTH),
        "iroha" => to_alpha(n, IROHA_HALFWIDTH),
        "hebrew1" => to_hebrew1(n),
        "hebrew2" => to_alpha(n, HEBREW_ALPHA),
        "arabicalpha" => to_alpha(n, ARABIC_ALPHA),
        "arabicabjad" => to_alpha(n, ARABIC_ABJAD),
        "hindinumbers" | "arabicindic" => to_arabic_indic(n),
        "ordinal" => to_english_ordinal(n),
        "cardinaltext" => to_english_cardinal(n),
        "ordinaltext" => to_english_ordinal_text(n),
        "chicago" => to_alpha(n, "*†‡§"),
        "lowerroman" => to_roman(n, true),
        "upperroman" => to_roman(n, false),
        "lowerletter" => to_alpha(n, "abcdefghijklmnopqrstuvwxyz"),
        "upperletter" => to_alpha(n, "ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
        "russianlower" => to_alpha(n, RUS_LOWER),
        "russianupper" => to_alpha(n, &RUS_LOWER.to_uppercase()),
        "none" | "bullet" => String::new(),
        _ => n.to_string(),
    }
}

fn is_rtl_num_fmt(num_fmt: &str) -> bool {
    matches!(
        num_fmt.to_ascii_lowercase().as_str(),
        "hebrew1" | "hebrew2" | "arabicalpha" | "arabicabjad" | "hindinumbers" | "arabicindic"
    )
}

pub fn clean_bullet(text: &str, font: Option<&str>) -> String {
    if text.is_empty() {
        return "•".to_string();
    }
    let low_f = font.unwrap_or("").to_ascii_lowercase();
    // Only legacy 8-bit/PUA symbol fonts map printable ASCII bytes to dingbat
    // glyphs; Unicode symbol fonts (e.g. Noto Sans Symbols, Segoe UI Symbol)
    // carry real Unicode codepoints like U+25CF / U+25AA directly.
    let is_sym_font = matches!(
        low_f.as_str(),
        "symbol"
            | "symbolmt"
            | "mt symbol"
            | "webdings"
            | "opensymbol"
            | "zapfdingbats"
            | "itc zapf dingbats"
            | "mt extra"
            | "marlett"
    ) || low_f.starts_with("wingding");
    let is_wingdings2 = low_f == "wingdings 2";
    let is_wingdings3 = low_f == "wingdings 3";
    let is_wingdings1 = low_f == "wingdings";
    let is_opensymbol = low_f == "opensymbol";
    let mut out = String::new();
    for ch in text.chars() {
        let code = ch as u32;
        if is_opensymbol {
            match code {
                0xE00A => { out.push('•'); continue; }
                0xE00B => { out.push('◦'); continue; }
                0xE00C => { out.push('▪'); continue; }
                0xE00D => { out.push('▫'); continue; }
                0xE00E => { out.push('◆'); continue; }
                0xE00F => { out.push('◇'); continue; }
                0xE010 => { out.push('➢'); continue; }
                0xE011 => { out.push('✓'); continue; }
                _ => {}
            }
        } else if is_wingdings2 {
            let b = if (0xF020..=0xF0FF).contains(&code) { code - 0xF000 } else if (0x20..=0xFF).contains(&code) { code } else { 0 };
            if let Some(mapped) = match b {
                0x50 | 0x51 | 0x52 => Some('✓'),
                0x53 | 0x54 | 0x55 => Some('✗'),
                0x7D | 0x7E => Some('◆'),
                0x97 | 0x98 | 0xA6 | 0xA7 => Some('▪'),
                0x9F | 0xA0 => Some('◦'),
                0xA2 | 0xA3 | 0xA4 => Some('•'),
                _ => None,
            } {
                out.push(mapped);
                continue;
            }
        } else if is_wingdings3 {
            let b = if (0xF020..=0xF0FF).contains(&code) { code - 0xF000 } else if (0x20..=0xFF).contains(&code) { code } else { 0 };
            if let Some(mapped) = match b {
                0x75..=0x78 | 0xA1 => Some('▸'),
                0x80..=0x87 => Some('→'),
                0xD8 => Some('➢'),
                _ => None,
            } {
                out.push(mapped);
                continue;
            }
        } else if is_wingdings1 {
            let b = if (0xF020..=0xF0FF).contains(&code) { code - 0xF000 } else { 0 };
            if let Some(mapped) = match b {
                0x6C | 0x9F => Some('•'),
                0x6D | 0xA1 => Some('◦'),
                0x6E => Some('■'),
                0x6F | 0x70 | 0x71 | 0x72 | 0xA8 => Some('▪'),
                0x73 | 0x74 | 0x75 | 0x77 => Some('◆'),
                0x76 => Some('❖'),
                0xA7 => Some('▪'),
                0xD8 => Some('➢'),
                0xE0 | 0xE8 | 0xF0 => Some('➔'),
                0xFB => Some('✗'),
                0xFC => Some('✓'),
                0xFD => Some('☒'),
                0xFE => Some('☑'),
                _ => None,
            } {
                out.push(mapped);
                continue;
            }
        }
        match ch {
            '\u{f0b7}' => out.push('•'),
            '\u{f0a7}' | '\u{f0a8}' => out.push('▪'),
            '\u{f076}' => out.push('❖'),
            '\u{f0d8}' => out.push('➢'),
            '\u{f0fc}' => out.push('✓'),
            '\u{f075}' => out.push('◆'),
            '\u{f06e}' => out.push('■'),
            '\u{f0b0}' => out.push('°'),
            '\u{f02d}' | '–' => out.push('–'),
            '\u{f0be}' | '—' => out.push('—'),
            // В MS Word стандартный маркер 2-го уровня списка — строчная 'o' в шрифте Courier New:
            // Word оставляет ее буквой 'o' в PDF; заменяем 'o' на '◦' только для символьных шрифтов.
            'o' if is_sym_font => out.push('◦'),
            c if is_sym_font && (0x20..=0xFF).contains(&(c as u32)) => {
                if c == '-' || c == '–' {
                    out.push('–');
                } else {
                    out.push('•');
                }
            }
            c if (0xF000..=0xF0FF).contains(&(c as u32)) => out.push('•'),
            c => out.push(c),
        }
    }
    out
}

#[derive(Debug, Clone)]
struct LvlDef {
    num_fmt: String,
    start: i64,
    lvl_text: Option<String>,
    suff: String,
    lvl_restart: Option<i64>,
    legal: bool,
    paragraph_style: Option<String>,
    justification: Option<String>,
    rpr_patch: Option<RPrPatch>,
    ind_left_pt: Option<f64>,
    ind_right_pt: Option<f64>,
    ind_hanging_pt: Option<f64>,
    tab_ops: Vec<(i64, Option<TabStop>)>,
}

#[derive(Debug, Clone, Copy)]
pub enum MarkerAlign {
    Start,
    Center,
    End,
}

impl LvlDef {
    fn from_node(lvl: Node, styles: &StyleResolver) -> Self {
        let num_fmt = child_w(lvl, "numFmt")
            .and_then(|n| attr_w(n, "val"))
            .unwrap_or("decimal")
            .to_string();
        let start = int_attr(child_w(lvl, "start"), "val").unwrap_or(1);
        let lvl_text = child_w(lvl, "lvlText").map(|n| {
            let is_null = attr_w(n, "null").is_some_and(|v| {
                v.eq_ignore_ascii_case("1")
                    || v.eq_ignore_ascii_case("true")
                    || v.eq_ignore_ascii_case("on")
            });
            if is_null {
                String::new()
            } else {
                attr_w(n, "val").unwrap_or_default().to_owned()
            }
        });
        let suff = child_w(lvl, "suff")
            .and_then(|n| attr_w(n, "val"))
            .filter(|s| !s.is_empty())
            .unwrap_or("tab")
            .to_string();
        let lvl_restart = int_attr(child_w(lvl, "lvlRestart"), "val");
        let rpr_patch = child_w(lvl, "rPr").map(|n| RPrPatch::from_node(n, &styles.theme));
        let legal = onoff(child_w(lvl, "isLgl"), false);
        let paragraph_style = child_w(lvl, "pStyle")
            .and_then(|node| attr_w(node, "val"))
            .map(str::to_owned);
        let justification = child_w(lvl, "lvlJc")
            .and_then(|node| attr_w(node, "val"))
            .map(str::to_owned);
        let ppr = child_w(lvl, "pPr")
            .map(|node| PPrPatch::from_node(node, &styles.theme))
            .unwrap_or_default();
        Self {
            num_fmt,
            start,
            lvl_text,
            suff,
            lvl_restart,
            legal,
            paragraph_style,
            justification,
            rpr_patch,
            ind_left_pt: ppr.ind_left_pt,
            ind_right_pt: ppr.ind_right_pt,
            ind_hanging_pt: ppr.ind_hanging_pt.zip(ppr.ind_first_pt)
                .map(|(hanging, first)| hanging - first),
            tab_ops: ppr.tab_ops,
        }
    }
}

#[derive(Debug, Clone)]
struct AbstractNumDef {
    num_style_link: Option<String>,
    has_pstyle: bool,
    levels: HashMap<i64, LvlDef>,
}

#[derive(Debug, Clone)]
struct LvlOverrideDef {
    start: Option<i64>,
    lvl: Option<LvlDef>,
}

struct ResolvedLevel<'a> {
    definition: &'a LvlDef,
    counter: Option<&'a LvlDef>,
    start_override: Option<i64>,
}

impl ResolvedLevel<'_> {
    fn start(&self) -> i64 {
        self.start_override.or_else(|| self.counter.map(|level| level.start)).unwrap_or(1)
    }
}

#[derive(Debug, Clone)]
struct NumDef {
    abstract_id: i64,
    overrides: HashMap<i64, LvlOverrideDef>,
}

#[derive(Debug, Clone)]
pub struct ListLabel {
    pub text: String,
    pub suff: String,
    pub rpr: RPr,
    pub metric_font: Option<String>,
    pub is_decimal: bool,
    #[allow(dead_code)]
    pub is_bullet: bool,
    pub marker_align: MarkerAlign,
    pub legacy_empty_rtl_bullet: bool,
    pub empty_bullet: bool,
    pub explicit_font: bool,
    pub ind_left_pt: Option<f64>,
    pub ind_right_pt: Option<f64>,
    pub ind_hanging_pt: Option<f64>,
    pub tab_ops: Vec<(i64, Option<TabStop>)>,
}

#[derive(Clone, Default)]
struct Counters {
    values: HashMap<(i64, i64), i64>,
    used_start_overrides: HashSet<(i64, i64)>,
}

#[derive(Default)]
pub(crate) struct StoryNumbering {
    current: Counters,
    original: Option<Counters>,
}

pub struct NumberingEngine {
    abstracts: HashMap<i64, AbstractNumDef>,
    nums: HashMap<i64, NumDef>,
    style_to_abstract: HashMap<String, i64>,
    style_to_num_id: HashMap<String, i64>,
    pub(crate) story: StoryNumbering,
}

impl NumberingEngine {
    pub fn new(parts: &HashMap<String, Vec<u8>>, styles: &StyleResolver) -> Self {
        let mut style_to_num_id = HashMap::new();
        for sid in styles.styles_by_id.keys() {
            if let Some(nid) = styles.style_numbering_id(sid) {
                style_to_num_id.insert(sid.clone(), nid);
            }
        }
        let mut eng = Self {
            abstracts: HashMap::new(),
            nums: HashMap::new(),
            style_to_abstract: HashMap::new(),
            style_to_num_id,
            story: StoryNumbering::default(),
        };
        eng.load(parts, styles);
        eng
    }

    fn load(&mut self, parts: &HashMap<String, Vec<u8>>, styles: &StyleResolver) {
        let Some(raw) = document_rel_part(parts, "/numbering", "word/numbering.xml") else {
            return;
        };
        let Ok(txt) = std::str::from_utf8(raw) else {
            return;
        };
        let Ok(doc) = Document::parse(txt) else {
            return;
        };
        let root = doc.root_element();

        for ab in root.children().filter(|c| is_w(*c, "abstractNum")) {
            let Some(aid) = int_attr(Some(ab), "abstractNumId") else {
                continue;
            };
            if let Some(sl) = child_w(ab, "styleLink").and_then(|n| attr_w(n, "val")) {
                if !sl.is_empty() {
                    self.style_to_abstract.insert(sl.to_string(), aid);
                }
            }
            let num_style_link = child_w(ab, "numStyleLink")
                .and_then(|n| attr_w(n, "val"))
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let mut levels = HashMap::new();
            let mut has_pstyle = false;
            for lvl in ab.children().filter(|c| is_w(*c, "lvl")) {
                if child_w(lvl, "pStyle").is_some() {
                    has_pstyle = true;
                }
                if let Some(ilvl) = int_attr(Some(lvl), "ilvl") {
                    levels.insert(ilvl, LvlDef::from_node(lvl, styles));
                }
            }
            self.abstracts.insert(
                aid,
                AbstractNumDef {
                    num_style_link,
                    has_pstyle,
                    levels,
                },
            );
        }

        for num in root.children().filter(|c| is_w(*c, "num")) {
            let Some(nid) = int_attr(Some(num), "numId") else {
                continue;
            };
            let Some(aid) = int_attr(child_w(num, "abstractNumId"), "val") else {
                continue;
            };
            let mut overrides = HashMap::new();
            for ov in num.children().filter(|c| is_w(*c, "lvlOverride")) {
                let Some(ilvl) = int_attr(Some(ov), "ilvl") else {
                    continue;
                };
                let start = int_attr(child_w(ov, "startOverride"), "val");
                let lvl = child_w(ov, "lvl").map(|n| LvlDef::from_node(n, styles));
                overrides.insert(ilvl, LvlOverrideDef { start, lvl });
            }
            self.nums.insert(
                nid,
                NumDef {
                    abstract_id: aid,
                    overrides,
                },
            );
        }
    }

    fn resolve_abstract(&self, aid: i64, depth: u8) -> Option<(i64, &AbstractNumDef)> {
        if depth > 8 {
            return None;
        }
        let ab = self.abstracts.get(&aid)?;
        if let Some(ref linked_style) = ab.num_style_link {
            if let Some(&target_aid) = self.style_to_abstract.get(linked_style) {
                return self.resolve_abstract(target_aid, depth + 1);
            }
            if let Some(&nid) = self.style_to_num_id.get(linked_style) {
                if let Some(ndef) = self.nums.get(&nid) {
                    return self.resolve_abstract(ndef.abstract_id, depth + 1);
                }
            }
        }
        Some((aid, ab))
    }

    fn counter_group(&self, num_id: i64) -> i64 {
        let Some(info) = self.nums.get(&num_id) else {
            return num_id;
        };
        if let Some((resolved_aid, ab)) = self.resolve_abstract(info.abstract_id, 0) {
            if ab.has_pstyle {
                // По ECMA-376 §17.9.8: если abstractNum привязан к стилю абзаца (pStyle),
                // то num с startOverride («Начать заново с 1») сбрасывает общий
                // счетчик этого abstractNum, а последующие абзацы того же стиля продолжают его.
                return -(resolved_aid + 1);
            }
        }
        num_id
    }

    fn get_level(&self, num_id: i64, ilvl: i64) -> Option<ResolvedLevel<'_>> {
        self.resolve_num_level(num_id, ilvl, 0)
    }

    fn resolve_num_level(
        &self,
        num_id: i64,
        ilvl: i64,
        depth: u8,
    ) -> Option<ResolvedLevel<'_>> {
        if depth > 8 {
            return None;
        }
        let info = self.nums.get(&num_id)?;
        let ov = info.overrides.get(&ilvl);
        if let Some(o) = ov
            && let Some(ref lvl) = o.lvl
        {
            // MS-OI29500 sections 2.1.282 and 2.1.292: Word uses the abstract
            // level's restart rule and start value even with a replacement level.
            let counter = self.resolve_abstract(info.abstract_id, 0)
                .and_then(|(_, abstract_num)| abstract_num.levels.get(&ilvl));
            return Some(ResolvedLevel { definition: lvl, counter, start_override: o.start });
        }
        let abstract_num = self.abstracts.get(&info.abstract_id)?;
        let start = ov.and_then(|o| o.start);
        if let Some(link) = &abstract_num.num_style_link
            && let Some(&linked) = self.style_to_num_id.get(link)
            && linked > 0
            && linked != num_id
            && let Some(mut level) = self.resolve_num_level(linked, ilvl, depth + 1)
        {
            level.start_override = start.or(level.start_override);
            return Some(level);
        }
        let (_, ab) = self.resolve_abstract(info.abstract_id, 0)?;
        let definition = ab.levels.get(&ilvl)?;
        Some(ResolvedLevel { definition, counter: Some(definition), start_override: start })
    }

    pub(crate) fn paragraph_level(
        &self,
        props: &PPr,
        ppr: Option<Node>,
        styles: &StyleResolver,
    ) -> i64 {
        let Some(num_id) = props.num_id.filter(|id| *id > 0) else {
            return props.num_ilvl;
        };
        let num_pr = ppr.and_then(|node| child_w(node, "numPr"));
        if let Some(level) = int_attr(num_pr.and_then(|n| child_w(n, "ilvl")), "val") {
            return level;
        }
        for style in styles.style_chain(props.style_id.as_deref()).into_iter().rev() {
            if style.style_num_id.is_some_and(|style_num| style_num != num_id) {
                break;
            }
            if let Some(level) = (0..9).find(|&level| {
                self.get_level(num_id, level)
                    .is_some_and(|level| level.definition.paragraph_style.as_deref() == Some(style.id.as_str()))
            }) {
                return level;
            }
            // Word also accepts a style-based level without an associated pStyle.
            if let Some(level) = style.ppr.as_ref().and_then(|patch| patch.num_ilvl) {
                return level;
            }
        }
        if num_pr.is_some() { 0 } else { props.num_ilvl }
    }

    pub fn is_bullet_list(&self, num_id: i64, ilvl: i64) -> bool {
        self.get_level(num_id, ilvl)
            .map(|level| level.definition.num_fmt.eq_ignore_ascii_case("bullet"))
            .unwrap_or(false)
    }

    /// Track both numbered sequences from their first divergence. The old
    /// marker is still printed, but cannot consume a start override or
    /// restart a subordinate level in the current sequence.
    pub(crate) fn paragraph_label(&mut self, props: &PPr, p: Node) -> Option<ListLabel> {
        if props.num_id? <= 0 {
            return None;
        }
        use crate::revisions::ListEdit;
        let edit = crate::revisions::list_edit(p);
        if edit.is_some() && self.story.original.is_none() {
            self.story.original = Some(self.story.current.clone());
        }
        if edit != Some(ListEdit::Inserted)
            && let Some(mut original) = self.story.original.take()
        {
            std::mem::swap(&mut self.story.current, &mut original);
            let previous = self.next_label(props);
            std::mem::swap(&mut self.story.current, &mut original);
            self.story.original = Some(original);
            if edit == Some(ListEdit::Deleted) {
                return previous;
            }
        }
        self.next_label(props)
    }

    pub fn next_label(&mut self, p_props: &PPr) -> Option<ListLabel> {
        let num_id = p_props.num_id?;
        if num_id <= 0 {
            return None;
        }
        let ilvl = p_props.num_ilvl;
        let level = self.get_level(num_id, ilvl)?;
        let lvl = level.definition.clone();
        let start_val = level.start();
        let has_start_override = level.start_override.is_some();

        let cgroup = self.counter_group(num_id);
        let key = (cgroup, ilvl);
        if has_start_override && self.story.current.used_start_overrides.insert((num_id, ilvl)) {
            self.story.current.values.insert(key, start_val);
        } else {
            self.story.current.values.entry(key)
                .and_modify(|count| *count = count.saturating_add(1))
                .or_insert(start_val);
        }

        for sub in (ilvl + 1)..9 {
            if let Some(level) = self.get_level(num_id, sub) {
                let restart_at = level.counter.and_then(|counter| counter.lvl_restart)
                    .filter(|value| (0..=sub).contains(value))
                    .unwrap_or(sub);
                if restart_at != 0 && ilvl < restart_at {
                    self.story.current.values.remove(&(cgroup, sub));
                }
            } else {
                self.story.current.values.remove(&(cgroup, sub));
            }
        }

        let is_bullet = lvl.num_fmt.eq_ignore_ascii_case("bullet");
        let empty_bullet = is_bullet && lvl.lvl_text.as_deref() == Some("");
        // Preserve the historical rendering of empty Transitional RTL bullets.
        let legacy_empty_rtl_bullet = empty_bullet && p_props.bidi;
        let empty_bullet = empty_bullet && !legacy_empty_rtl_bullet;
        if empty_bullet && (lvl.suff != "tab"
            || (p_props.tabs.is_empty() && lvl.tab_ops.iter().all(|(_, tab)| tab.is_none())))
        {
            return None;
        }

        let mut lvl_rpr = p_props
            .p_mark_rpr
            .clone()
            .unwrap_or_else(|| p_props.rpr.clone());
        let mark_rev_deco = p_props.p_mark_rpr.as_ref().and_then(|m| {
            let has_rev_deco = m.strike || m.double_strike || m.underline || m.double_underline;
            (has_rev_deco && m.color.is_some()).then(|| {
                (
                    m.color.clone(),
                    m.strike,
                    m.double_strike,
                    m.underline,
                    m.double_underline,
                )
            })
        });
        if let Some(ref rp) = lvl.rpr_patch {
            rp.apply(&mut lvl_rpr);
            if let Some((col, st, dst, u, du)) = mark_rev_deco {
                lvl_rpr.color = col;
                lvl_rpr.strike |= st;
                lvl_rpr.double_strike |= dst;
                lvl_rpr.underline |= u;
                lvl_rpr.double_underline |= du;
            }
            // When a list level overrides complex-script run properties (cs font,
            // szCs, bCs, iCs) on an RTL paragraph or RTL numbering format, reflect
            // those overrides onto the primary marker fields resolved earlier for
            // p_mark_rpr. Bullet markers use their symbol/hAnsi glyph font instead
            // of the complex-script face so Symbol/Wingdings bullets keep the
            // paragraph font after bullet cleanup.
            if !is_bullet && (lvl_rpr.rtl || (p_props.bidi && is_rtl_num_fmt(&lvl.num_fmt))) {
                if let Some(ref f) = rp.complex.font {
                    lvl_rpr.font = f.clone();
                }
                if let Some(sz) = rp.complex.size_pt {
                    lvl_rpr.size_pt = sz;
                }
                if let Some(b) = rp.complex.bold {
                    lvl_rpr.bold = b;
                }
                if let Some(i) = rp.complex.italic {
                    lvl_rpr.italic = i;
                }
            }
        }
        let orig_marker_font = Some(lvl_rpr.font.clone());
        let lvl_explicit_bold = lvl.rpr_patch.as_ref().and_then(|rp| rp.bold);
        let lvl_explicit_font = lvl.rpr_patch.as_ref().and_then(|rp| rp.font.as_deref());

        let label = if is_bullet {
            let cleaned = if empty_bullet {
                String::new()
            } else {
                let raw_t = lvl.lvl_text.as_deref().filter(|text| !text.is_empty()).unwrap_or("•");
                clean_bullet(raw_t, Some(&lvl_rpr.font))
            };
            if lvl_explicit_bold.is_none()
                && lvl_explicit_font.is_some_and(|f| f.eq_ignore_ascii_case("courier new"))
                && cleaned == "o"
            {
                lvl_rpr.bold = false;
            }
            if matches!(
                lvl_rpr.font.to_ascii_lowercase().as_str(),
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
            ) {
                if lvl_explicit_bold.is_none() {
                    lvl_rpr.bold = false;
                }
                lvl_rpr.font = p_props.rpr.font.clone();
            }
            cleaned
        } else {
            let mut out = String::new();
            let default_tpl;
            let template = match lvl.lvl_text.as_deref() {
                Some(t) => t,
                None if !lvl.num_fmt.eq_ignore_ascii_case("none") => {
                    default_tpl = format!("%{}.", ilvl + 1);
                    default_tpl.as_str()
                }
                None => "",
            };
            let bytes = template.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'%'
                    && i + 1 < bytes.len()
                    && (b'1'..=b'9').contains(&bytes[i + 1])
                {
                    let ref_lvl = (bytes[i + 1] - b'1') as i64;
                    if ref_lvl > ilvl {
                        i += 2;
                        continue;
                    }
                    let (mut ref_fmt, ref_start) = if let Some(level) = self.get_level(num_id, ref_lvl) {
                        (level.definition.num_fmt.clone(), level.start())
                    } else {
                        ("decimal".to_string(), 1)
                    };
                    if lvl.legal && !ref_fmt.eq_ignore_ascii_case("none") {
                        ref_fmt = "decimal".to_owned();
                    }
                    let val = if ref_lvl < ilvl {
                        *self.story.current.values.entry((cgroup, ref_lvl)).or_insert(ref_start)
                    } else {
                        self.story.current.values
                            .get(&(cgroup, ref_lvl))
                            .copied()
                            .unwrap_or(ref_start)
                    };
                    out.push_str(&format_counter(val, &ref_fmt));
                    i += 2;
                } else {
                    let ch = template[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
            out
        };

        Some(ListLabel {
            text: label,
            suff: lvl.suff,
            rpr: lvl_rpr,
            metric_font: orig_marker_font,
            is_decimal: lvl.legal || lvl.num_fmt.eq_ignore_ascii_case("decimal"),
            is_bullet: lvl.num_fmt.eq_ignore_ascii_case("bullet"),
            // Word's Transitional left/right list alignment follows the text
            // direction, corresponding to Strict start/end.
            marker_align: match lvl.justification.as_deref() {
                _ if legacy_empty_rtl_bullet => MarkerAlign::Start,
                Some("center") => MarkerAlign::Center,
                Some("end" | "right") => MarkerAlign::End,
                _ => MarkerAlign::Start,
            },
            legacy_empty_rtl_bullet,
            empty_bullet,
            explicit_font: lvl_explicit_font.is_some(),
            ind_left_pt: lvl.ind_left_pt,
            ind_right_pt: if legacy_empty_rtl_bullet { None } else { lvl.ind_right_pt },
            ind_hanging_pt: lvl.ind_hanging_pt,
            tab_ops: if legacy_empty_rtl_bullet { Vec::new() } else { lvl.tab_ops },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W_NS_DECL: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;

    fn make_engine(numbering_xml: &str) -> (StyleResolver, NumberingEngine) {
        let mut parts = HashMap::new();
        parts.insert(
            "word/numbering.xml".to_string(),
            numbering_xml.as_bytes().to_vec(),
        );
        let styles = StyleResolver::new(&parts);
        let eng = NumberingEngine::new(&parts, &styles);
        (styles, eng)
    }

    #[test]
    fn chinese_counting_uses_positional_units() {
        for (value, label) in [(1, "一"), (10, "十"), (21, "二十一"), (105, "一百零五")] {
            assert_eq!(format_counter(value, "chineseCountingThousand"), label);
        }
    }

    #[test]
    fn roman_and_alpha_formatters_work() {
        assert_eq!(to_roman(4, false), "IV");
        assert_eq!(to_roman(2026, true), "mmxxvi");
        assert_eq!(format_counter(7, "decimalZero"), "07");
        assert_eq!(format_counter(1, "russianLower"), "а");
        assert_eq!(format_counter(3, "upperLetter"), "C");
        assert_eq!(format_counter(2, "bullet"), "");
    }

    #[test]
    fn clean_bullet_maps_private_use_and_symbol_glyphs() {
        assert_eq!(clean_bullet("", None), "•");
        assert_eq!(clean_bullet("\u{f0b7}", Some("Symbol")), "•");
        assert_eq!(clean_bullet("\u{f0a7}", Some("Wingdings")), "▪");
        assert_eq!(clean_bullet("\u{f02d}", Some("Symbol")), "–");
        assert_eq!(clean_bullet("o", Some("Courier New")), "o");
        assert_eq!(clean_bullet("o", Some("Symbol")), "◦");
    }

    #[test]
    fn empty_bullet_suppresses_label_while_missing_bullet_keeps_default() {
        let xml = format!(r#"<w:numbering {W_NS_DECL}>
          <w:abstractNum w:abstractNumId="0">
            <w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/><w:lvlText w:val=""/></w:lvl>
            <w:lvl w:ilvl="1"><w:numFmt w:val="bullet"/><w:lvlJc w:val="right"/></w:lvl>
            <w:lvl w:ilvl="2"><w:numFmt w:val="bullet"/><w:lvlJc w:val="left"/></w:lvl>
          </w:abstractNum>
          <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
        </w:numbering>"#);
        let (styles, mut engine) = make_engine(&xml);
        let mut paragraph = styles.base_ppr();
        paragraph.num_id = Some(1);
        assert!(engine.next_label(&paragraph).is_none());
        paragraph.bidi = true;
        let compat_label = engine.next_label(&paragraph).unwrap();
        assert!(compat_label.legacy_empty_rtl_bullet);
        assert_eq!(compat_label.text, "•");

        paragraph.num_ilvl = 1;
        let label = engine.next_label(&paragraph).unwrap();
        assert_eq!(label.text, "•");
        assert!(matches!(label.marker_align, MarkerAlign::End));

        paragraph.num_ilvl = 2;
        let label = engine.next_label(&paragraph).unwrap();
        assert!(matches!(label.marker_align, MarkerAlign::Start));
    }

    #[test]
    fn numbering_relationship_takes_precedence_over_the_default_path() {
        let numbering = |start| format!(
            r#"<w:numbering {W_NS_DECL}>
              <w:abstractNum w:abstractNumId="0">
                <w:lvl w:ilvl="0"><w:start w:val="{start}"/><w:lvlText w:val="%1"/></w:lvl>
                <w:lvl w:ilvl="1"><w:lvlText w:val="%1.%2"/></w:lvl>
              </w:abstractNum>
              <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
            </w:numbering>"#
        );
        let relationships = format!(
            r#"<Relationships xmlns="{}">
              <Relationship Id="rId1" Type="{}/numbering" Target="lists/outline.xml"/>
            </Relationships>"#,
            crate::xml_util::PKG_REL_NS,
            crate::xml_util::R_NS,
        );
        let parts = HashMap::from([
            ("word/_rels/document.xml.rels".into(), relationships.into_bytes()),
            ("word/numbering.xml".into(), numbering(1).into_bytes()),
            ("word/lists/outline.xml".into(), numbering(7).into_bytes()),
        ]);
        let styles = StyleResolver::new(&parts);
        let mut engine = NumberingEngine::new(&parts, &styles);
        let mut paragraph = styles.base_ppr();
        paragraph.num_id = Some(1);
        assert_eq!(engine.next_label(&paragraph).unwrap().text, "7");
        paragraph.num_ilvl = 1;
        assert_eq!(engine.next_label(&paragraph).unwrap().text, "7.1");
    }

    #[test]
    fn numbering_multilevel_counters_and_restart() {
        let xml = format!(
            r#"<w:numbering {W_NS_DECL}>
  <w:abstractNum w:abstractNumId="1">
    <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl>
    <w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1.%2."/></w:lvl>
  </w:abstractNum>
  <w:num w:numId="10"><w:abstractNumId w:val="1"/></w:num>
</w:numbering>"#
        );
        let (styles, mut eng) = make_engine(&xml);
        let mut p0 = styles.base_ppr();
        p0.num_id = Some(10);
        p0.num_ilvl = 0;
        let mut p1 = p0.clone();
        p1.num_ilvl = 1;

        assert_eq!(eng.next_label(&p0).unwrap().text, "1.");
        assert_eq!(eng.next_label(&p1).unwrap().text, "1.1.");
        assert_eq!(eng.next_label(&p1).unwrap().text, "1.2.");
        assert_eq!(eng.next_label(&p0).unwrap().text, "2.");
        assert_eq!(eng.next_label(&p1).unwrap().text, "2.1.");
    }

    #[test]
    fn numbering_pstyle_start_override_resets_shared_counter_once() {
        let xml = format!(
            r#"<w:numbering {W_NS_DECL}>
  <w:abstractNum w:abstractNumId="5">
    <w:lvl w:ilvl="0">
      <w:start w:val="1"/>
      <w:numFmt w:val="decimal"/>
      <w:pStyle w:val="Heading1"/>
      <w:lvlText w:val="%1)"/>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="5"/></w:num>
  <w:num w:numId="2">
    <w:abstractNumId w:val="5"/>
    <w:lvlOverride w:ilvl="0"><w:startOverride w:val="1"/></w:lvlOverride>
  </w:num>
</w:numbering>"#
        );
        let (styles, mut eng) = make_engine(&xml);
        let mut p_base = styles.base_ppr();
        p_base.num_id = Some(1);
        let mut p_restart = styles.base_ppr();
        p_restart.num_id = Some(2);

        assert_eq!(eng.next_label(&p_base).unwrap().text, "1)");
        assert_eq!(eng.next_label(&p_base).unwrap().text, "2)");
        // Первый вызов numId=2 со startOverride=1 сбрасывает общий счетчик в 1
        assert_eq!(eng.next_label(&p_restart).unwrap().text, "1)");
        // Повторный вызов numId=2 и возврат на numId=1 продолжают общий счетчик (2, 3)
        assert_eq!(eng.next_label(&p_restart).unwrap().text, "2)");
        assert_eq!(eng.next_label(&p_base).unwrap().text, "3)");
    }

    #[test]
    fn start_override_reapplies_after_restart_and_replaces_level_properties() {
        let xml = format!(
            r#"<w:numbering {W_NS_DECL}>
  <w:abstractNum w:abstractNumId="0">
    <w:lvl w:ilvl="0"><w:start w:val="1"/><w:lvlText w:val="%1"/></w:lvl>
    <w:lvl w:ilvl="1"><w:start w:val="1"/><w:lvlText w:val="obsolete %2"/></w:lvl>
  </w:abstractNum>
  <w:num w:numId="1">
    <w:abstractNumId w:val="0"/>
    <w:lvlOverride w:ilvl="1">
      <w:startOverride w:val="7"/>
      <w:lvl w:ilvl="1">
        <w:start w:val="3"/><w:numFmt w:val="upperRoman"/>
        <w:lvlText w:val="%1-%2"/><w:suff w:val="nothing"/>
        <w:lvlJc w:val="right"/><w:pPr><w:ind w:left="400" w:right="80"/></w:pPr>
      </w:lvl>
    </w:lvlOverride>
  </w:num>
</w:numbering>"#
        );
        let (styles, mut engine) = make_engine(&xml);
        let mut parent = styles.base_ppr();
        parent.num_id = Some(1);
        let mut child = parent.clone();
        child.num_ilvl = 1;
        assert_eq!(engine.next_label(&parent).unwrap().text, "1");
        let first = engine.next_label(&child).unwrap();
        assert_eq!(first.text, "1-VII");
        assert_eq!(first.suff, "nothing");
        assert!(matches!(first.marker_align, MarkerAlign::End));
        assert_eq!(first.ind_left_pt, Some(20.0));
        assert_eq!(first.ind_right_pt, Some(4.0));
        assert_eq!(engine.next_label(&child).unwrap().text, "1-VIII");
        assert_eq!(engine.next_label(&parent).unwrap().text, "2");
        assert_eq!(engine.next_label(&child).unwrap().text, "2-VII");
    }

    #[test]
    fn replacement_level_uses_abstract_start_and_restart() {
        let xml = format!(r#"<w:numbering {W_NS_DECL}>
          <w:abstractNum w:abstractNumId="0">
            <w:lvl w:ilvl="0"><w:lvlText w:val="%1"/></w:lvl>
            <w:lvl w:ilvl="2">
              <w:start w:val="5"/><w:lvlRestart w:val="0"/><w:lvlText w:val="(%3)"/>
            </w:lvl>
          </w:abstractNum>
          <w:num w:numId="1"><w:abstractNumId w:val="0"/>
            <w:lvlOverride w:ilvl="2">
              <w:lvl w:ilvl="2">
                <w:start w:val="17"/><w:lvlRestart w:val="1"/>
                <w:lvlText w:val="%1.%3"/><w:suff w:val="nothing"/>
              </w:lvl>
            </w:lvlOverride>
          </w:num>
        </w:numbering>"#);
        let (styles, mut engine) = make_engine(&xml);
        let mut parent = styles.base_ppr();
        parent.num_id = Some(1);
        let mut child = parent.clone();
        child.num_ilvl = 2;

        assert_eq!(engine.next_label(&parent).unwrap().text, "1");
        let label = engine.next_label(&child).unwrap();
        assert_eq!(label.text, "1.5");
        assert_eq!(label.suff, "nothing");
        assert_eq!(engine.next_label(&parent).unwrap().text, "2");
        assert_eq!(engine.next_label(&child).unwrap().text, "2.6");
    }

    #[test]
    fn legal_deep_label_uses_decimal_ancestors_and_skips_future_levels() {
        let xml = format!(
            r#"<w:numbering {W_NS_DECL}>
  <w:abstractNum w:abstractNumId="0">
    <w:lvl w:ilvl="0"><w:start w:val="4"/><w:numFmt w:val="upperRoman"/><w:lvlText w:val="%1"/></w:lvl>
    <w:lvl w:ilvl="4"><w:start w:val="2"/><w:numFmt w:val="none"/></w:lvl>
    <w:lvl w:ilvl="7"><w:start w:val="3"/><w:numFmt w:val="lowerLetter"/>
      <w:isLgl/><w:lvlText w:val="%1.%8%5%9"/><w:suff w:val="space"/>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
</w:numbering>"#
        );
        let (styles, mut engine) = make_engine(&xml);
        let mut props = styles.base_ppr();
        props.num_id = Some(1);
        assert_eq!(engine.next_label(&props).unwrap().text, "IV");
        props.num_ilvl = 7;
        let label = engine.next_label(&props).unwrap();
        assert_eq!(label.text, "4.3");
        assert_eq!(label.suff, "space");
    }

    #[test]
    fn deeper_levels_respect_never_and_selected_ancestors_on_restart() {
        let xml = format!(
            r#"<w:numbering {W_NS_DECL}>
  <w:abstractNum w:abstractNumId="0">
    <w:lvl w:ilvl="0"><w:lvlText w:val="%1"/></w:lvl>
    <w:lvl w:ilvl="1"><w:lvlText w:val="%2"/></w:lvl>
    <w:lvl w:ilvl="2"><w:lvlRestart w:val="1"/><w:lvlText w:val="%3"/></w:lvl>
    <w:lvl w:ilvl="3"><w:lvlRestart w:val="0"/><w:lvlText w:val="%4"/></w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
</w:numbering>"#
        );
        let (styles, mut engine) = make_engine(&xml);
        let mut props = styles.base_ppr();
        props.num_id = Some(1);
        let mut number = |level| {
            props.num_ilvl = level;
            engine.next_label(&props).unwrap().text
        };
        for (level, expected) in [(0, "1"), (2, "1"), (3, "1"), (1, "1"), (2, "2"),
            (0, "2"), (2, "1"), (3, "2")]
        {
            assert_eq!(number(level), expected);
        }
    }

    #[test]
    fn numbering_style_chain_supplies_linked_overrides_and_associated_level() {
        let styles_xml = format!(
            r#"<w:styles {W_NS_DECL}>
  <w:style w:type="numbering" w:styleId="ListBase">
    <w:pPr><w:numPr><w:numId w:val="1"/></w:numPr></w:pPr>
  </w:style>
  <w:style w:type="numbering" w:styleId="ListDerived"><w:basedOn w:val="ListBase"/></w:style>
  <w:style w:type="paragraph" w:styleId="Clause">
    <w:pPr><w:numPr><w:numId w:val="2"/></w:numPr></w:pPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="SubClause">
    <w:basedOn w:val="Clause"/><w:pPr><w:ind w:left="220" w:hanging="0"/></w:pPr>
  </w:style>
</w:styles>"#
        );
        let numbering = format!(
            r#"<w:numbering {W_NS_DECL}>
  <w:abstractNum w:abstractNumId="0"><w:styleLink w:val="ListDerived"/>
    <w:lvl w:ilvl="0"><w:lvlText w:val="%1."/></w:lvl>
    <w:lvl w:ilvl="4"><w:pStyle w:val="Clause"/><w:lvlText w:val="%5."/></w:lvl>
  </w:abstractNum>
  <w:abstractNum w:abstractNumId="1"><w:numStyleLink w:val="ListDerived"/></w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="0"/>
    <w:lvlOverride w:ilvl="4"><w:startOverride w:val="9"/></w:lvlOverride>
  </w:num>
  <w:num w:numId="2"><w:abstractNumId w:val="1"/></w:num>
</w:numbering>"#
        );
        let parts = HashMap::from([
            ("word/styles.xml".to_owned(), styles_xml.into_bytes()),
            ("word/numbering.xml".to_owned(), numbering.into_bytes()),
        ]);
        let styles = StyleResolver::new(&parts);
        let mut engine = NumberingEngine::new(&parts, &styles);
        let xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="SubClause"/></w:pPr></w:p>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let paragraph = doc.root_element();
        let mut props = styles.resolve_paragraph(paragraph, None, None);
        assert_eq!(props.num_id, Some(2));
        assert_eq!(props.ind_left_pt, 11.0);
        assert!(props.style_ind_left && props.style_ind_fh);
        props.num_ilvl = engine.paragraph_level(&props, child_w(paragraph, "pPr"), &styles);
        assert_eq!(props.num_ilvl, 4);
        assert_eq!(engine.next_label(&props).unwrap().text, "9.");
    }

    #[test]
    fn extended_st_number_formats_match_ooxml_spec() {
        // Hebrew gematria (hebrew1) including 15=טו, 16=טז avoidance and hebrew2 alphabet
        assert_eq!(format_counter(1, "hebrew1"), "א");
        assert_eq!(format_counter(10, "hebrew1"), "י");
        assert_eq!(format_counter(11, "hebrew1"), "יא");
        assert_eq!(format_counter(14, "hebrew1"), "יד");
        assert_eq!(format_counter(15, "hebrew1"), "טו");
        assert_eq!(format_counter(16, "hebrew1"), "טז");
        assert_eq!(format_counter(17, "hebrew1"), "יז");
        assert_eq!(format_counter(22, "hebrew1"), "כב");
        assert_eq!(format_counter(100, "hebrew1"), "ק");
        assert_eq!(format_counter(500, "hebrew1"), "תק");
        assert_eq!(format_counter(1, "hebrew2"), "א");
        assert_eq!(format_counter(22, "hebrew2"), "ת");
        assert_eq!(format_counter(23, "hebrew2"), "אא");

        // Arabic alpha and abjad
        assert_eq!(format_counter(1, "arabicAlpha"), "أ");
        assert_eq!(format_counter(2, "arabicAlpha"), "ب");
        assert_eq!(format_counter(3, "arabicAlpha"), "ت");
        assert_eq!(format_counter(3, "arabicAbjad"), "ج");
        assert_eq!(format_counter(12, "hindiNumbers"), "١٢");

        // Enclosed circles, fullwidth decimals, CJK counting, stems/zodiac, kana
        assert_eq!(format_counter(1, "decimalEnclosedCircle"), "①");
        assert_eq!(format_counter(20, "decimalEnclosedCircle"), "⑳");
        assert_eq!(format_counter(21, "decimalEnclosedCircle"), "㉑");
        assert_eq!(format_counter(36, "decimalEnclosedCircle"), "㊱");
        assert_eq!(format_counter(51, "decimalEnclosedCircle"), "51");
        assert_eq!(format_counter(3, "decimalEnclosedParen"), "⑶");
        assert_eq!(format_counter(3, "decimalEnclosedFullstop"), "⒊");
        assert_eq!(format_counter(12, "decimalFullWidth"), "１２");
        assert_eq!(format_counter(10_005, "taiwaneseCountingThousand"), "一萬五");
        assert_eq!(format_counter(10_005, "chineseCountingThousand"), "一万五");
        assert_eq!(format_counter(21, "japaneseCounting"), "二十一");
        assert_eq!(format_counter(1, "ideographTraditional"), "甲");
        assert_eq!(format_counter(11, "ideographTraditional"), "甲");
        assert_eq!(format_counter(1, "ideographZodiac"), "子");
        assert_eq!(format_counter(1, "aiueoFullWidth"), "ア");
        assert_eq!(format_counter(1, "aiueo"), "ｱ");
        assert_eq!(format_counter(1, "irohaFullWidth"), "イ");

        // English ordinal / cardinal / ordinalText / chicago / numberInDash
        assert_eq!(format_counter(1, "ordinal"), "1st");
        assert_eq!(format_counter(2, "ordinal"), "2nd");
        assert_eq!(format_counter(3, "ordinal"), "3rd");
        assert_eq!(format_counter(11, "ordinal"), "11th");
        assert_eq!(format_counter(21, "ordinal"), "21st");
        assert_eq!(format_counter(21, "cardinalText"), "Twenty-one");
        assert_eq!(format_counter(1, "ordinalText"), "First");
        assert_eq!(format_counter(21, "ordinalText"), "Twenty-first");
        assert_eq!(format_counter(5, "numberInDash"), "- 5 -");
        assert_eq!(format_counter(2, "chicago"), "†");
    }

    #[test]
    fn rtl_level_rpr_applies_complex_script_overrides() {
        let xml = format!(
            r#"<w:numbering {W_NS_DECL}>
  <w:abstractNum w:abstractNumId="4">
    <w:lvl w:ilvl="0">
      <w:start w:val="1"/>
      <w:numFmt w:val="hebrew1"/>
      <w:lvlText w:val="(%1)"/>
      <w:rPr>
        <w:rFonts w:cs="David"/>
        <w:bCs/>
        <w:szCs w:val="28"/>
      </w:rPr>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="9"><w:abstractNumId w:val="4"/></w:num>
</w:numbering>"#
        );
        let (styles, mut eng) = make_engine(&xml);
        let mut p = styles.base_ppr();
        p.num_id = Some(9);
        p.bidi = true;
        let lbl = eng.next_label(&p).unwrap();
        assert_eq!(lbl.text, "(א)");
        assert!(lbl.rpr.font.starts_with("David"), "font={}", lbl.rpr.font);
        assert_eq!(lbl.rpr.size_pt, 14.0);
        assert!(lbl.rpr.bold);
    }

    #[test]
    fn numbering_bullet_replaces_symbol_font_with_paragraph_font() {
        let xml = format!(
            r#"<w:numbering {W_NS_DECL}>
  <w:abstractNum w:abstractNumId="3">
    <w:lvl w:ilvl="0">
      <w:numFmt w:val="bullet"/>
      <w:lvlText w:val="&#xF0B7;"/>
      <w:rPr><w:rFonts w:ascii="Symbol" w:hAnsi="Symbol"/></w:rPr>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="7"><w:abstractNumId w:val="3"/></w:num>
</w:numbering>"#
        );
        let (styles, mut eng) = make_engine(&xml);
        let mut p = styles.base_ppr();
        p.num_id = Some(7);
        p.rpr.font = "Times New Roman".to_string();
        let lbl = eng.next_label(&p).unwrap();
        assert_eq!(lbl.text, "•");
        assert_eq!(lbl.rpr.font, "Times New Roman");
        assert_eq!(lbl.metric_font.as_deref(), Some("Symbol"));
    }

    #[test]
    fn clean_bullet_preserves_unicode_glyphs_for_unicode_symbol_fonts() {
        assert_eq!(clean_bullet("●", Some("Noto Sans Symbols")), "●");
        assert_eq!(clean_bullet("▪", Some("Noto Sans Symbols")), "▪");
        assert_eq!(clean_bullet("●", Some("Segoe UI Symbol")), "●");
        assert_eq!(clean_bullet("●", Some("Symbol")), "●");
        assert_eq!(clean_bullet("\u{f0b7}", Some("Symbol")), "•");
        assert_eq!(clean_bullet("\u{f0a7}", Some("Wingdings")), "▪");
        assert_eq!(clean_bullet("o", Some("Symbol")), "◦");
        assert_eq!(clean_bullet("o", Some("Courier New")), "o");
    }

    #[test]
    fn rtl_bullet_preserves_symbol_mapping_instead_of_complex_font() {
        let xml = format!(
            r#"<w:numbering {W_NS_DECL}>
  <w:abstractNum w:abstractNumId="5">
    <w:lvl w:ilvl="0">
      <w:numFmt w:val="bullet"/>
      <w:lvlText w:val="&#xF0B7;"/>
      <w:rPr>
        <w:rFonts w:ascii="Symbol" w:hAnsi="Symbol" w:cs="Simplified Arabic"/>
        <w:rtl/>
      </w:rPr>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="12"><w:abstractNumId w:val="5"/></w:num>
</w:numbering>"#
        );
        let (styles, mut eng) = make_engine(&xml);
        let mut p = styles.base_ppr();
        p.num_id = Some(12);
        p.bidi = true;
        p.rpr.font = "Simplified Arabic".to_string();
        let lbl = eng.next_label(&p).unwrap();
        assert_eq!(lbl.text, "•");
        assert_eq!(lbl.metric_font.as_deref(), Some("Symbol"));
        assert_eq!(lbl.rpr.font, "Simplified Arabic");
    }

    #[test]
    fn bullet_courier_o_and_symbol_ignore_inherited_paragraph_mark_bold() {
        let xml = format!(
            r#"<w:numbering {W_NS_DECL}>
  <w:abstractNum w:abstractNumId="6">
    <w:lvl w:ilvl="0">
      <w:numFmt w:val="bullet"/>
      <w:lvlText w:val="&#xF0B7;"/>
      <w:rPr><w:rFonts w:ascii="Symbol" w:hAnsi="Symbol"/></w:rPr>
    </w:lvl>
    <w:lvl w:ilvl="1">
      <w:numFmt w:val="bullet"/>
      <w:lvlText w:val="o"/>
      <w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New" w:cs="Courier New"/></w:rPr>
    </w:lvl>
    <w:lvl w:ilvl="2">
      <w:numFmt w:val="bullet"/>
      <w:lvlText w:val="o"/>
      <w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/><w:b/></w:rPr>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="14"><w:abstractNumId w:val="6"/></w:num>
</w:numbering>"#
        );
        let (styles, mut eng) = make_engine(&xml);
        let mut mark = styles.base_ppr().rpr;
        mark.bold = true;
        mark.size_pt = 12.0;

        let mut p0 = styles.base_ppr();
        p0.num_id = Some(14);
        p0.num_ilvl = 0;
        p0.p_mark_rpr = Some(mark.clone());
        let lbl0 = eng.next_label(&p0).unwrap();
        assert_eq!(lbl0.text, "•");
        assert!(!lbl0.rpr.bold);

        let mut p1 = styles.base_ppr();
        p1.num_id = Some(14);
        p1.num_ilvl = 1;
        p1.p_mark_rpr = Some(mark.clone());
        let lbl1 = eng.next_label(&p1).unwrap();
        assert_eq!(lbl1.text, "o");
        assert_eq!(lbl1.rpr.font, "Courier New");
        assert!(!lbl1.rpr.bold);

        let mut p2 = styles.base_ppr();
        p2.num_id = Some(14);
        p2.num_ilvl = 2;
        p2.p_mark_rpr = Some(mark);
        let lbl2 = eng.next_label(&p2).unwrap();
        assert_eq!(lbl2.text, "o");
        assert!(lbl2.rpr.bold);
    }

    #[test]
    fn cjk_counting_formats_standard_and_myriad_numbers() {
        assert_eq!(to_cjk_counting(1, false), "一");
        assert_eq!(to_cjk_counting(10, false), "十");
        assert_eq!(to_cjk_counting(11, false), "十一");
        assert_eq!(to_cjk_counting(25, false), "二十五");
        assert_eq!(to_cjk_counting(100, false), "一百");
        assert_eq!(to_cjk_counting(105, false), "一百零五");
        assert_eq!(to_cjk_counting(1020, false), "一千零二十");
        assert_eq!(to_cjk_counting(10_005, false), "一万五");
        assert_eq!(to_cjk_counting(10_005, true), "一萬五");
    }

    #[test]
    fn list_label_tracks_explicit_level_font_flag() {
        let xml = format!(
            r#"<w:numbering {W_NS_DECL}>
  <w:abstractNum w:abstractNumId="7">
    <w:lvl w:ilvl="0">
      <w:numFmt w:val="bullet"/>
      <w:lvlText w:val="●"/>
      <w:rPr><w:rFonts w:ascii="Noto Sans Symbols" w:hAnsi="Noto Sans Symbols"/></w:rPr>
    </w:lvl>
    <w:lvl w:ilvl="1">
      <w:numFmt w:val="bullet"/>
      <w:lvlText w:val="●"/>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="15"><w:abstractNumId w:val="7"/></w:num>
</w:numbering>"#
        );
        let (styles, mut eng) = make_engine(&xml);
        let mut p0 = styles.base_ppr();
        p0.num_id = Some(15);
        p0.num_ilvl = 0;
        let lbl0 = eng.next_label(&p0).unwrap();
        assert!(lbl0.explicit_font);

        let mut p1 = styles.base_ppr();
        p1.num_id = Some(15);
        p1.num_ilvl = 1;
        let lbl1 = eng.next_label(&p1).unwrap();
        assert!(!lbl1.explicit_font);
    }
}
