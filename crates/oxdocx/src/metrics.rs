//! Точные метрики шрифтов Microsoft Word (OS/2 + hhea) через ttf-parser
//! с кроссплатформенным маппингом на открытые метрически-совместимые шрифты.
use crate::bidi::complex_theme::EMBEDDED_BIZ_UDP_GOTHIC_METRICS;
use crate::embedded_fonts::EmbeddedFont;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};
use ttf_parser::Face;

#[derive(Debug, Clone)]
pub struct FontMetrics {
    pub family: String,
    pub typst_family: String,
    pub word_single_ratio: f64,
    pub typst_box_ratio: f64,
    pub ascent_ratio: f64,
    pub descent_ratio: f64,
    pub win_ascent_ratio: f64,
    #[allow(dead_code)]
    pub win_descent_ratio: f64,
    pub ext_leading_ratio: f64,
}

impl FontMetrics {
    pub fn default_tnr() -> Self {
        Self {
            family: "Times New Roman".to_string(),
            typst_family: "Times New Roman".to_string(),
            word_single_ratio: 2355.0 / 2048.0,
            typst_box_ratio: 1862.0 / 2048.0,
            ascent_ratio: 1420.0 / 2048.0,
            descent_ratio: 442.0 / 2048.0,
            win_ascent_ratio: 1825.0 / 2048.0,
            win_descent_ratio: 443.0 / 2048.0,
            ext_leading_ratio: 87.0 / 2048.0,
        }
    }
}

#[derive(Debug, Clone, Default)]
struct FontRuntimeConfig {
    pure_rust: bool,
    custom_font_dirs: Vec<PathBuf>,
}

static RUNTIME_CFG: OnceLock<RwLock<FontRuntimeConfig>> = OnceLock::new();
static METRICS_CACHE: OnceLock<RwLock<HashMap<(String, bool, bool), FontMetrics>>> = OnceLock::new();
static RAW_METRICS_CACHE: OnceLock<RwLock<HashMap<String, [Option<FontMetrics>; 4]>>> = OnceLock::new();
static FILE_INDEX_CACHE: OnceLock<RwLock<Option<FontIndex>>> = OnceLock::new();
static NORM_FONT_CACHE: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();
static CYR_SUPPORT_CACHE: OnceLock<RwLock<HashMap<String, bool>>> = OnceLock::new();
static GLYPH_SUPPORT_CACHE: OnceLock<RwLock<HashMap<(String, char), bool>>> = OnceLock::new();
static TYPST_FAMILY_CACHE: OnceLock<RwLock<HashMap<(PathBuf, u32), Option<String>>>> = OnceLock::new();
static FURNITURE_FONT_BYTES_CACHE: OnceLock<RwLock<HashMap<PathBuf, Arc<Vec<u8>>>>> = OnceLock::new();
static MEMORY_FONT_BYTES: OnceLock<RwLock<HashMap<PathBuf, Arc<Vec<u8>>>>> = OnceLock::new();

const LIST_MARKERS: [char; 6] = ['\u{2022}', '\u{25aa}', '\u{25a0}', '\u{25cb}', '\u{25cf}', '\u{25e6}'];

#[derive(Debug, Clone)]
struct EmbeddedFontEntry {
    declared_low: String,
    actual_family: String,
    actual_low: String,
    bold: bool,
    italic: bool,
    supports_cyrillic: bool,
    list_marker_coverage: u8,
    from_cloud: bool,
    metrics: FontMetrics,
}

impl EmbeddedFontEntry {
    fn primary_fallback(&self) -> &'static str {
        // Word's generated subset name carries no family classification.
        let family = if self.actual_low.starts_with("___wrd_embed_sub_") {
            &self.declared_low
        } else {
            &self.actual_low
        };
        embedded_primary_fallback(family)
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct DocFontContext {
    has_cjk: bool,
    prefer_noto_arabic: bool,
    has_rtl_character_spacing: bool,
    references_embedded_fonts: Option<bool>,
}

/// Captured per-document font context and `<w:altName>` map preserved across the
/// `extract -> layout -> render` boundary in the direct Word layout pipeline.
#[derive(Debug, Clone, Default)]
pub(crate) struct DocFontSnapshot {
    alternates: Option<HashMap<String, String>>,
    context: DocFontContext,
}

/// Captures the active thread-local document font context and alternate table while
/// an [`EmbeddedFontMetricsGuard`] is live.
pub(crate) fn snapshot_doc_font_state() -> DocFontSnapshot {
    DocFontSnapshot {
        alternates: DOC_FONT_ALTERNATES.with(|d| d.borrow().clone()),
        context: DOC_FONT_CONTEXT.with(Cell::get),
    }
}

thread_local! {
    static EMBEDDED_FONTS_TLS: RefCell<Vec<EmbeddedFontEntry>> = const { RefCell::new(Vec::new()) };
    static FONT_ALTERNATES: RefCell<Option<HashMap<String, String>>> = const { RefCell::new(None) };
    static STAGED_DOC_FONT_ALTERNATES: RefCell<Option<HashMap<String, String>>> = const { RefCell::new(None) };
    static DOC_FONT_ALTERNATES: RefCell<Option<HashMap<String, String>>> = const { RefCell::new(None) };
    static STAGED_DOC_FONT_CONTEXT: Cell<DocFontContext> = Cell::new(DocFontContext::default());
    static DOC_FONT_CONTEXT: Cell<DocFontContext> = Cell::new(DocFontContext::default());
}

pub(crate) fn contains_cjk_utf8(data: &[u8]) -> bool {
    data.windows(3).any(|prefix| {
        matches!(
            prefix,
            [0xE1, 0x84..=0x87, 0x80..=0xBF]
                | [0xE3..=0xED, 0x80..=0xBF, 0x80..=0xBF]
                | [0xEF, 0xA4..=0xAB | 0xBC..=0xBE, 0x80..=0xBF]
                | [0xF0, 0xA0..=0xAF, 0x80..=0xBF]
        )
    })
}

fn is_cjk_text_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x11FF
            | 0x3040..=0x30FF
            | 0x3130..=0x318F
            | 0x31F0..=0x31FF
            | 0x3400..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
            | 0xFF66..=0xFF9F
            | 0x20000..=0x2FA1F
    )
}

fn parts_contain_cjk(parts: &HashMap<String, Vec<u8>>) -> bool {
    parts.iter().any(|(path, data)| {
        path.strip_prefix("word/").is_some_and(|part| {
            part == "document.xml"
                || part == "footnotes.xml"
                || part == "endnotes.xml"
                || part == "comments.xml"
                || ((part.starts_with("header") || part.starts_with("footer"))
                    && part.ends_with(".xml"))
        }) && contains_cjk_utf8(data)
            && std::str::from_utf8(data)
                .ok()
                .and_then(|xml| roxmltree::Document::parse(xml).ok())
                .is_some_and(|doc| {
                    doc.descendants().any(|n| {
                        n.is_element()
                            && (crate::xml_util::is_w(n, "t") || crate::xml_util::is_w(n, "delText"))
                            && n.text().unwrap_or_default().chars().any(is_cjk_text_char)
                    })
                })
    })
}

#[inline]
fn doc_has_cjk() -> bool {
    DOC_FONT_CONTEXT.with(|context| context.get().has_cjk)
}

pub(crate) fn doc_prefers_noto_arabic() -> bool {
    DOC_FONT_CONTEXT.with(|context| context.get().prefer_noto_arabic)
}

pub(crate) fn doc_has_rtl_character_spacing() -> bool {
    DOC_FONT_CONTEXT.with(|context| context.get().has_rtl_character_spacing)
}

fn is_open_cjk_conditional_name(raw: &str) -> bool {
    let low = raw
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .to_lowercase();
    if matches!(ms_japanese_family(&low), Some("MS Mincho" | "MS PMincho"))
        || low.eq_ignore_ascii_case(EMBEDDED_BIZ_UDP_GOTHIC_METRICS)
    {
        return true;
    }
    matches!(
        low.as_str(),
        "simhei"
            | "黑体"
            | "黑體"
            | "kaiti"
            | "楷体"
            | "楷體"
            | "fangsong"
            | "仿宋"
            | "yu mincho"
            | "游明朝"
            | "pmingliu"
            | "mingliu"
            | "新細明體"
            | "細明體"
            | "hgmarugothicmpro"
            | "hg丸ｺﾞｼｯｸm-pro"
            | "meiryo"
            | "メイリオ"
    )
}

fn is_unsafe_body_alt_target(cand_low: &str) -> bool {
    !cand_low.is_ascii()
        || matches!(
            cand_low,
            "calibri"
                | "ms gothic"
                | "ms pgothic"
                | "ms ui gothic"
                | "ms mincho"
                | "ms pmincho"
                | "yu gothic"
                | "yu gothic light"
                | "yu gothic medium"
                | "yu gothic ui"
                | "yu mincho"
                | "meiryo"
                | "meiryo ui"
                | "malgun gothic"
                | "malgun gothic semilight"
                | "simsun"
                | "nsimsun"
                | "simhei"
                | "microsoft yahei"
                | "microsoft yahei ui"
                | "microsoft jhenghei"
                | "microsoft jhenghei light"
                | "dengxian"
                | "dengxian light"
                | "pmingliu"
                | "mingliu"
                | "kaiti"
                | "fangsong"
                | "batang"
                | "gulim"
                | "gungsuh"
                | "cambria math"
                | "symbol"
                | "wingdings"
                | "wingdings 2"
                | "wingdings 3"
                | "webdings"
                | "segoe print"
                | "segoe script"
                | "segoe ui symbol"
                | "segoe ui emoji"
                | "dokchampa"
                | "sylfaen"
                | "arial unicode ms"
        )
}

/// Returns whether `declared_low -> alternate` from `word/fontTable.xml` is a safe
/// body/run substitution (only for absent, non-canonical, non-embedded families whose
/// alternate target is available in the active profile).
pub(crate) fn is_safe_font_table_alt(declared_low: &str, alternate: &str) -> bool {
    can_use_font_alternate(declared_low, alternate, &[])
}

fn can_use_font_alternate(declared_low: &str, alternate: &str, fonts: &[EmbeddedFont]) -> bool {
    if declared_low.len() <= 2
        || !declared_low.chars().any(char::is_alphabetic)
        || declared_low.starts_with("lohit ")
        || canonical_known_name(declared_low).is_some()
        || fallback_font(declared_low).is_some()
        || find_font_file_exact(declared_low, false, false).is_some()
        || lookup_embedded_regular_family(declared_low).is_some()
        || open_script_family(declared_low).is_some()
        || is_office_cloud_sans_fallback(declared_low)
    {
        return false;
    }
    let candidate = alternate.trim().to_lowercase();
    // A generated CID family name carries no typeface information. Use its
    // explicit Calibri alias after checking that the CID face is unavailable.
    let cid_uses_calibri = candidate == "calibri"
        && declared_low.strip_prefix("cidfont+").is_some_and(|suffix| {
            !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
        });
    // Calibri is also a generic placeholder in exported font tables. A
    // regular face packaged under the alternate name confirms the choice.
    // The open profile may still need a metric equivalent for that face.
    let packaged = fonts.iter().find(|font| {
        !font.from_cloud && !font.bold && !font.italic
            && font.declared_family.eq_ignore_ascii_case(alternate)
    });
    let confirmed_calibri = cid_uses_calibri || (candidate == "calibri" && packaged.is_some());
    if candidate.is_empty()
        || (declared_low.is_ascii() && is_unsafe_body_alt_target(&candidate) && !confirmed_calibri)
    {
        return false;
    }
    let exists = |family: &str| find_font_file_exact(family, false, false).is_some();
    let cloud_loaded = candidate != "calibri"
        && fonts.iter().any(|font| {
            font.from_cloud
                && !font.bold
                && !font.italic
                && font.declared_family.eq_ignore_ascii_case(alternate)
        });
    let cand_alias = localized_cjk_family_alias(&candidate)
        .or_else(|| cjk_cloud_alias_low(alternate))
        .unwrap_or(candidate.as_str());
    exists(&candidate)
        || cloud_loaded
        || (cand_alias != candidate && exists(cand_alias))
        || open_metric_equivalents(cand_alias)
            .iter()
            .any(|family| exists(&family.to_ascii_lowercase()))
        || packaged.is_some_and(|font| {
            !is_pure_rust() || crate::embedded_fonts::open_document_font_allowed(&font.data)
        })
}

/// Stages body-safe `<w:altName>` mappings from `word/fontTable.xml` for the document
/// currently being loaded, after embedded and optional cloud faces are attached.
pub(crate) fn stage_doc_font_alternates(
    parts: &HashMap<String, Vec<u8>>,
    fonts: &[EmbeddedFont],
) {
    let mut aliases = crate::embedded_fonts::font_table_explicit_alternates(parts);
    for (declared, target) in crate::embedded_fonts::font_table_theme_serif_alternates(parts) {
        aliases.entry(declared).or_insert(target);
    }
    aliases.retain(|declared, alternate| {
        if fonts.iter().any(|ef| {
            let matches = ef.declared_family.to_lowercase() == *declared
                || ef.actual_family.to_lowercase() == *declared;
            matches && (!is_pure_rust() || crate::embedded_fonts::open_document_font_allowed(&ef.data))
        }) {
            return false;
        }
        can_use_font_alternate(declared, alternate, fonts)
    });
    STAGED_DOC_FONT_ALTERNATES.with(|slot| {
        slot.replace((!aliases.is_empty()).then_some(aliases));
    });
    STAGED_DOC_FONT_CONTEXT.with(|slot| {
        slot.set(DocFontContext {
            has_cjk: parts_contain_cjk(parts),
            has_rtl_character_spacing: crate::bidi::has_rtl_character_spacing(parts),
            prefer_noto_arabic: is_pure_rust()
                && crate::bidi::complex_theme::has_auto_traditional_arabic_lines(parts),
            references_embedded_fonts: parts_reference_embedded_fonts(parts, fonts),
        });
    });
}

fn parts_reference_embedded_fonts(
    parts: &HashMap<String, Vec<u8>>,
    fonts: &[EmbeddedFont],
) -> Option<bool> {
    let names: Vec<_> = fonts
        .iter()
        .filter(|font| !font.from_cloud)
        .flat_map(|font| [&font.declared_family, &font.actual_family])
        .map(|name| name.trim().to_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    if names.is_empty() {
        return None;
    }
    // Built-in families and aliases can be selected by a default or a
    // fallback even when the package has no explicit reference to them.
    if names.iter().any(|name| {
        canonical_known_name(name).is_some() || fallback_font(name).is_some()
    }) {
        return Some(true);
    }
    let mentions_font = |value: &str| {
        let value = value.to_lowercase();
        names.iter().any(|name| value.contains(name.as_str()))
    };
    Some(parts.iter().any(|(path, bytes)| {
        if !path.ends_with(".xml") {
            return false;
        }
        let Some(doc) = std::str::from_utf8(bytes)
            .ok()
            .and_then(|xml| roxmltree::Document::parse(xml).ok())
        else {
            return true;
        };
        let root = doc.root_element();
        let font_table = crate::xml_util::is_w(root, "fonts");
        doc.descendants().any(|node| {
            // A declaration alone does not affect wrapping. Keep alternate
            // names and inspect styles, numbering, theme and drawing references.
            (!font_table || crate::xml_util::is_w(node, "altName"))
                && node.attributes().any(|attr| mentions_font(attr.value()))
        })
    }))
}

pub(crate) struct FurnitureFontAlternates {
    active: bool,
}

impl FurnitureFontAlternates {
    pub(crate) fn enter(
        parts: &HashMap<String, Vec<u8>>,
        used_in_flow: impl Fn(&str) -> bool,
    ) -> Self {
        FONT_ALTERNATES.with(|active| {
            if active.borrow().is_some() {
                // A textbox within the same header uses the owning document's table.
                return Self { active: false };
            }
            let mut aliases = crate::embedded_fonts::font_table_alternates(parts);
            aliases.retain(|declared, alternate| {
                if canonical_known_name(declared).is_some()
                    || find_font_file_exact(declared, false, false).is_some()
                    || lookup_embedded_regular_family(declared).is_some()
                    || open_script_family(declared).is_some()
                {
                    return false;
                }
                let candidate = alternate.to_lowercase();
                let exists = |family: &str| find_font_file_exact(family, false, false).is_some();
                (exists(&candidate) || open_metric_equivalents(&candidate).iter()
                    .any(|family| exists(&family.to_ascii_lowercase())))
                    && used_in_flow(declared)
            });
            active.replace(Some(aliases));
            Self { active: true }
        })
    }
}

impl Drop for FurnitureFontAlternates {
    fn drop(&mut self) {
        if self.active {
            FONT_ALTERNATES.with(|aliases| aliases.replace(None));
        }
    }
}

pub(crate) fn font_table_alternate(name: Option<&str>) -> Option<String> {
    let key = name?.trim().to_lowercase();
    if key.is_empty() {
        return None;
    }
    let unquoted = key.trim_matches('"').trim_matches('\'');
    let lookup = |map: &HashMap<String, String>| {
        map.get(&key)
            .or_else(|| (unquoted != key && !unquoted.is_empty()).then(|| map.get(unquoted)).flatten())
            .cloned()
    };
    let from_furniture = FONT_ALTERNATES.with(|aliases| aliases.borrow().as_ref().and_then(lookup));
    if from_furniture.is_some() {
        return from_furniture;
    }
    DOC_FONT_ALTERNATES.with(|aliases| aliases.borrow().as_ref().and_then(lookup))
}

/// Потокобезопасный RAII-гвард, делающий встроенные `.odttf`-шрифты текущего `.docx`
/// видимыми для резолвера шрифтов и метрик на время компиляции документа.
pub struct EmbeddedFontMetricsGuard {
    prev: Vec<EmbeddedFontEntry>,
    prev_doc_alternates: Option<HashMap<String, String>>,
    prev_doc_font_context: DocFontContext,
}

impl EmbeddedFontMetricsGuard {
    pub fn enter(fonts: &[EmbeddedFont]) -> Self {
        let staged = STAGED_DOC_FONT_ALTERNATES.with(|s| s.borrow().clone());
        let staged_context = STAGED_DOC_FONT_CONTEXT.with(Cell::get);
        Self::enter_inner(fonts, staged, staged_context)
    }

    pub(crate) fn enter_with_snapshot(fonts: &[EmbeddedFont], snapshot: &DocFontSnapshot) -> Self {
        Self::enter_inner(fonts, snapshot.alternates.clone(), snapshot.context)
    }

    fn enter_inner(
        fonts: &[EmbeddedFont],
        doc_alternates: Option<HashMap<String, String>>,
        doc_context: DocFontContext,
    ) -> Self {
        let mut entries = Vec::with_capacity(fonts.len());
        let open = !fonts.is_empty() && is_pure_rust();
        for ef in fonts {
            if ef.from_cloud && prefers_office_theme_fallback(&ef.declared_family) {
                continue;
            }
            if open && !crate::embedded_fonts::open_document_font_allowed(&ef.data) {
                continue;
            }
            if let Some(m) =
                read_metrics_from_bytes(&ef.data, &ef.declared_family, &ef.actual_family)
            {
                entries.push(EmbeddedFontEntry {
                    declared_low: ef.declared_family.to_lowercase(),
                    actual_family: ef.actual_family.clone(),
                    actual_low: ef.actual_family.to_lowercase(),
                    bold: ef.bold,
                    italic: ef.italic,
                    supports_cyrillic: ef.supports_cyrillic,
                    list_marker_coverage: list_marker_coverage(&ef.data),
                    from_cloud: ef.from_cloud,
                    metrics: m,
                });
            }
        }
        let prev = EMBEDDED_FONTS_TLS.with(|c| c.replace(entries));
        let prev_doc_alternates = DOC_FONT_ALTERNATES.with(|d| d.replace(doc_alternates));
        let prev_doc_font_context = DOC_FONT_CONTEXT.with(|context| context.replace(doc_context));
        Self {
            prev,
            prev_doc_alternates,
            prev_doc_font_context,
        }
    }
}

impl Drop for EmbeddedFontMetricsGuard {
    fn drop(&mut self) {
        let prev = std::mem::take(&mut self.prev);
        EMBEDDED_FONTS_TLS.with(|c| {
            *c.borrow_mut() = prev;
        });
        let prev_alt = self.prev_doc_alternates.take();
        DOC_FONT_ALTERNATES.with(|d| {
            d.replace(prev_alt);
        });
        DOC_FONT_CONTEXT.with(|context| context.set(self.prev_doc_font_context));
    }
}

fn has_any_tls_fonts() -> bool {
    EMBEDDED_FONTS_TLS.with(|c| !c.borrow().is_empty())
}

pub(crate) fn has_active_embedded_fonts() -> bool {
    DOC_FONT_CONTEXT.with(|context| context.get().references_embedded_fonts != Some(false))
        && EMBEDDED_FONTS_TLS.with(|c| c.borrow().iter().any(|e| !e.from_cloud))
}

/// Fast check whether any active embedded/native font in TLS could affect
/// resolution or metrics of `name`. Allows ordinary system/open fonts
/// (Times New Roman, Arial, Calibri, ...) to keep hitting global caches
/// even when a document adds per-document faces (e.g. Simplified Arabic, David).
pub(crate) fn cjk_cloud_alias_low(raw: &str) -> Option<&'static str> {
    let name = raw.trim().trim_matches('"').trim_matches('\'');
    match ms_japanese_family(name) {
        Some("MS Mincho") => return Some("ms mincho"),
        Some("MS PMincho") => return Some("ms pmincho"),
        _ => {}
    }
    let low = name.to_lowercase();
    if let Some((_, aliases)) = CHINESE_CLOUD_FAMILIES
        .iter()
        .find(|(_, aliases)| aliases.contains(&low.as_str()))
    {
        return aliases.first().copied();
    }
    match low.as_str() {
        "yu mincho" | "游明朝" => Some("yu mincho"),
        "hgmarugothicmpro" | "hg丸ｺﾞｼｯｸm-pro" => Some("hgmarugothicmpro"),
        "dengxian" | "等线" | "等線" | "dengxian light" | "等线 light" | "等線 light" => {
            Some("dengxian")
        }
        "simhei" | "黑体" | "黑體" => Some("simhei"),
        "meiryo" | "メイリオ" => Some("meiryo"),
        "meiryo ui" => Some("meiryo ui"),
        "kaiti" | "楷体" | "楷體" | "楷体_gb2312" | "楷體_gb2312" => Some("kaiti"),
        "fangsong" | "仿宋" | "仿宋_gb2312" => Some("fangsong"),
        "pmingliu" | "新細明體" | "新细明体" => Some("pmingliu"),
        "urdu typesetting" => Some("urdu typesetting"),
        _ => None,
    }
}

fn embedded_affects_family(name: Option<&str>) -> bool {
    if is_pure_rust() && name.is_some_and(is_open_cjk_conditional_name) {
        return true;
    }
    EMBEDDED_FONTS_TLS.with(|c| {
        let b = c.borrow();
        if b.is_empty() {
            return false;
        }
        let clean = name
            .unwrap_or("")
            .trim()
            .trim_matches('"')
            .trim_matches('\'');
        let low = clean.to_lowercase();
        let fb_low = fallback_font(&low).map(|s| s.to_ascii_lowercase());
        let canon_low = canonical_known_name(&low).map(|s| s.to_ascii_lowercase());
        let cloud_low = cjk_cloud_alias_low(&low);
        b.iter().any(|e| {
            e.declared_low == low
                || e.actual_low == low
                || cloud_low.is_some_and(|f| e.declared_low == f || e.actual_low == f)
                || fb_low
                    .as_deref()
                    .is_some_and(|f| e.declared_low == f || e.actual_low == f)
                || canon_low
                    .as_deref()
                    .is_some_and(|f| e.declared_low == f || e.actual_low == f)
                // If an embedded font overrides one of the generic fallback targets,
                // be conservative and bypass global caches for unknown families too.
                || matches!(
                    e.declared_low.as_str(),
                    "times new roman" | "arial" | "calibri" | "courier new"
                )
        })
    })
}

fn lookup_embedded_regular_family(low: &str) -> Option<String> {
    let cloud_low = cjk_cloud_alias_low(low);
    EMBEDDED_FONTS_TLS.with(|c| {
        let b = c.borrow();
        b.iter()
            .find(|e| {
                (e.declared_low == low
                    || e.actual_low == low
                    || cloud_low.is_some_and(|f| e.declared_low == f || e.actual_low == f))
                    && !e.bold
                    && !e.italic
            })
            .map(|e| e.actual_family.clone())
    })
}

pub fn lookup_embedded_font_for_style(orig: &str, bold: bool, italic: bool) -> Option<String> {
    with_embedded_font_for_style(orig, bold, italic, |font| font.actual_family.clone())
}

fn with_embedded_font_for_style<T>(
    orig: &str,
    bold: bool,
    italic: bool,
    f: impl FnOnce(&EmbeddedFontEntry) -> T,
) -> Option<T> {
    if !has_any_tls_fonts() {
        return None;
    }
    let low = orig.trim().trim_matches('"').trim_matches('\'').to_lowercase();
    if low.is_empty() {
        return None;
    }
    with_embedded_entry(&low, bold, italic, f)
}

fn fills_missing_style(
    index: &FontIndex,
    family: &str,
    requested: (bool, bool),
    embedded: &EmbeddedFontEntry,
) -> bool {
    if embedded.from_cloud || (embedded.bold, embedded.italic) != requested {
        return false;
    }
    // Unknown metadata (e.g. a filename-only alias) retains native priority.
    index.has_style(family, requested.0, requested.1) == Some(false)
}

// The metrics and the emitted font stack must refer to the same style slot.
// A lone bold or italic subset cannot supply a missing regular face.
fn with_embedded_entry<T>(
    low: &str,
    bold: bool,
    italic: bool,
    f: impl FnOnce(&EmbeddedFontEntry) -> T,
) -> Option<T> {
    let cloud_low = cjk_cloud_alias_low(low);
    let matches_entry = |e: &EmbeddedFontEntry| {
        e.declared_low == low
            || e.actual_low == low
            || cloud_low.is_some_and(|f| e.declared_low == f || e.actual_low == f)
    };
    EMBEDDED_FONTS_TLS.with(|c| {
        let b = c.borrow();
        let selected = b.iter()
            .find(|e| matches_entry(e) && e.bold == bold && e.italic == italic)
            .or_else(|| b.iter().find(|e| matches_entry(e) && !e.bold && !e.italic))?;
        // The file resolver can return a regular face for a bold/italic request.
        // Use the packaged style in that case, for both layout and rendering.
        if find_font_file_exact(low, bold, italic).is_some()
            && !with_active_file_index(|index| fills_missing_style(index, low, (bold, italic), selected))
        {
            return None;
        }
        Some(f(selected))
    })
}

fn list_marker_coverage(data: &[u8]) -> u8 {
    let Ok(face) = Face::parse(data, 0) else {
        return 0;
    };
    LIST_MARKERS.iter().enumerate().fold(0, |coverage, (i, &ch)| {
        let present = face.glyph_index(ch).is_some_and(|glyph| glyph.0 != 0);
        coverage | (u8::from(present) << i)
    })
}

/// Resolve the outlines and line metrics of a marker supplied by the
/// fallback of an embedded face that lacks that glyph.
pub(crate) fn embedded_marker_fallback(
    family: &str,
    bold: bool,
    italic: bool,
    ch: char,
) -> Option<&'static str> {
    let i = LIST_MARKERS.iter().position(|&marker| marker == ch)?;
    let fallback = with_embedded_font_for_style(family, bold, italic, |font| {
        (font.list_marker_coverage & (1 << i) == 0)
            .then(|| font.primary_fallback())
    })??;
    let resolved = normalize_font_name(Some(fallback));
    font_has_glyph(&resolved, ch).then_some(fallback)
}

fn lookup_embedded_metrics(low: &str, bold: bool, italic: bool) -> Option<FontMetrics> {
    with_embedded_entry(low, bold, italic, |entry| entry.metrics.clone())
}

fn runtime_cfg() -> FontRuntimeConfig {
    let lock = RUNTIME_CFG.get_or_init(|| RwLock::new(FontRuntimeConfig::default()));
    lock.read().map(|g| g.clone()).unwrap_or_default()
}

pub fn configure_fonts(pure_rust: bool, custom_font_dirs: Vec<PathBuf>) {
    let lock = RUNTIME_CFG.get_or_init(|| RwLock::new(FontRuntimeConfig::default()));
    if let Ok(mut g) = lock.write() {
        g.pure_rust = pure_rust;
        g.custom_font_dirs = custom_font_dirs;
    }
    if let Some(mem) = MEMORY_FONT_BYTES.get() {
        if let Ok(mut g) = mem.write() {
            g.clear();
        }
    }
    clear_font_caches();
    if let Some(fi) = FILE_INDEX_CACHE.get() {
        if let Ok(mut g) = fi.write() {
            *g = None;
        }
    }
    crate::word_layout::render_krilla::reset_usvg_fontdb();
}

/// Registers in-memory `.ttf`/`.otf` font buffers (used by WebAssembly and embedded hosts)
/// and installs them as the active open-font index. Returns the number of indexed font faces.
pub fn configure_memory_fonts(fonts: Vec<(String, Vec<u8>)>) -> usize {
    let lock = RUNTIME_CFG.get_or_init(|| RwLock::new(FontRuntimeConfig::default()));
    if let Ok(mut g) = lock.write() {
        g.pure_rust = true;
        g.custom_font_dirs.clear();
    }
    clear_font_caches();

    let mut pairs: Vec<(PathBuf, Arc<Vec<u8>>)> = Vec::with_capacity(fonts.len());
    let mut map: HashMap<PathBuf, Arc<Vec<u8>>> = HashMap::with_capacity(fonts.len());
    for (idx, (filename, bytes)) in fonts.into_iter().enumerate() {
        let base = filename
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("font.ttf");
        let vpath = PathBuf::from(format!("mem://{idx}/{base}"));
        let arc = Arc::new(bytes);
        map.insert(vpath.clone(), Arc::clone(&arc));
        pairs.push((vpath, arc));
    }

    let mem_lock = MEMORY_FONT_BYTES.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(mut g) = mem_lock.write() {
        *g = map;
    }

    let (index, face_count) = FontIndex::from_memory_fonts(&pairs);
    let fi_lock = FILE_INDEX_CACHE.get_or_init(|| RwLock::new(None));
    if let Ok(mut g) = fi_lock.write() {
        *g = Some(index);
    }
    crate::word_layout::render_krilla::reset_usvg_fontdb();
    face_count
}

pub(crate) fn memory_font_bytes(path: &std::path::Path) -> Option<Arc<Vec<u8>>> {
    let mem = MEMORY_FONT_BYTES.get()?;
    let g = mem.read().ok()?;
    g.get(path).map(Arc::clone)
}

pub(crate) fn memory_font_buffers() -> Vec<Arc<Vec<u8>>> {
    let Some(mem) = MEMORY_FONT_BYTES.get() else {
        return Vec::new();
    };
    mem.read()
        .map(|g| g.values().map(Arc::clone).collect())
        .unwrap_or_default()
}

fn clear_font_caches() {
    if let Some(mc) = METRICS_CACHE.get() {
        if let Ok(mut g) = mc.write() {
            g.clear();
        }
    }
    if let Some(rmc) = RAW_METRICS_CACHE.get() {
        if let Ok(mut g) = rmc.write() {
            g.clear();
        }
    }
    if let Some(nc) = NORM_FONT_CACHE.get() {
        if let Ok(mut g) = nc.write() {
            g.clear();
        }
    }
    if let Some(cc) = CYR_SUPPORT_CACHE.get() {
        if let Ok(mut g) = cc.write() {
            g.clear();
        }
    }
    if let Some(gc) = GLYPH_SUPPORT_CACHE.get() {
        if let Ok(mut g) = gc.write() {
            g.clear();
        }
    }
    if let Some(tfc) = TYPST_FAMILY_CACHE.get() {
        if let Ok(mut g) = tfc.write() {
            g.clear();
        }
    }
}

/// Pre-builds `FILE_INDEX_CACHE` eagerly so parallel batch workers share one index.
pub(crate) fn prewarm_file_index() {
    with_active_file_index(|_| ());
}

#[allow(dead_code)]
pub fn is_pure_rust() -> bool {
    runtime_cfg().pure_rust
}

pub fn fonts_dir() -> PathBuf {
    let cfg = runtime_cfg();
    if cfg.pure_rust {
        if let Some(first) = cfg.custom_font_dirs.iter().find(|p| p.is_dir()) {
            return first.clone();
        }
    }
    if let Ok(p) = std::env::var("OXDOCX_FONTS_DIR") {
        let pb = PathBuf::from(p);
        if pb.is_dir() {
            return pb;
        }
    }
    #[cfg(windows)]
    {
        let win = PathBuf::from(r"C:\Windows\Fonts");
        if win.is_dir() {
            return win;
        }
    }
    #[cfg(target_os = "macos")]
    {
        for p in ["/Library/Fonts", "/System/Library/Fonts"] {
            let pb = PathBuf::from(p);
            if pb.is_dir() {
                return pb;
            }
        }
    }
    PathBuf::from("/usr/share/fonts")
}

mod aptos;
mod east_asia;
mod font_index;
pub(crate) use oxdocx_metrics::east_asian_font::ms_japanese_family;

pub(crate) use font_index::{
    legacy_narrow_family_name, legacy_variable_family_name, legacy_weight_subfamily_name,
};
use font_index::{FontFace, FontIndex};

pub(crate) use east_asia::{
    CHINESE_CLOUD_FAMILIES, chinese_cloud_aliases, world_cjk_character, world_cjk_font,
};

pub(crate) fn prefers_latin_theme_over_cs(theme_name: &str, cs: Option<&str>) -> bool {
    let low = theme_name.trim().to_ascii_lowercase();
    if aptos::Family::parse(&low).is_some() || is_office_cloud_sans_fallback(&low) {
        return true;
    }
    cs.is_some_and(|name| {
        let cs_low = name.trim().to_ascii_lowercase();
        cs_low.ends_with("(headings cs)") || cs_low.ends_with("(body cs)")
    })
}

pub(crate) fn aptos_cloud_dirs() -> Vec<PathBuf> {
    if is_pure_rust() {
        Vec::new()
    } else {
        aptos::native_cloud_dirs()
    }
}

fn known_font_files(low: &str) -> Option<&'static [&'static str]> {
    if !aptos::Family::is_weight_subfamily(low)
        && let Some(family) = aptos::Family::parse(low)
    {
        return Some(family.ms_files());
    }
    if let Some(files) = aptos::open_files(low) {
        return Some(files);
    }
    match low {
        "times new roman" => Some(&["times.ttf", "timesbd.ttf", "timesi.ttf", "timesbi.ttf"]),
        "arial" => Some(&["arial.ttf", "arialbd.ttf", "ariali.ttf", "arialbi.ttf"]),
        "arial black" => Some(&["ariblk.ttf"]),
        "ebrima" => Some(&["ebrima.ttf", "ebrimabd.ttf"]),
        "dubai" => Some(&["dubai-regular.ttf", "dubai-bold.ttf"]),
        "dubai light" => Some(&["dubai-light.ttf"]),
        "dubai medium" => Some(&["dubai-medium.ttf"]),
        "colonna mt" => Some(&["colonna.ttf"]),
        "calibri" => Some(&["calibri.ttf", "calibrib.ttf", "calibrii.ttf", "calibriz.ttf"]),
        "calibri light" => Some(&["calibril.ttf", "calibril.ttf", "calibrili.ttf", "calibrili.ttf"]),
        "lato" => Some(&[
            "lato-regular.ttf",
            "lato-bold.ttf",
            "lato-italic.ttf",
            "lato-bolditalic.ttf",
        ]),
        "cambria" => Some(&["cambria.ttc", "cambriab.ttf", "cambriai.ttf", "cambriaz.ttf"]),
        "cambria math" => Some(&["cambria.ttc"]),
        "courier new" => Some(&["cour.ttf", "courbd.ttf", "couri.ttf", "courbi.ttf"]),
        "georgia" => Some(&["georgia.ttf", "georgiab.ttf", "georgiai.ttf", "georgiaz.ttf"]),
        "tahoma" => Some(&["tahoma.ttf", "tahomabd.ttf"]),
        "verdana" => Some(&["verdana.ttf", "verdanab.ttf", "verdanai.ttf", "verdanaz.ttf"]),
        "segoe ui" => Some(&["segoeui.ttf", "segoeuib.ttf", "segoeuii.ttf", "segoeuiz.ttf"]),
        "segoe ui light" => Some(&["segoeuil.ttf", "segoeuil.ttf", "seguili.ttf", "seguili.ttf"]),
        "segoe ui semilight" => Some(&["segoeuisl.ttf", "segoeuisl.ttf", "seguisli.ttf", "seguisli.ttf"]),
        "segoe ui semibold" => Some(&["seguisb.ttf", "seguisb.ttf", "seguisbi.ttf", "seguisbi.ttf"]),
        "segoe ui emoji" => Some(&["seguiemj.ttf"]),
        "segoe ui symbol" => Some(&["seguisym.ttf"]),
        "trebuchet ms" => Some(&["trebuc.ttf", "trebucbd.ttf", "trebucit.ttf", "trebucbi.ttf"]),
        "palatino linotype" => Some(&["pala.ttf", "palab.ttf", "palai.ttf", "palabi.ttf"]),
        "baskerville old face" => Some(&["baskvill.ttf"]),
        "garamond" => Some(&["gara.ttf", "garabd.ttf", "garait.ttf"]),
        "book antiqua" => Some(&["bkant.ttf", "antquab.ttf", "antquai.ttf", "antquabi.ttf"]),
        "bookman old style" => Some(&["bookos.ttf", "bookosb.ttf", "bookosi.ttf", "bookosbi.ttf"]),
        "century" => Some(&["century.ttf"]),
        "century schoolbook" => Some(&["censcbk.ttf", "schlbkb.ttf", "schlbki.ttf", "schlbkbi.ttf"]),
        "century gothic" => Some(&["gothic.ttf", "gothicb.ttf", "gothici.ttf", "gothicbi.ttf"]),
        "arial narrow" => Some(&["arialn.ttf", "arialnb.ttf", "arialni.ttf", "arialnbi.ttf"]),
        "gill sans mt" => Some(&["gil_____.ttf", "gilb____.ttf", "gili____.ttf", "gilbi___.ttf"]),
        "franklin gothic book" => Some(&["frabk.ttf", "fradm.ttf", "frabkit.ttf", "fradmit.ttf"]),
        "franklin gothic demi" => Some(&["fradm.ttf", "fradm.ttf", "fradmit.ttf", "fradmit.ttf"]),
        "franklin gothic medium" => Some(&["framd.ttf", "framd.ttf", "framdit.ttf", "framdit.ttf"]),
        "gadugi" => Some(&["gadugi.ttf", "gadugib.ttf"]),
        "cascadia code" => Some(&["cascadiacode.ttf"]),
        "cascadia mono" => Some(&["cascadiamono.ttf"]),
        "corbel" => Some(&["corbel.ttf", "corbelb.ttf", "corbeli.ttf", "corbelz.ttf"]),
        "candara" => Some(&["candara.ttf", "candarab.ttf", "candarai.ttf", "candaraz.ttf"]),
        "constantia" => Some(&["constan.ttf", "constanb.ttf", "constani.ttf", "constanz.ttf"]),
        "lucida sans unicode" => Some(&["l_10646.ttf"]),
        "britannic bold" => Some(&["britanic.ttf"]),
        "nirmala ui" => Some(&["nirmala.ttc"]),
        "consolas" => Some(&["consola.ttf", "consolab.ttf", "consolai.ttf", "consolaz.ttf"]),
        "lucida console" => Some(&["lucon.ttf"]),
        "lucida sans typewriter" => Some(&["ltype.ttf", "ltypeb.ttf", "ltypeo.ttf", "ltypebo.ttf"]),
        "comic sans ms" => Some(&["comic.ttf"]),
        "impact" => Some(&["impact.ttf"]),
        "symbol" => Some(&["symbol.ttf"]),
        "wingdings" => Some(&["wingding.ttf"]),
        "wingdings 2" => Some(&["wingdng2.ttf"]),
        "wingdings 3" => Some(&["wingdng3.ttf"]),
        "webdings" => Some(&["webdings.ttf"]),
        "microsoft yahei" => Some(&["msyh.ttc", "msyhbd.ttc"]),
        "microsoft yahei light" => Some(&["msyhl.ttc"]),
        "simsun" | "nsimsun" => Some(&["simsun.ttc"]),
        "simhei" => Some(&["simhei.ttf"]),
        "kaiti" => Some(&["simkai.ttf"]),
        "fangsong" => Some(&["simfang.ttf"]),
        "dengxian" => Some(&["deng.ttf", "dengb.ttf"]),
        "simplified arabic" => Some(&["simpo.ttf", "simpbdo.ttf"]),
        "traditional arabic" => Some(&["trado.ttf", "tradbdo.ttf"]),
        "arabic typesetting" => Some(&["arabtype.ttf"]),
        "malgun gothic" => Some(&["malgun.ttf", "malgunbd.ttf"]),
        "liberation serif" => Some(&[
            "liberationserif-regular.ttf",
            "liberationserif-bold.ttf",
            "liberationserif-italic.ttf",
            "liberationserif-bolditalic.ttf",
        ]),
        "liberation sans" => Some(&[
            "liberationsans-regular.ttf",
            "liberationsans-bold.ttf",
            "liberationsans-italic.ttf",
            "liberationsans-bolditalic.ttf",
        ]),
        "liberation mono" => Some(&[
            "liberationmono-regular.ttf",
            "liberationmono-bold.ttf",
            "liberationmono-italic.ttf",
            "liberationmono-bolditalic.ttf",
        ]),
        "carlito" => Some(&[
            "carlito-regular.ttf",
            "carlito-bold.ttf",
            "carlito-italic.ttf",
            "carlito-bolditalic.ttf",
        ]),
        "caladea" => Some(&[
            "caladea-regular.ttf",
            "caladea-bold.ttf",
            "caladea-italic.ttf",
            "caladea-bolditalic.ttf",
        ]),
        "stix two math" => Some(&["stixtwomath-regular.otf", "stixtwomath-regular.ttf"]),
        "libertinus math" => Some(&["libertinusmath-regular.otf"]),
        "dejavu math tex gyre" => Some(&["dejavumathtexgyre.ttf"]),
        "dejavu serif" => Some(&[
            "dejavuserif.ttf",
            "dejavuserif-bold.ttf",
            "dejavuserif-italic.ttf",
            "dejavuserif-bolditalic.ttf",
        ]),
        "dejavu sans light" => Some(&["dejavusans-extralight.ttf"]),
        "noto sans sc" => Some(&["notosanssc-regular.otf", "notosanssc-bold.otf"]),
        "noto sans jp" => Some(&["notosansjp-regular.otf", "notosansjp-bold.otf"]),
        "noto sans kr" => Some(&["notosanskr-regular.otf", "notosanskr-bold.otf"]),
        "dejavu sans" => Some(&[
            "dejavusans.ttf",
            "dejavusans-bold.ttf",
            "dejavusans-oblique.ttf",
            "dejavusans-boldoblique.ttf",
        ]),
        "dejavu sans mono" => Some(&[
            "dejavusansmono.ttf",
            "dejavusansmono-bold.ttf",
            "dejavusansmono-oblique.ttf",
            "dejavusansmono-boldoblique.ttf",
        ]),
        _ => None,
    }
}

/// Открытые метрически-совместимые аналоги для системных шрифтов Word
/// (используются только при отсутствии оригинального шрифта в каталогах шрифтов).
fn open_metric_equivalents(low: &str) -> &'static [&'static str] {
    if let Some(family) = aptos::Family::parse(low) {
        return family.alternatives();
    }
    match low {
        "times new roman" => &["Liberation Serif", "DejaVu Serif"],
        "arial" | "arial black" => &["Liberation Sans", "DejaVu Sans"],
        "ebrima" => &["Liberation Sans", "Carlito", "DejaVu Sans"],
        "colonna mt" => &["Liberation Serif", "Caladea", "DejaVu Serif"],
        "lato" => &["Arial", "Liberation Sans", "DejaVu Sans"],
        "open sans" | "open sans semibold" | "open sans light" => {
            &["Arial", "Liberation Sans", "DejaVu Sans"]
        }
        "ubuntu"
        | "fira sans"
        | "fira sans light"
        | "fira sans medium"
        | "fira sans semibold" => &["Arial", "Liberation Sans", "Carlito", "DejaVu Sans"],
        "avenir next lt pro"
        | "avenir next lt pro light"
        | "avenir next lt pro demi"
        | "tenorite"
        | "arial nova" => &["Calibri", "Carlito", "Liberation Sans", "DejaVu Sans"],
        "perpetua" => &["Times New Roman", "Liberation Serif", "Caladea", "DejaVu Serif"],
        "courier new" | "consolas" | "lucida console" | "lucida sans typewriter"
        | "cascadia code" | "cascadia mono" => {
            &["Liberation Mono", "DejaVu Sans Mono"]
        }
        "calibri" | "univers" => &["Carlito", "Liberation Sans", "DejaVu Sans"],
        "calibri light" => &["Carlito OpenCalibriLight", "Carlito", "Liberation Sans", "DejaVu Sans"],
        "cambria" | "georgia" | "palatino linotype" | "book antiqua" | "constantia" => {
            &["Caladea", "Liberation Serif", "DejaVu Serif"]
        }
        // Closer Latin advances than Caladea in the frozen Open catalogs.
        "garamond" | "eb garamond" => &["Linux Libertine G", "Liberation Serif", "DejaVu Serif"],
        "baskerville old face" => &["Liberation Serif", "Caladea", "DejaVu Serif"],
        "amasis mt pro" => &[
            "Liberation Serif",
            "Caladea",
            "DejaVu Serif",
            "Times New Roman",
        ],
        "century" | "century schoolbook" | "bookman old style" => {
            &["Liberation Serif", "DejaVu Serif", "Caladea"]
        }
        "arial narrow" => &[
            "Liberation Sans Narrow",
            "Liberation Sans",
            "Carlito",
            "DejaVu Sans",
        ],
        "cambria math" => &[
            "STIX Two Math",
            "Libertinus Math",
            "New Computer Modern Math",
            "DejaVu Math TeX Gyre",
        ],
        "tahoma" => &["Liberation Sans", "Carlito", "DejaVu Sans"],
        "segoe ui" => &["Carlito OpenSegoe", "Carlito", "Liberation Sans", "DejaVu Sans"],
        "segoe ui light" | "segoe ui semilight" => {
            &["Carlito OpenSegoeUI", "Carlito", "Liberation Sans", "DejaVu Sans"]
        }
        "segoe ui semibold" | "segoe ui variable" => {
            &["Carlito", "Liberation Sans", "DejaVu Sans"]
        }
        "century gothic" => &["Liberation Sans", "Carlito", "DejaVu Sans"],
        // Without bundled fonts, unrelated system fallback does not provide a
        // useful line box. Keep Comic Sans advances with an indexed sans face.
        "comic sans ms" => &["Carlito", "Liberation Sans", "DejaVu Sans"],
        "verdana" | "trebuchet ms" | "gill sans mt"
        | "franklin gothic book" | "franklin gothic demi" | "franklin gothic medium"
        | "gadugi" | "corbel" | "candara" | "lucida sans unicode" | "britannic bold"
        | "nirmala ui" | "malgun gothic" | "dubai" | "dubai light" | "dubai medium" => {
            &["Carlito", "Liberation Sans", "DejaVu Sans"]
        }
        "mangal" => &["Nirmala UI", "Carlito", "Liberation Sans", "DejaVu Sans"],
        "simsun" => &["Liberation Serif", "DejaVu Serif", "DejaVu Sans"],
        "kaiti" | "fangsong" => &["Noto Sans SC", "Liberation Serif", "DejaVu Serif", "DejaVu Sans"],
        "dengxian" => &["Carlito", "Liberation Sans", "DejaVu Sans"],
        "microsoft yahei" => &["Carlito", "Liberation Sans", "DejaVu Sans"],
        "meiryo" | "meiryo ui" => &["Noto Sans JP", "Carlito", "Liberation Sans", "DejaVu Sans"],
        "noto sans arabic ui" => {
            if is_pure_rust() {
                &["Noto Sans Arabic", "DejaVu Sans"]
            } else {
                &["Times New Roman"]
            }
        }
        "segoe ui symbol" => &["DejaVu OpenSegoeSym", "DejaVu Sans", "Liberation Sans"],
        "symbol" => &["DejaVu Serif", "DejaVu Sans", "Liberation Serif"],
        _ => &[],
    }
}

/// Эталонный межстрочный шаг MS Word (`(winAscent + winDescent) / upem` из OS/2)
/// для проприетарных системных шрифтов при подмене на открытые метрические аналоги.
fn known_ms_word_single_ratio(orig_low: &str) -> Option<f64> {
    if aptos::Family::parse(orig_low).is_some() {
        return Some(aptos::WORD_LINE_RATIO);
    }
    match orig_low {
        "tahoma" => Some(2472.0 / 2048.0),
        "arial black" => Some(2888.0 / 2048.0),
        "ebrima" => Some(2781.0 / 2048.0),
        "dubai" | "dubai light" | "dubai medium" => Some(1688.0 / 1000.0),
        "eb garamond" => Some(1305.0 / 1000.0),
        "colonna mt" => Some(2165.0 / 2048.0),
        "mangal" => Some(3440.0 / 2048.0),
        "kaiti" | "fangsong" | "ms gothic" | "ms pgothic" | "ms ui gothic" => Some(1.0),
        "consolas" => Some(2398.0 / 2048.0),
        "cambria" | "cambria math" => Some(2401.0 / 2048.0),
        "calibri" | "calibri light" => Some(2500.0 / 2048.0),
        "verdana" => Some(2489.0 / 2048.0),
        "segoe ui" | "segoe ui light" | "segoe ui semilight" | "segoe ui semibold"
        | "segoe ui variable" | "segoe ui symbol" => Some(2724.0 / 2048.0),
        "open sans" | "open sans semibold" | "open sans light" => {
            Some(2789.0 / 2048.0)
        }
        "ubuntu" => Some(1149.0 / 1000.0),
        "avenir next lt pro" | "avenir next lt pro light" | "avenir next lt pro demi" => {
            Some(2484.0 / 2048.0)
        }
        "fira sans" | "fira sans light" | "fira sans medium" | "fira sans semibold" => {
            Some(1200.0 / 1000.0)
        }
        "tenorite" => Some(2458.0 / 2048.0),
        "arial nova" => Some(2477.0 / 2048.0),
        "perpetua" => Some(2347.0 / 2048.0),
        "baskerville" | "baskerville old face" => Some(2336.0 / 2048.0),
        "garamond" => Some(2304.0 / 2048.0),
        "georgia" => Some(2327.0 / 2048.0),
        "trebuchet ms" => Some(2378.0 / 2048.0),
        "century gothic" => Some(2511.0 / 2048.0),
        "century" => Some(2462.0 / 2048.0),
        "century schoolbook" => Some(2461.0 / 2048.0),
        "arial narrow" => Some(2350.0 / 2048.0),
        "bookman old style" => Some(2404.0 / 2048.0),
        "gill sans mt" => Some(2375.0 / 2048.0),
        "franklin gothic book" | "franklin gothic demi" | "franklin gothic medium" => {
            Some(2322.0 / 2048.0)
        }
        "gadugi" | "nirmala ui" => Some(2724.0 / 2048.0),
        "cascadia code" | "cascadia mono" => Some(2380.0 / 2048.0),
        "lucida sans typewriter" => Some(2406.0 / 2048.0),
        "corbel" | "candara" | "constantia" => Some(2500.0 / 2048.0),
        "lucida sans unicode" => Some(3147.0 / 2048.0),
        "britannic bold" => Some(2269.0 / 2048.0),
        "symbol" => Some(2506.0 / 2048.0),
        "wingdings" => Some(2273.0 / 2048.0),
        "dfkai-sb" | "標楷體" | "标楷体" => Some(2703.0 / 2048.0),
        "meiryo ui" => Some(2601.0 / 2048.0),
        "meiryo" => Some(3072.0 / 2048.0),
        "yu gothic" | "yu mincho" => Some(2636.0 / 2048.0),
        _ => None,
    }
}

// Metric-compatible families are also real document faces. Only map them back
// to their Office counterparts when the original face is unavailable. Virtual
// aliases (e.g. Carlito OpenText) still need the Office metric profile.
fn authored_open_family(low: &str) -> Option<&'static str> {
    match low {
        "liberation serif" | "liberation sans" | "liberation mono" | "carlito" | "caladea" => {
            canonical_known_name(low)
        }
        _ => None,
    }
}

fn fallback_font(low: &str) -> Option<&'static str> {
    match low {
        "times" | "times new roman cyr" | "timesnewromanpsmt" | "timesnewroman"
        | "liberation serif" | "nimbus roman" | "arial unicode ms" => Some("Times New Roman"),
        "times new roman (open arabic)" => Some("Times New Roman"),
        "helvetica" | "arial cyr" | "liberation sans" | "arial (open arabic)" => Some("Arial"),
        "courier" | "courier new cyr" | "liberation mono" => Some("Courier New"),
        "carlito" => Some("Calibri"),
        "carlito opencalibrilight" => Some("Calibri Light"),
        "carlito opentext" => Some("Aptos"),
        "carlito opendisplay" => Some("Aptos Display"),
        "carlito opennarrow" => Some("Aptos Narrow"),
        "caladea" => Some("Cambria"),
        "caladea openserif" => Some("Aptos Serif"),
        "dejavu opentradarabic" => Some("Traditional Arabic"),
        "dejavu opensimparabic" => Some("Simplified Arabic"),
        "dejavu openarabtypeset" => Some("Arabic Typesetting"),
        "dejavu opensakkalmajalla" => Some("Sakkal Majalla"),
        "carlito opensegoe" | "carlito opensegoeui" => Some("Segoe UI"),
        "dejavu opensegoesym" => Some("Segoe UI Symbol"),
        "linux libertine g" => Some("Garamond"),
        "cambria math" => Some("Cambria Math"),
        "gungsuh" | "gungsuhche" | "batang" | "batangche" => Some("Malgun Gothic"),
        "dfkai-sb" | "標楷體" | "标楷体" => Some("Microsoft YaHei"),
        "baskerville" | "baskoldface" => Some("Baskerville Old Face"),
        "academy engraved let" => Some("Colonna MT"),
        _ => None,
    }
}

fn canonical_known_name(low: &str) -> Option<&'static str> {
    if let Some(family) = aptos::Family::parse(low) {
        return Some(family.name());
    }
    match low {
        "intos" => Some("Intos"),
        "intos display" => Some("Intos Display"),
        "intos narrow" => Some("Intos Narrow"),
        "noto sans sc" => Some("Noto Sans SC"),
        "noto sans jp" => Some("Noto Sans JP"),
        "noto sans kr" => Some("Noto Sans KR"),
        "times new roman" => Some("Times New Roman"),
        "arial" => Some("Arial"),
        "arial black" => Some("Arial Black"),
        "ebrima" => Some("Ebrima"),
        "dubai" => Some("Dubai"),
        "dubai light" => Some("Dubai Light"),
        "dubai medium" => Some("Dubai Medium"),
        "eb garamond" => Some("EB Garamond"),
        "colonna mt" | "colonnamt" => Some("Colonna MT"),
        "lato" => Some("Lato"),
        "open sans" => Some("Open Sans"),
        "open sans semibold" => Some("Open Sans Semibold"),
        "open sans light" => Some("Open Sans Light"),
        "ubuntu" => Some("Ubuntu"),
        "univers" => Some("Univers"),
        "avenir next lt pro" => Some("Avenir Next LT Pro"),
        "avenir next lt pro light" => Some("Avenir Next LT Pro Light"),
        "avenir next lt pro demi" => Some("Avenir Next LT Pro Demi"),
        "fira sans" => Some("Fira Sans"),
        "fira sans light" => Some("Fira Sans Light"),
        "fira sans medium" => Some("Fira Sans Medium"),
        "fira sans semibold" => Some("Fira Sans SemiBold"),
        "tenorite" => Some("Tenorite"),
        "arial nova" => Some("Arial Nova"),
        "perpetua" => Some("Perpetua"),
        "calibri" => Some("Calibri"),
        "calibri light" => Some("Calibri Light"),
        "cambria" => Some("Cambria"),
        "cambria math" => Some("Cambria Math"),
        "courier new" => Some("Courier New"),
        "georgia" => Some("Georgia"),
        "tahoma" => Some("Tahoma"),
        "verdana" => Some("Verdana"),
        "segoe ui" => Some("Segoe UI"),
        "segoe ui light" => Some("Segoe UI Light"),
        "segoe ui semilight" => Some("Segoe UI Semilight"),
        "segoe ui semibold" => Some("Segoe UI Semibold"),
        "segoe ui variable" | "segoeuivariable" => Some("Segoe UI Variable"),
        "segoe ui symbol" => Some("Segoe UI Symbol"),
        "trebuchet ms" => Some("Trebuchet MS"),
        "palatino linotype" => Some("Palatino Linotype"),
        "baskerville old face" => Some("Baskerville Old Face"),
        "amasis mt pro" => Some("Amasis MT Pro"),
        "garamond" => Some("Garamond"),
        "book antiqua" => Some("Book Antiqua"),
        "bookman old style" => Some("Bookman Old Style"),
        "century" => Some("Century"),
        "century schoolbook" => Some("Century Schoolbook"),
        "century gothic" => Some("Century Gothic"),
        "arial narrow" => Some("Arial Narrow"),
        "gill sans mt" => Some("Gill Sans MT"),
        "franklin gothic book" => Some("Franklin Gothic Book"),
        "franklin gothic demi" => Some("Franklin Gothic Demi"),
        "franklin gothic medium" => Some("Franklin Gothic Medium"),
        "gadugi" => Some("Gadugi"),
        "cascadia code" => Some("Cascadia Code"),
        "cascadia mono" => Some("Cascadia Mono"),
        "corbel" => Some("Corbel"),
        "candara" => Some("Candara"),
        "constantia" => Some("Constantia"),
        "lucida sans unicode" => Some("Lucida Sans Unicode"),
        "britannic bold" => Some("Britannic Bold"),
        "nirmala ui" => Some("Nirmala UI"),
        "mangal" => Some("Mangal"),
        "browallia new" => Some("Browallia New"),
        "simplified arabic" => Some("Simplified Arabic"),
        "simplified arabic fixed" => Some("Simplified Arabic Fixed"),
        "traditional arabic" => Some("Traditional Arabic"),
        "arabic typesetting" => Some("Arabic Typesetting"),
        "sakkal majalla" => Some("Sakkal Majalla"),
        "andalus" => Some("Andalus"),
        "consolas" => Some("Consolas"),
        "lucida console" => Some("Lucida Console"),
        "lucida sans typewriter" => Some("Lucida Sans Typewriter"),
        "comic sans ms" => Some("Comic Sans MS"),
        "impact" => Some("Impact"),
        "symbol" => Some("Symbol"),
        "wingdings" => Some("Wingdings"),
        "malgun gothic" => Some("Malgun Gothic"),
        "meiryo" | "メイリオ" | "meiryo-bold" => Some("Meiryo"),
        "meiryo ui" => Some("Meiryo UI"),
        "simsun" | "nsimsun" | "宋体" | "宋體" | "新宋体" | "新宋體" => Some("SimSun"),
        "kaiti" | "楷体" | "楷體" => Some("KaiTi"),
        "fangsong" | "仿宋" => Some("FangSong"),
        "dengxian" | "等线" | "等線" => Some("DengXian"),
        "liberation serif" => Some("Liberation Serif"),
        "liberation sans" => Some("Liberation Sans"),
        "liberation mono" => Some("Liberation Mono"),
        "carlito" => Some("Carlito"),
        "caladea" => Some("Caladea"),
        "stix two math" => Some("STIX Two Math"),
        "libertinus math" => Some("Libertinus Math"),
        "dejavu math tex gyre" => Some("DejaVu Math TeX Gyre"),
        "dejavu serif" => Some("DejaVu Serif"),
        "dejavu sans" => Some("DejaVu Sans"),
        "dejavu sans mono" => Some("DejaVu Sans Mono"),
        _ => ms_japanese_family(low)
            .filter(|family| !matches!(*family, "MS Mincho" | "MS PMincho")),
    }
}

pub fn extra_font_dirs() -> Vec<PathBuf> {
    let cfg = runtime_cfg();
    if cfg.pure_rust {
        return Vec::new();
    }
    let mut dirs = Vec::new();
    #[cfg(windows)]
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        let user_fonts = PathBuf::from(&local_app)
            .join("Microsoft")
            .join("Windows")
            .join("Fonts");
        if user_fonts.is_dir() {
            dirs.push(user_fonts);
        }
        // Не индексируем произвольный приватный кэш Office 365 (`Microsoft\FontCache\4\CloudFonts`):
        // он содержит несистемные и часто неполные наборы начертаний (напр. без Bold),
        // замедляет старт и нарушает детерминизм. Базовое семейство Office 2024 (`Aptos`)
        // подключается точечно через `aptos_cloud_dirs()`.
    }
    #[cfg(not(windows))]
    {
        for cand in ["/usr/local/share/fonts", "/Library/Fonts"] {
            let pb = PathBuf::from(cand);
            if pb.is_dir() {
                dirs.push(pb);
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            for sub in [".local/share/fonts", ".fonts", "Library/Fonts"] {
                let pb = PathBuf::from(&home).join(sub);
                if pb.is_dir() {
                    dirs.push(pb);
                }
            }
        }
    }
    dirs
}

pub(crate) fn active_search_dirs() -> Vec<PathBuf> {
    let cfg = runtime_cfg();
    let mut dirs = cfg.custom_font_dirs.clone();
    if !(cfg.pure_rust && !dirs.is_empty()) {
        dirs.push(fonts_dir());
        if !cfg.pure_rust {
            dirs.extend(aptos_cloud_dirs());
            dirs.extend(extra_font_dirs());
        }
    }
    dirs.retain(|path| path.is_dir());
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|path| seen.insert(path.clone()));
    dirs
}

fn reject_bold_only_for_regular(index: &FontIndex, low: &str, bold: bool, italic: bool) -> bool {
    let requests_explicit_weight = low.contains("light")
        || low.contains("thin")
        || low.contains("bold")
        || low.contains("black")
        || low.contains("heavy")
        || low.contains("medium")
        || low.contains("narrow");
    let is_display_bold_only = matches!(low, "aharoni" | "bebas neue" | "posterama");
    let has_safe_fallback = (!open_metric_equivalents(low).is_empty()
        && lookup_profile_text_advance(low, false, italic, "a").is_some())
        || (!is_display_bold_only && is_office_cloud_sans_fallback(low));
    !bold
        && !requests_explicit_weight
        && !is_display_bold_only
        && !index.has_primary_dir_face(low)
        && index.lacks_regular_weight_face(low)
        && has_safe_fallback
}

fn lookup_in_index(
    index: &FontIndex,
    low: &str,
    bold: bool,
    italic: bool,
) -> Option<FontFace> {
    if reject_bold_only_for_regular(index, low, bold, italic) {
        return None;
    }
    let named = index.body_family(low, bold, italic);
    if let Some(cands) = known_font_files(low) {
        let style = usize::from(bold) + 2 * usize::from(italic);
        for i in [style, usize::from(bold), 2 * usize::from(italic), 0, 4] {
            if i == 4 && aptos::Family::parse(low).is_none() {
                continue;
            }
            if let Some(face) = cands.get(i).and_then(|name| index.filename(name)) {
                if i != style && named.is_some() {
                    return named.cloned();
                }
                return Some(index.family_at_path(low, &face.path, bold, italic).unwrap_or(face).clone());
            }
        }
    }
    if let Some(face) = named {
        return Some(face.clone());
    }
    let slug = low.replace(' ', "");
    for ext in [".ttf", ".otf", ".ttc"] {
        if let Some(face) = index.filename(&format!("{slug}{ext}")) {
            return Some(face.clone());
        }
    }
    None
}

pub(crate) fn has_any_indexed_fonts() -> bool {
    with_active_file_index(|index| !index.is_empty())
}

fn with_active_file_index<R>(f: impl FnOnce(&FontIndex) -> R) -> R {
    let lock = FILE_INDEX_CACHE.get_or_init(|| RwLock::new(None));
    if let Ok(guard) = lock.read() {
        if let Some(ref index) = *guard {
            return f(index);
        }
    }
    // Build the index outside the write lock: FontIndex::scan uses rayon's global
    // pool, while rayon workers also call with_active_file_index -> read().
    // Holding write() across rayon work starves the pool and deadlocks under
    // concurrent initialization.
    #[allow(unused_mut)]
    let mut scanned = FontIndex::scan(&active_search_dirs());
    #[cfg(feature = "bundled-fonts")]
    {
        // When no explicit `--font-dir` was supplied, automatically register the
        // built-in open-source fallback font bundle so minimal/headless containers
        // without system fonts render full text and math out of the box.
        if runtime_cfg().custom_font_dirs.is_empty() {
            let pairs = crate::bundled_fonts::bundled_font_pairs();
            let mem_lock = MEMORY_FONT_BYTES.get_or_init(|| RwLock::new(HashMap::new()));
            if let Ok(mut g) = mem_lock.write() {
                for (path, bytes) in pairs {
                    g.entry(path.clone()).or_insert_with(|| Arc::clone(bytes));
                }
            }
            let (bundled_idx, _) = FontIndex::from_memory_fonts(pairs);
            if scanned.is_empty() {
                scanned = bundled_idx;
            } else {
                scanned.merge_missing_from(bundled_idx);
            }
        }
    }
    {
        let mut guard = lock.write().unwrap_or_else(|err| err.into_inner());
        if guard.is_none() {
            *guard = Some(scanned);
        }
        return f(guard.as_ref().expect("file index initialized"));
    }
}

fn find_font_file_exact(low: &str, bold: bool, italic: bool) -> Option<FontFace> {
    with_active_file_index(|index| {
        lookup_in_index(index, low, bold, italic).or_else(|| {
            let canonical = ms_japanese_family(low)?.to_ascii_lowercase();
            if canonical == low {
                return None;
            }
            lookup_in_index(index, &canonical, bold, italic)
        })
    })
}

fn find_font_face_or_open(
    low: &str,
    bold: bool,
    italic: bool,
) -> Option<(FontFace, Option<String>)> {
    if let Some(face) = find_font_file_exact(low, bold, italic) {
        return Some((face, None));
    }
    for &eq_family in open_metric_equivalents(low) {
        if let Some(face) = find_font_file_exact(&eq_family.to_ascii_lowercase(), bold, italic) {
            return Some((face, Some(eq_family.to_string())));
        }
    }
    None
}

pub(crate) fn find_font_file_or_open(
    low: &str,
    bold: bool,
    italic: bool,
) -> Option<(PathBuf, Option<String>)> {
    find_font_face_or_open(low, bold, italic).map(|(face, family)| (face.path, family))
}

fn cached_font_file_bytes(path: &std::path::Path) -> Option<Arc<Vec<u8>>> {
    if let Some(mem) = memory_font_bytes(path) {
        return Some(mem);
    }
    let cache = FURNITURE_FONT_BYTES_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(g) = cache.read() {
        if let Some(hit) = g.get(path) {
            return Some(Arc::clone(hit));
        }
    }
    let data = Arc::new(std::fs::read(path).ok()?);
    if let Ok(mut g) = cache.write() {
        g.insert(path.to_path_buf(), Arc::clone(&data));
    }
    Some(data)
}

/// Resolves raw font file bytes, TTC face index, and actual family name for the direct Word layout pipeline.
fn direct_extra_known_font_files(low: &str) -> Option<&'static [&'static str]> {
    match low {
        "arial black" => Some(&["ariblk.ttf"]),
        "calibri light" => Some(&["calibril.ttf", "calibril.ttf", "calibrili.ttf", "calibrili.ttf"]),
        "dubai light" => Some(&["dubai-light.ttf"]),
        "dubai medium" => Some(&["dubai-medium.ttf"]),
        "segoe ui light" => Some(&["segoeuil.ttf", "segoeuil.ttf", "seguili.ttf", "seguili.ttf"]),
        "segoe ui semilight" => Some(&["segoeuisl.ttf", "segoeuisl.ttf", "seguisli.ttf", "seguisli.ttf"]),
        "segoe ui semibold" => Some(&["seguisb.ttf", "seguisb.ttf", "seguisbi.ttf", "seguisbi.ttf"]),
        "segoe ui black" => Some(&["seguibl.ttf", "seguibl.ttf", "seguibli.ttf", "seguibli.ttf"]),
        "ms gothic" | "ms pgothic" | "ms ui gothic" => Some(&["msgothic.ttc"]),
        "ms mincho" | "ms pmincho" => Some(&["msmincho.ttc"]),
        "yu gothic" => Some(&["yugothr.ttc", "yugothb.ttc"]),
        "yu gothic light" => Some(&["yugothl.ttc"]),
        "yu gothic medium" => Some(&["yugothm.ttc", "yugothb.ttc"]),
        "yu gothic ui" => Some(&["yugothm.ttc", "yugothb.ttc"]),
        "yu mincho" => Some(&["yumin.ttf", "yumindb.ttf"]),
        "simsun" | "nsimsun" => Some(&["simsun.ttc"]),
        "microsoft yahei" | "microsoft yahei ui" => Some(&["msyh.ttc", "msyhbd.ttc"]),
        "microsoft jhenghei" | "microsoft jhenghei ui" => Some(&["msjh.ttc", "msjhbd.ttc"]),
        "malgun gothic" => Some(&["malgun.ttf", "malgunbd.ttf"]),
        "nirmala ui" => Some(&["nirmala.ttc"]),
        "leelawadee ui" => Some(&["leelawui.ttf", "leelauib.ttf"]),
        "myanmar text" => Some(&["mmrtext.ttf", "mmrtextb.ttf"]),
        "microsoft himalaya" => Some(&["himalaya.ttf"]),
        "mongolian baiti" => Some(&["monbaiti.ttf"]),
        "sylfaen" => Some(&["sylfaen.ttf"]),
        _ => None,
    }
}

fn find_direct_extra_font_file(low: &str, bold: bool, italic: bool) -> Option<FontFace> {
    let cands = direct_extra_known_font_files(low)?;
    let style = usize::from(bold) + 2 * usize::from(italic);
    with_active_file_index(|index| {
        let named = index.body_family(low, bold, italic);
        for i in [style, usize::from(bold), 2 * usize::from(italic), 0] {
            if let Some(face) = cands.get(i).and_then(|name| index.filename(name)) {
                if i != style && named.is_some() {
                    return named.cloned();
                }
                return Some(index.family_at_path(low, &face.path, bold, italic).unwrap_or(face).clone());
            }
        }
        None
    })
}

pub(crate) fn localized_cjk_family_alias(raw_low: &str) -> Option<&'static str> {
    match raw_low {
        "微软雅黑" | "微軟雅黑" => Some("microsoft yahei"),
        "微软正黑体" | "微軟正黑體" => Some("microsoft jhenghei"),
        "宋体" | "宋體" => Some("simsun"),
        "新宋体" | "新宋體" => Some("nsimsun"),
        "黑体" | "黑體" => Some("simhei"),
        "楷体" | "楷體" | "楷体_gb2312" | "楷體_gb2312" | "kaiti_gb2312" => Some("kaiti"),
        "华文楷体" | "華文楷體" => Some("stkaiti"),
        "仿宋" | "仿宋_gb2312" | "fangsong_gb2312" => Some("fangsong"),
        "等线" | "等線" => Some("dengxian"),
        "等线 light" | "等線 light" => Some("dengxian light"),
        "新細明體" | "新细明体" => Some("pmingliu"),
        "細明體" | "细明体" => Some("mingliu"),
        "標楷體" | "标楷体" => Some("dfkai-sb"),
        "游ゴシック" => Some("yu gothic"),
        "游ゴシック light" => Some("yu gothic light"),
        "游ゴシック medium" => Some("yu gothic medium"),
        "游ゴシック ui" => Some("yu gothic ui"),
        "游明朝" | "游明朝 light" | "游明朝 demibold" => Some("yu mincho"),
        "メイリオ" => Some("meiryo"),
        "メイリオ ui" => Some("meiryo ui"),
        "ｍｓ ゴシック" | "ms ゴシック" | "ms-gothic" => Some("ms gothic"),
        "ｍｓ ｐゴシック" | "ms pゴシック" => Some("ms pgothic"),
        "ｍｓ 明朝" | "ms 明朝" | "ms-mincho" => Some("ms mincho"),
        "ｍｓ ｐ明朝" | "ms p明朝" | "ms-pmincho" => Some("ms pmincho"),
        "맑은 고딕" => Some("malgun gothic"),
        "바탕" | "바탕체" => Some("batang"),
        "굴림" | "굴림체" => Some("gulim"),
        "돋움" | "돋움체" => Some("dotum"),
        "궁서" | "궁서체" => Some("gungsuh"),
        _ => None,
    }
}

fn is_cjk_family_low(low: &str) -> bool {
    matches!(
        low,
        "simsun"
            | "nsimsun"
            | "simhei"
            | "kaiti"
            | "fangsong"
            | "stkaiti"
            | "stfangsong"
            | "stzhongsong"
            | "dengxian"
            | "dengxian light"
            | "microsoft yahei"
            | "microsoft yahei ui"
            | "microsoft jhenghei"
            | "microsoft jhenghei ui"
            | "pmingliu"
            | "mingliu"
            | "dfkai-sb"
            | "yu gothic"
            | "yu gothic light"
            | "yu gothic medium"
            | "yu gothic ui"
            | "yu mincho"
            | "meiryo"
            | "meiryo ui"
            | "ms gothic"
            | "ms pgothic"
            | "ms ui gothic"
            | "ms mincho"
            | "ms pmincho"
            | "malgun gothic"
            | "batang"
            | "batangche"
            | "gulim"
            | "gulimche"
            | "dotum"
            | "dotumche"
            | "gungsuh"
            | "gungsuhche"
            | "noto sans cjk sc"
            | "noto sans cjk tc"
            | "noto sans cjk jp"
            | "noto sans cjk kr"
            | "noto sans cjk hk"
            | "noto serif cjk sc"
            | "noto serif cjk tc"
            | "noto serif cjk jp"
            | "noto serif cjk kr"
            | "noto serif cjk hk"
            | "noto sans sc"
            | "noto sans tc"
            | "noto sans jp"
            | "noto sans kr"
            | "noto serif sc"
            | "noto serif tc"
            | "noto serif jp"
            | "noto serif kr"
    )
}

pub(crate) fn resolve_installed_font_bytes(
    family: &str,
    bold: bool,
    italic: bool,
) -> Option<(Arc<Vec<u8>>, u32, String)> {
    let clean = family.trim().trim_matches('"').trim_matches('\'');
    let raw_low = clean.to_lowercase();
    let localized_low = localized_cjk_family_alias(&raw_low)
        .or_else(|| cjk_cloud_alias_low(clean))
        .map(str::to_string)
        .or_else(|| ms_japanese_family(clean).map(str::to_lowercase));
    let ms_canon = canonical_ms_family(Some(family));
    let ms_low = ms_canon.to_lowercase();
    let norm = normalize_font_name(Some(family));
    let norm_low = norm.to_lowercase();
    let has_cjk_script_name = clean.chars().any(|c| {
        matches!(
            c as u32,
            0x1100..=0x11FF
                | 0x3040..=0x30FF
                | 0x3130..=0x318F
                | 0x31F0..=0x31FF
                | 0x3400..=0x9FFF
                | 0xAC00..=0xD7AF
                | 0xF900..=0xFAFF
        )
    });
    // In native Windows mode, never let Latin `open_metric_equivalents` (`Carlito`,
    // `Liberation Serif`, etc.) produced by `normalize_font_name` intercept an absent
    // East Asian family before `FontPool` can fall back to an installed CJK face
    // (`Microsoft YaHei`, `SimSun`, `MS Gothic`, `Malgun Gothic`, ...).
    let suppress_latin_open_sub = !is_pure_rust()
        && (has_cjk_script_name
            || localized_low.as_deref().is_some_and(is_cjk_family_low)
            || is_cjk_family_low(&raw_low)
            || is_cjk_family_low(&ms_low));
    let allow_norm_lookup = !suppress_latin_open_sub || is_cjk_family_low(&norm_low);

    // 1. Check localized CJK aliases and canonical MS names (including weight subfamilies such as
    //    `Arial Black` / `Yu Gothic` / `Calibri Light`) BEFORE `norm_low`, because Typst family
    //    normalization collapses weight subfamilies (`Arial Black` -> `Arial`) and some CJK aliases.
    let face_hit = localized_low
        .as_deref()
        .and_then(|loc| {
            find_direct_extra_font_file(loc, bold, italic)
                .or_else(|| find_font_file_exact(loc, bold, italic))
        })
        .or_else(|| find_direct_extra_font_file(&raw_low, bold, italic))
        .or_else(|| find_direct_extra_font_file(&ms_low, bold, italic))
        .or_else(|| {
            allow_norm_lookup
                .then(|| find_direct_extra_font_file(&norm_low, bold, italic))
                .flatten()
        })
        .or_else(|| find_font_file_exact(&ms_low, bold, italic))
        .or_else(|| {
            allow_norm_lookup
                .then(|| find_font_file_exact(&norm_low, bold, italic))
                .flatten()
        });
    if let Some(face) = face_hit {
        if let Some(bytes) = cached_font_file_bytes(&face.path) {
            let actual = cached_typst_family_for_face(&face).unwrap_or_else(|| norm.clone());
            return Some((bytes, face.index, actual));
        }
    }

    // 2. Check full `FontIndex::family` (including East Asian CJK and Symbol faces excluded by
    //    `body_family`) BEFORE falling back to Latin open-font substitutes such as `Carlito`.
    let mut direct_cands: Vec<String> = Vec::with_capacity(5);
    let mut push_cand = |s: &str| {
        let low = s.trim().to_lowercase();
        if !low.is_empty() && !direct_cands.iter().any(|c| c == &low) {
            direct_cands.push(low);
        }
    };
    if let Some(alias) = localized_cjk_family_alias(&raw_low) {
        push_cand(alias);
    }
    if let Some(alias) = cjk_cloud_alias_low(clean) {
        push_cand(alias);
    }
    if let Some(jp) = ms_japanese_family(clean) {
        push_cand(jp);
    }
    push_cand(&raw_low);
    push_cand(&ms_low);
    if allow_norm_lookup {
        push_cand(&norm_low);
    }

    let exact_hit = with_active_file_index(|index| {
        for cand in &direct_cands {
            if reject_bold_only_for_regular(index, cand, bold, italic) {
                continue;
            }
            if let Some(face) = index.family(cand, bold, italic) {
                return Some((face.clone(), cand.clone()));
            }
        }
        if bold || italic {
            for cand in &direct_cands {
                if reject_bold_only_for_regular(index, cand, bold, italic) {
                    continue;
                }
                if let Some(face) = index.family(cand, false, false) {
                    return Some((face.clone(), cand.clone()));
                }
            }
        }
        None
    });

    if let Some((face, matched_low)) = exact_hit {
        if let Some(bytes) = cached_font_file_bytes(&face.path) {
            let actual = cached_typst_family_for_face(&face).unwrap_or_else(|| {
                if matched_low == ms_low {
                    ms_canon.clone()
                } else if matched_low == norm_low {
                    norm.clone()
                } else {
                    clean.to_string()
                }
            });
            return Some((bytes, face.index, actual));
        }
    }

    if suppress_latin_open_sub {
        return None;
    }

    if let Some((face, substitute)) = find_font_face_or_open(&norm_low, bold, italic) {
        let bytes = cached_font_file_bytes(&face.path)?;
        let actual = substitute.unwrap_or(norm);
        return Some((bytes, face.index, actual));
    }
    if bold || italic {
        if let Some((face, substitute)) = find_font_face_or_open(&norm_low, false, false) {
            let bytes = cached_font_file_bytes(&face.path)?;
            let actual = substitute.unwrap_or(norm);
            return Some((bytes, face.index, actual));
        }
    }
    None
}

pub(crate) use oxdocx_metrics::ProfileVertMetrics;

pub(crate) fn lookup_profile_text_advance(
    family: &str,
    bold: bool,
    italic: bool,
    text: &str,
) -> Option<f64> {
    oxdocx_metrics::simple_text_advance(family, bold, italic, text)
}

pub(crate) fn lookup_profile_vertical_metrics(
    family: &str,
    bold: bool,
    italic: bool,
) -> Option<ProfileVertMetrics> {
    oxdocx_metrics::lookup_vertical_metrics(family, bold, italic)
}

pub(crate) fn has_profile_vertical_metrics(family: &str) -> bool {
    lookup_profile_vertical_metrics(family, false, false).is_some()
}

/// Approximate the widths of a simple furniture run using the active font profile.
pub(crate) fn furniture_glyph_widths(
    text: &str,
    family: &str,
    bold: bool,
    italic: bool,
    size: f64,
) -> Option<Vec<f64>> {
    let canon = normalize_font_name(Some(family));
    let requested = font_table_alternate(Some(family));
    let requested = canonical_ms_family(requested.as_deref().or(Some(family)));
    let (file, substitute) = find_font_face_or_open(&canon.to_ascii_lowercase(), bold, italic)?;
    let data = cached_font_file_bytes(&file.path)?;
    let face = ttf_parser::Face::parse(&data, file.index).ok()?;
    let actual = substitute.as_deref().unwrap_or(&canon);
    let units = f64::from(face.units_per_em());
    text.chars().map(|c| {
        if !matches!(c, ' '..='~' | '\u{a0}'..='\u{ac}' | '\u{ae}'..='\u{24f}'
            | '\u{400}'..='\u{52f}' | '\u{2010}'..='\u{2026}')
        {
            return None;
        }
        let advance = if requested.eq_ignore_ascii_case(actual) {
            None
        } else {
            lookup_profile_text_advance(&requested, bold, italic, c.encode_utf8(&mut [0; 4]))
        }
        .or_else(|| face.glyph_hor_advance(face.glyph_index(c)?).map(|w| f64::from(w) / units))?;
        Some(advance * size)
    }).collect()
}

// Office can substitute these deferred theme faces before their cache entries
// become usable. Treat cache-only copies consistently with the missing-face
// fallback. Installed and document-embedded faces retain their normal priority.
fn prefers_office_theme_fallback(family: &str) -> bool {
    let low = family.trim().to_ascii_lowercase();
    ["gill sans nova", "grandview", "trade gothic next"]
        .iter()
        .any(|family| is_font_family_or_variant(&low, family))
}

fn is_font_family_or_variant(low: &str, family: &str) -> bool {
    low == family || low.strip_prefix(family).is_some_and(|suffix| suffix.starts_with(' '))
}

// Apply only after searching the active catalog. For absent web faces use
// a supported metric profile of comparable width, not the generic family.
fn missing_latin_family(low: &str) -> Option<&'static str> {
    match low {
        "proxima nova" => Some("Tahoma"),
        "pt sans" => Some("Segoe UI"),
        "helvetica neue" => Some("Arial"),
        "roboto" => Some("Lato"),
        "source sans pro" => Some("Candara"),
        "noto sans" => Some("Open Sans"),
        "noto serif" => Some("Georgia"),
        "droid serif" => Some("Cambria"),
        "pt serif" => Some("Calibri"),
        _ => None,
    }
}

fn is_office_cloud_sans_fallback(low: &str) -> bool {
    // Latin sans families from the Microsoft 365 Cloud Fonts catalog.
    const FAMILIES: &[&str] = &[
        "abadi", "aharoni", "arial nova", "avenir next", "bahnschrift", "bebas neue", "bierstadt",
        "biome", "century gothic pro", "century gothic paneuropean", "congenial",
        "daytona", "gill sans nova", "grandview", "grotesque", "interstate",
        "montserrat", "neue haas grotesk", "open sans", "oswald", "posterama",
        "quire sans", "roboto", "seaford", "selawik", "skeena", "source sans pro",
        "speak pro", "tenorite", "trade gothic next", "univers", "verdana pro",
    ];
    FAMILIES
        .iter()
        .any(|family| is_font_family_or_variant(low, family))
}

#[cfg(test)]
fn resolve_family_in_index(name: Option<&str>, index: &FontIndex) -> String {
    let base = match name {
        None => "Times New Roman".to_string(),
        Some(raw) => {
            let clean = raw.trim().trim_matches('"').trim_matches('\'');
            if clean.is_empty() {
                "Times New Roman".to_string()
            } else {
                let low = clean.to_lowercase();
                if let Some(family) = authored_open_family(&low)
                    && lookup_in_index(index, &low, false, false).is_some()
                {
                    family.to_owned()
                } else if let Some(fb) = fallback_font(&low) {
                    fb.to_string()
                } else if let Some(canon) = canonical_known_name(&low) {
                    canon.to_string()
                } else if lookup_in_index(index, &low, false, false).is_some() {
                    clean.to_string()
                } else if let Some(family) = missing_latin_family(&low) {
                    family.to_owned()
                } else if !is_pure_rust()
                    && matches!(low.as_str(), "noto sans arabic ui" | "noto sans arabic")
                {
                    "Times New Roman".to_string()
                } else if is_office_cloud_sans_fallback(&low) {
                    "Calibri".to_string()
                } else if ["mono", "courier", "consola", "code"]
                    .iter()
                    .any(|k| low.contains(k) && (*k != "code" || !low.contains("unicode")))
                {
                    "Courier New".to_string()
                } else if [
                    "sans", "arial", "helv", "gothic", "calibri", "roboto", "inter", "segoe",
                    "tahoma", "verdana", "lato", "montserrat", "nunito", "ubuntu", "fira",
                    "rubik", "manrope",
                ]
                .iter()
                .any(|k| low.contains(k))
                {
                    "Arial".to_string()
                } else {
                    "Times New Roman".to_string()
                }
            }
        }
    };
    let low = base.to_lowercase();
    if lookup_in_index(index, &low, false, false).is_some() {
        return base;
    }
    for &eq in open_metric_equivalents(&low) {
        if lookup_in_index(index, &eq.to_ascii_lowercase(), false, false).is_some() {
            return eq.to_string();
        }
    }
    base
}

pub fn normalize_font_name(name: Option<&str>) -> String {
    let alternate = font_table_alternate(name);
    let name = alternate.as_deref().or(name);
    if embedded_affects_family(name) {
        return normalize_font_name_uncached(name);
    }
    let cache_key = name.unwrap_or("");
    let lock = NORM_FONT_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(g) = lock.read() {
        if let Some(hit) = g.get(cache_key) {
            return hit.clone();
        }
    }
    let resolved = normalize_font_name_uncached(name);
    if let Ok(mut g) = lock.write() {
        g.insert(cache_key.to_string(), resolved.clone());
    }
    resolved
}

/// Канонизирует имя шрифта Word в целевое семейство ДО подстановки открытого аналога
/// (например, `"Times"` -> `"Times New Roman"`, `"AptosDisplay"` -> `"Aptos Display"`, `"Gungsuh"` -> `"Malgun Gothic"`).
pub fn canonical_ms_family(name: Option<&str>) -> String {
    let alternate = font_table_alternate(name);
    match alternate.as_deref().or(name) {
        None => "Times New Roman".to_string(),
        Some(raw) => {
            let clean = raw.trim().trim_matches('"').trim_matches('\'');
            if clean.is_empty() {
                "Times New Roman".to_string()
            } else {
                let low = clean.to_lowercase();
                if has_any_tls_fonts()
                    && find_font_file_exact(&low, false, false).is_none()
                    && let Some(emb) = lookup_embedded_regular_family(&low)
                {
                    emb
                } else if let Some(family) = authored_open_family(&low)
                    && has_exact_font(family)
                {
                    family.to_owned()
                } else if let Some(fb) = fallback_font(&low) {
                    fb.to_string()
                } else if aptos::Family::is_weight_subfamily(&low)
                    && find_font_file_exact(&low, false, false).is_some()
                {
                    clean.to_string()
                } else if let Some(canon) = canonical_known_name(&low) {
                    canon.to_string()
                } else if find_font_file_exact(&low, false, false).is_some() {
                    ms_japanese_family(clean).unwrap_or(clean).to_owned()
                } else if let Some(emb) = lookup_embedded_regular_family(&low) {
                    emb
                } else if let Some((family, _)) = open_script_family(&low) {
                    family.to_string()
                } else if let Some(family) = missing_latin_family(&low) {
                    family.to_owned()
                } else if !is_pure_rust()
                    && matches!(low.as_str(), "noto sans arabic ui" | "noto sans arabic")
                {
                    "Times New Roman".to_string()
                } else if is_office_cloud_sans_fallback(&low) {
                    "Calibri".to_string()
                } else if ["mono", "courier", "consola", "code"]
                    .iter()
                    .any(|k| low.contains(k) && (*k != "code" || !low.contains("unicode")))
                {
                    "Courier New".to_string()
                } else if [
                    "sans", "arial", "helv", "gothic", "calibri", "roboto", "inter", "segoe",
                    "tahoma", "verdana", "lato", "montserrat", "nunito", "ubuntu", "fira",
                    "rubik", "manrope",
                ]
                .iter()
                .any(|k| low.contains(k))
                {
                    "Arial".to_string()
                } else {
                    "Times New Roman".to_string()
                }
            }
        }
    }
}

fn embedded_primary_fallback(family: &str) -> &'static str {
    let low = family.to_ascii_lowercase();
    if ["mono", "code", "courier", "consola"].iter().any(|k| low.contains(k)) {
        "Courier New"
    } else if [
        "sans", "gothic", "roboto", "plex", "inter", "lato", "montserrat", "nunito",
        "ubuntu", "fira", "overlock", "arial", "calibri", "segoe", "dengxian", "meiryo",
        "gulim", "malgun", "mangal",
    ]
    .iter()
    .any(|k| low.contains(k))
    {
        "Arial"
    } else {
        "Times New Roman"
    }
}

fn cached_typst_family_for_face(face: &FontFace) -> Option<String> {
    with_active_file_index(|idx| idx.cached_typst_family(face).map(str::to_owned))
}

fn normalize_font_name_uncached(name: Option<&str>) -> String {
    let raw_low = name
        .map(|s| s.trim().trim_matches('"').trim_matches('\'').to_lowercase())
        .unwrap_or_default();
    let base = canonical_ms_family(name);

    let low = base.to_lowercase();
    if let Some(face) = find_font_file_exact(&low, false, false) {
        // Typst derives WWS names from the legacy family. Name ID 16 or a
        // localized alias can match a font whose Typst family uses another name,
        // except for Narrow subfamilies which we expose explicitly at NORMAL stretch.
        if !low.ends_with(" narrow")
            && !low.ends_with(" light")
            && !low.ends_with(" semilight")
            && with_active_file_index(|index| index.family(&low, false, false).is_some())
            && let Some(family) = cached_typst_family_for_face(&face)
        {
            return family;
        }
        return base;
    }
    if !raw_low.is_empty() {
        if let Some(emb) = lookup_embedded_regular_family(&raw_low) {
            return emb;
        }
    }
    if let Some(emb) = lookup_embedded_regular_family(&low) {
        return emb;
    }
    if let Some((_, substitute)) = open_script_family(&low) {
        return substitute.to_string();
    }
    for &eq in open_metric_equivalents(&low) {
        if find_font_file_exact(&eq.to_ascii_lowercase(), false, false).is_some() {
            return eq.to_string();
        }
    }
    base
}

fn open_script_family(low: &str) -> Option<(&'static str, &'static str)> {
    is_pure_rust()
        .then(|| {
            let cjk_doc = doc_has_cjk();
            with_active_file_index(|index| open_script_family_in_index_with_cjk(index, low, cjk_doc))
        })
        .flatten()
}

#[cfg(test)]
fn open_script_family_in_index(index: &FontIndex, low: &str) -> Option<(&'static str, &'static str)> {
    open_script_family_in_index_with_cjk(index, low, true)
}

fn open_script_family_in_index_with_cjk(
    index: &FontIndex,
    low: &str,
    cjk_doc: bool,
) -> Option<(&'static str, &'static str)> {
    // Preserve the requested family for metrics and keep substitute selection aligned
    // with `bidi::complex_font_expr`: prefer static multi-weight Open faces whose glyph
    // boxes and shaping match the RTL metric tables before variable Noto fallbacks.
    let japanese = ms_japanese_family(low).map(str::to_ascii_lowercase);
    let low = japanese.as_deref().unwrap_or(low);
    let (requested, candidates): (&'static str, &[(&'static str, &'static str)]) = match low {
        "simplified arabic" => (
            "Simplified Arabic",
            &[
                ("DejaVu OpenSimpArabic", "dejavu opensimparabic"),
                ("Noto Naskh Arabic", "noto naskh arabic"),
                ("Amiri", "amiri"),
                ("DejaVu Sans", "dejavu sans"),
                ("Noto Sans Arabic", "noto sans arabic"),
            ],
        ),
        "traditional arabic" => (
            "Traditional Arabic",
            &[
                ("DejaVu OpenTradArabic", "dejavu opentradarabic"),
                ("Noto Naskh Arabic", "noto naskh arabic"),
                ("Amiri", "amiri"),
                ("DejaVu Sans", "dejavu sans"),
                ("Noto Sans Arabic", "noto sans arabic"),
            ],
        ),
        "arabic typesetting" => (
            "Arabic Typesetting",
            &[
                ("DejaVu OpenArabTypeset", "dejavu openarabtypeset"),
                ("Noto Naskh Arabic", "noto naskh arabic"),
                ("Amiri", "amiri"),
                ("DejaVu Sans", "dejavu sans"),
                ("Noto Sans Arabic", "noto sans arabic"),
            ],
        ),
        "sakkal majalla" => (
            "Sakkal Majalla",
            &[
                ("DejaVu OpenSakkalMajalla", "dejavu opensakkalmajalla"),
                ("Noto Naskh Arabic", "noto naskh arabic"),
                ("Amiri", "amiri"),
                ("DejaVu Sans", "dejavu sans"),
                ("Noto Sans Arabic", "noto sans arabic"),
            ],
        ),
        "david" => (
            "David",
            &[
                ("David Libre", "david libre"),
                ("Liberation Serif", "liberation serif"),
                ("Noto Serif Hebrew", "noto serif hebrew"),
                ("Noto Sans Hebrew", "noto sans hebrew"),
                ("DejaVu Sans", "dejavu sans"),
            ],
        ),
        "frankruehl" | "frank ruehl" => (
            "FrankRuehl",
            &[
                ("Frank Ruhl Hofshi", "frank ruhl hofshi"),
                ("Frank Ruehl CLM", "frank ruehl clm"),
                ("Noto Serif Hebrew", "noto serif hebrew"),
                ("Liberation Serif", "liberation serif"),
                ("Noto Sans Hebrew", "noto sans hebrew"),
                ("DejaVu Sans", "dejavu sans"),
            ],
        ),
        "miriam" => (
            "Miriam",
            &[
                ("Miriam Libre", "miriam libre"),
                ("Miriam CLM", "miriam clm"),
                ("DejaVu Sans", "dejavu sans"),
                ("Noto Sans Hebrew", "noto sans hebrew"),
            ],
        ),
        "narkisim" => (
            "Narkisim",
            &[
                ("Noto Serif Hebrew", "noto serif hebrew"),
                ("Liberation Serif", "liberation serif"),
                ("Noto Sans Hebrew", "noto sans hebrew"),
                ("DejaVu Sans", "dejavu sans"),
            ],
        ),
        "biz udpゴシック (embedded metrics)" if cjk_doc => (
            EMBEDDED_BIZ_UDP_GOTHIC_METRICS,
            &[
                ("Noto Sans JP", "noto sans jp"),
                ("Carlito", "carlito"),
                ("DejaVu Sans", "dejavu sans"),
            ],
        ),
        "ms gothic" => (
            "MS Gothic",
            &[
                ("Noto Sans JP", "noto sans jp"),
                ("DejaVu Sans", "dejavu sans"),
                ("Liberation Sans", "liberation sans"),
            ],
        ),
        "ms pgothic" => (
            "MS PGothic",
            &[
                ("Noto Sans JP", "noto sans jp"),
                ("DejaVu Sans", "dejavu sans"),
                ("Liberation Sans", "liberation sans"),
            ],
        ),
        "ms ui gothic" => (
            "MS UI Gothic",
            &[
                ("Noto Sans JP", "noto sans jp"),
                ("DejaVu Sans", "dejavu sans"),
                ("Liberation Sans", "liberation sans"),
            ],
        ),
        "kaiti" | "楷体" | "楷體" => (
            "KaiTi",
            &[
                ("Noto Sans SC", "noto sans sc"),
                ("Liberation Serif", "liberation serif"),
                ("DejaVu Serif", "dejavu serif"),
                ("DejaVu Sans", "dejavu sans"),
            ],
        ),
        "fangsong" | "仿宋" => (
            "FangSong",
            &[
                ("Noto Sans SC", "noto sans sc"),
                ("Liberation Serif", "liberation serif"),
                ("DejaVu Serif", "dejavu serif"),
                ("DejaVu Sans", "dejavu sans"),
            ],
        ),
        "simhei" | "黑体" | "黑體" if cjk_doc => (
            "SimHei",
            &[
                ("Noto Sans SC", "noto sans sc"),
                ("Carlito", "carlito"),
                ("Liberation Sans", "liberation sans"),
                ("DejaVu Sans", "dejavu sans"),
            ],
        ),
        "ms mincho" if cjk_doc => (
            "MS Mincho",
            &[
                ("Noto Sans JP", "noto sans jp"),
                ("Liberation Serif", "liberation serif"),
                ("DejaVu Serif", "dejavu serif"),
                ("DejaVu Sans", "dejavu sans"),
            ],
        ),
        "ms pmincho" if cjk_doc => (
            "MS PMincho",
            &[
                ("Noto Sans JP", "noto sans jp"),
                ("Liberation Serif", "liberation serif"),
                ("DejaVu Serif", "dejavu serif"),
                ("DejaVu Sans", "dejavu sans"),
            ],
        ),
        "yu mincho" | "游明朝" if cjk_doc => (
            "Yu Mincho",
            &[
                ("Noto Sans JP", "noto sans jp"),
                ("Liberation Serif", "liberation serif"),
                ("DejaVu Serif", "dejavu serif"),
                ("DejaVu Sans", "dejavu sans"),
            ],
        ),
        "pmingliu" | "mingliu" | "新細明體" | "新细明体" | "細明體" if cjk_doc => (
            "PMingLiU",
            &[
                ("Noto Serif TC", "noto serif tc"),
                ("Noto Sans TC", "noto sans tc"),
                ("Noto Sans SC", "noto sans sc"),
                ("Liberation Serif", "liberation serif"),
                ("DejaVu Serif", "dejavu serif"),
                ("DejaVu Sans", "dejavu sans"),
            ],
        ),
        "hgmarugothicmpro" | "hg丸ｺﾞｼｯｸm-pro" if cjk_doc => (
            "MS Gothic",
            &[
                ("Noto Sans JP", "noto sans jp"),
                ("Carlito", "carlito"),
                ("DejaVu Sans", "dejavu sans"),
                ("Liberation Sans", "liberation sans"),
            ],
        ),
        _ => return None,
    };
    candidates
        .iter()
        .find(|(_, cand_low)| index.family(cand_low, false, false).is_some())
        .map(|&(substitute, _)| (requested, substitute))
}

const OPEN_ARABIC_TIMES: &str = "Times New Roman (Open Arabic)";
const OPEN_ARABIC_ARIAL: &str = "Arial (Open Arabic)";
pub(crate) const OPEN_ARABIC_FONT_STACK: &str =
    r#"("Arial", "Liberation Sans", "Noto Sans Arabic", "DejaVu Sans")"#;
pub(crate) const ALT_NOTDEF_DECLARED_PREFIX: &str = "oxwordaltnotdef:";

fn alt_notdef_family_for(target_family: &str) -> Option<String> {
    if !has_any_tls_fonts() {
        return None;
    }
    let key = format!(
        "{ALT_NOTDEF_DECLARED_PREFIX}{}",
        target_family.trim().to_ascii_lowercase()
    );
    EMBEDDED_FONTS_TLS.with(|c| {
        c.borrow()
            .iter()
            .find(|e| e.declared_low == key)
            .map(|e| e.actual_family.clone())
    })
}

/// Returns `true` if the active regular face for `family` covers `ch` (non-zero glyph ID).
pub fn font_has_glyph(family: &str, ch: char) -> bool {
    let low = family.trim().trim_matches(['"', '\'']).to_lowercase();
    if low.is_empty() {
        return false;
    }
    let cache = GLYPH_SUPPORT_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(g) = cache.read() {
        if let Some(&hit) = g.get(&(low.clone(), ch)) {
            return hit;
        }
    }
    let covered = with_active_file_index(|idx| idx.font_has_glyph(&low, ch));
    if let Ok(mut g) = cache.write() {
        g.insert((low, ch), covered);
    }
    covered
}

/// Returns OpenType vertical metrics and `.notdef` (glyph 0) geometry from an installed
/// font file for `family`, used to construct exact-metric `.notdef` fallbacks on Windows.
pub(crate) struct InstalledNotdefMetrics {
    pub upem: u16,
    pub hhea_asc: i16,
    pub hhea_desc: i16,
    pub hhea_gap: i16,
    pub typo_asc: i16,
    pub typo_desc: i16,
    pub typo_gap: i16,
    pub win_asc: u16,
    pub win_desc: u16,
    pub fs_selection: u16,
    pub adv_w: u16,
    pub x_min: i16,
    pub y_min: i16,
    pub x_max: i16,
    pub y_max: i16,
}

pub(crate) fn installed_notdef_metrics(family: &str) -> Option<InstalledNotdefMetrics> {
    let low = family.trim().trim_matches(['"', '\'']).to_lowercase();
    let face_ref = find_font_file_exact(&low, false, false)?;
    let bytes = std::fs::read(&face_ref.path).ok()?;
    let face = Face::parse(&bytes, face_ref.index).ok()?;
    Some(notdef_face_metrics(&face))
}

pub(crate) fn notdef_face_metrics(face: &Face<'_>) -> InstalledNotdefMetrics {
    let upem = face.units_per_em();
    // Face accessors can select OS/2 values. Copy the original hhea table
    // independently so the substitute preserves both metric selections.
    let hhea = face.tables().hhea;
    let (hhea_asc, hhea_desc, hhea_gap) = (hhea.ascender, hhea.descender, hhea.line_gap);
    let (typo_asc, typo_desc, typo_gap, win_asc, win_desc, fs_selection) =
        if let Some(os2) = face.tables().os2 {
            (
                os2.typographic_ascender(),
                os2.typographic_descender(),
                os2.typographic_line_gap(),
                os2.windows_ascender().max(0) as u16,
                os2.windows_descender().unsigned_abs(),
                if os2.use_typographic_metrics() { 0x00C0 } else { 0x0040 },
            )
        } else {
            (
                hhea_asc,
                hhea_desc,
                hhea_gap,
                hhea_asc.max(0) as u16,
                hhea_desc.unsigned_abs(),
                0x0040,
            )
        };
    let gid0 = ttf_parser::GlyphId(0);
    let adv_w = face.glyph_hor_advance(gid0).unwrap_or((upem as f64 * 0.778).round() as u16);
    let (x_min, y_min, x_max, y_max) = face
        .glyph_bounding_box(gid0)
        .map(|bb| (bb.x_min, bb.y_min, bb.x_max, bb.y_max))
        .unwrap_or((
            (adv_w as i32 * 18 / 100) as i16,
            0,
            (adv_w as i32 * 82 / 100) as i16,
            (upem as i32 * 625 / 1000) as i16,
        ));
    InstalledNotdefMetrics {
        upem,
        hhea_asc,
        hhea_desc,
        hhea_gap,
        typo_asc,
        typo_desc,
        typo_gap,
        win_asc,
        win_desc,
        fs_selection,
        adv_w,
        x_min,
        y_min,
        x_max,
        y_max,
    }
}

/// Whether a scalar carries Arabic right-to-left letters that may need script
/// fallback. Include compatibility presentation forms used by older exporters.
pub(crate) fn is_arabic_body_letter(ch: char) -> bool {
    matches!(
        ch,
        '\u{0600}'..='\u{06ff}' | '\u{0750}'..='\u{077f}' | '\u{0870}'..='\u{08ff}'
            | '\u{fb50}'..='\u{fdff}' | '\u{fe70}'..='\u{fefc}'
    ) && unicode_bidi::bidi_class(ch) == unicode_bidi::BidiClass::AL
}

/// Arial's Latin metric substitute lacks Arabic. The document's complex
/// script can use a dedicated face from the same pinned Open font collection.
pub(crate) fn open_arabic_body_font(requested: &str) -> Option<&'static str> {
    if !requested.eq_ignore_ascii_case("Arial")
        || !is_pure_rust()
        || lookup_embedded_regular_family("arial").is_some()
    {
        return None;
    }
    with_active_file_index(|index| open_arabic_body_font_in_index(index, requested))
}

fn open_arabic_body_font_in_index(index: &FontIndex, requested: &str) -> Option<&'static str> {
    (requested.eq_ignore_ascii_case("Arial")
        && index.family("arial", false, false).is_none()
        && index.family("noto sans arabic", false, false).is_some())
    .then_some(OPEN_ARABIC_ARIAL)
}

/// A font should shape the Arabic base and its annotation as one cluster.
fn needs_arabic_mark_coverage(c: char) -> bool {
    matches!(c, '\u{0610}'..='\u{061a}' | '\u{064b}'..='\u{065f}' | '\u{0670}'
        | '\u{06d6}'..='\u{06ed}')
        && unicode_bidi::bidi_class(c) == unicode_bidi::BidiClass::NSM
        && !font_has_glyph("DejaVu Sans", c)
        && font_has_glyph("Noto Sans Arabic", c)
}

pub(crate) fn open_arabic_coverage_font(
    requested: &str,
    mut text: impl Iterator<Item = char>,
) -> Option<&'static str> {
    let candidate = if requested.eq_ignore_ascii_case("Arial") {
        OPEN_ARABIC_ARIAL
    } else if requested.eq_ignore_ascii_case("Times New Roman") {
        OPEN_ARABIC_TIMES
    } else {
        return None;
    };
    (is_pure_rust()
        && !has_exact_font(requested)
        && has_exact_font("Noto Sans Arabic")
        && text.any(|ch| {
            (candidate == OPEN_ARABIC_TIMES && needs_arabic_mark_coverage(ch))
                || (is_arabic_body_letter(ch)
                    && !font_has_glyph("DejaVu Sans", ch)
                    && font_has_glyph("Noto Sans Arabic", ch))
        }))
    .then_some(candidate)
}

fn open_cjk_exact_substitute_available(index: &FontIndex, low: &str, has_catalog: bool) -> bool {
    if matches!(low, "pmingliu" | "mingliu" | "新細明體" | "新细明体" | "細明體")
        || low.eq_ignore_ascii_case(EMBEDDED_BIZ_UDP_GOTHIC_METRICS)
    {
        // A metric-matched CJK face supplies the paragraph line box as well
        // as glyph advances. Latin-only fallbacks cannot stand in for it.
        return open_script_family_in_index_with_cjk(index, low, true).is_some_and(|(family, substitute)| {
            substitute.starts_with("Noto ")
                && has_profile_vertical_metrics(family)
        });
    }
    let (noto, metric_family, latin_fallbacks): (&str, &str, &[&str]) = match low {
        "meiryo" | "メイリオ" => (
            "noto sans jp", "Meiryo", &["carlito", "liberation sans", "dejavu sans"],
        ),
        "kaiti" | "楷体" | "楷體" | "fangsong" | "仿宋" => (
            "noto sans sc", "SimSun", &["liberation serif", "dejavu serif", "dejavu sans"],
        ),
        _ => return false,
    };
    let installed = |name| index.family(name, false, false).is_some();
    let _ = latin_fallbacks;
    let has_glyph_box_fallback = has_catalog
        && match metric_family {
            "Meiryo" => installed("carlito"),
            "SimSun" => installed("liberation serif"),
            _ => false,
        };
    installed(noto)
        || (has_glyph_box_fallback
            && has_profile_vertical_metrics(metric_family))
}

pub(crate) fn installed_japanese_fallback() -> Option<&'static str> {
    if is_pure_rust()
        || EMBEDDED_FONTS_TLS.with(|fonts| {
            fonts.borrow().iter().any(|font| {
                !font.from_cloud
                    && [font.declared_low.as_str(), font.actual_low.as_str()]
                        .iter()
                        .any(|name| cjk_cloud_alias_low(name) == Some("yu mincho"))
            })
        })
    {
        return None;
    }
    with_active_file_index(|index| {
        (index.family("yu mincho", false, false).is_none()
            && index.family("yu gothic", false, false).is_some())
            .then_some("Yu Gothic")
    })
}

pub(crate) fn japanese_glyph_box_size(family: &str, size_pt: f64) -> f64 {
    if !is_pure_rust()
        || size_pt.fract() == 0.0
        || !(family.eq_ignore_ascii_case("Yu Gothic") || family == "游ゴシック")
    {
        return size_pt;
    }
    let has_japanese_face = with_active_file_index(|index| {
        ["yu gothic", "ms gothic", "noto sans jp"]
            .iter()
            .any(|name| index.family(name, false, false).is_some())
    });
    if has_japanese_face {
        size_pt
    } else {
        // A fractional full-em cell can wrap one glyph early when Word's
        // 600 DPI device advances are smaller than the authored point size.
        let device_size = (size_pt * 600.0 / 72.0).round() * 72.0 / 600.0;
        size_pt.min(device_size)
    }
}

pub fn has_exact_font(name: &str) -> bool {
    let low = name.trim().trim_matches('"').trim_matches('\'').to_lowercase();
    if low.is_empty() {
        return false;
    }
    if is_pure_rust()
        && doc_has_cjk()
        && with_active_file_index(|index| {
            let has_catalog = !runtime_cfg().custom_font_dirs.is_empty();
            open_cjk_exact_substitute_available(index, &low, has_catalog)
        })
    {
        return true;
    }
    if find_font_file_exact(&low, false, false).is_some() {
        return true;
    }
    lookup_embedded_regular_family(&low).is_some()
}

/// Проверяет, содержит ли выбранный шрифт базовую кириллицу (`а`..`Я`),
/// чтобы шрифты вроде латинской сборки `Caladea` не проваливались в метрически широкий системный fallback.
pub fn font_supports_cyrillic(family: &str) -> bool {
    let low = family.trim().trim_matches('"').trim_matches('\'').to_lowercase();
    if low.is_empty() {
        return true;
    }
    if let Some(coverage) = with_embedded_font_for_style(&low, false, false, |e| e.supports_cyrillic) {
        return coverage;
    }
    let cache = CYR_SUPPORT_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(g) = cache.read() {
        if let Some(&v) = g.get(&low) {
            return v;
        }
    }
    let supported = if let Some(fp) = find_font_file_exact(&low, false, false) {
        if let Some(sup) = with_active_file_index(|idx| idx.cached_metrics(&fp).map(|m| m.supports_cyrillic)) {
            sup
        } else if let Some(data) = font_index::read_sfnt_metadata_bytes(&fp.path) {
            if let Ok(face) = Face::parse(&data, fp.index) {
                face.glyph_index('а').is_some() && face.glyph_index('Я').is_some()
            } else {
                true
            }
        } else {
            true
        }
    } else {
        true
    };
    if let Ok(mut g) = cache.write() {
        g.insert(low, supported);
    }
    supported
}

/// Возвращает `true`, если оригинальный `Cambria Math` (и близкий `STIX Two Math`) отсутствуют
/// и рендеринг формул идет через открытый OpenType MATH-шрифт (`New Computer Modern Math` / `DejaVu Math`).
pub fn is_open_math_fallback() -> bool {
    !has_exact_font("cambria math") && !has_exact_font("stix two math")
}

/// Возвращает коэффициент масштабирования кегля для математических формул.
/// При активном Metric-Matched Shaping (`Cambria Math` -> `CAMBRIA_MATH_CONSTANTS` + поглифные
/// метрики `x_advance`/`ascent`/`descent`) кегль остается 1.0x без искажения геометрии дробей.
pub fn math_open_font_scale() -> f64 {
    1.0
}

pub(crate) fn read_metrics_from_bytes(
    data: &[u8],
    canon: &str,
    typst_fam: &str,
) -> Option<FontMetrics> {
    read_face_metrics(data, 0, canon, typst_fam)
}

fn read_face_metrics(
    data: &[u8],
    index: u32,
    canon: &str,
    typst_fam: &str,
) -> Option<FontMetrics> {
    let face = Face::parse(data, index).ok()?;
    let upem = face.units_per_em() as f64;
    if upem <= 0.0 {
        return None;
    }
    let hhea_asc = face.ascender() as f64;
    let hhea_desc = face.descender() as f64;
    let hhea_gap = (face.line_gap() as f64).max(0.0);
    let hhea_box = (hhea_asc - hhea_desc) / upem;
    let hhea_adv = (hhea_asc - hhea_desc + hhea_gap) / upem;

    let (typst_box, asc_r, desc_r, win_asc_r, win_desc_r, word_adv, ext_leading_r) =
        if let Some(os2) = face.tables().os2 {
            let typo_asc = os2.typographic_ascender() as f64;
            let typo_desc = os2.typographic_descender() as f64;
            let typo_gap = (os2.typographic_line_gap() as f64).max(0.0);
            let (tb, ar, dr) = if (typo_asc - typo_desc) > 0.0 {
                // Mirror Typst's `ShapedText::measure` non-negative clamping so fonts with
                // a positive `OS/2.sTypoDescender` (e.g. `Lucida Sans Typewriter`) match
                // their actual rendered Typst box height.
                let eff_asc = typo_asc.max(0.0);
                let eff_desc = (-typo_desc).max(0.0);
                (
                    (eff_asc + eff_desc) / upem,
                    eff_asc / upem,
                    eff_desc / upem,
                )
            } else {
                (hhea_box, hhea_asc / upem, hhea_desc.abs() / upem)
            };
            let win_asc = os2.windows_ascender() as f64;
            let win_desc = (os2.windows_descender() as f64).abs();
            let (wa_r, wd_r, word_h, ext_r) = if os2.use_typographic_metrics() {
                (ar, dr, (typo_asc - typo_desc + typo_gap) / upem, 0.0)
            } else {
                let win_h = (win_asc + win_desc) / upem;
                let apple_hhea_gap =
                    hhea_gap > 0.0 && hhea_asc < win_asc && (hhea_gap / upem) >= 0.25;
                let eff_wa = if !apple_hhea_gap && hhea_adv > win_h && hhea_asc > win_asc {
                    hhea_asc
                } else {
                    win_asc
                };
                let single = if apple_hhea_gap {
                    win_h
                } else {
                    win_h.max(hhea_adv)
                };
                let wa = eff_wa / upem;
                let wd = win_desc / upem;
                (wa, wd, single, (single - (wa + wd)).max(0.0))
            };
            (tb, ar, dr, wa_r, wd_r, word_h, ext_r)
        } else {
            (
                hhea_box,
                hhea_asc / upem,
                hhea_desc.abs() / upem,
                hhea_asc / upem,
                hhea_desc.abs() / upem,
                hhea_adv,
                (hhea_gap / upem).max(0.0),
            )
        };

    Some(FontMetrics {
        family: canon.to_string(),
        typst_family: typst_fam.to_string(),
        word_single_ratio: word_adv,
        typst_box_ratio: typst_box,
        ascent_ratio: asc_r,
        descent_ratio: desc_r,
        win_ascent_ratio: win_asc_r,
        win_descent_ratio: win_desc_r,
        ext_leading_ratio: ext_leading_r,
    })
}

fn read_metrics_from_file(face: &FontFace, canon: &str, typst_fam: &str) -> Option<FontMetrics> {
    if let Some(m) = with_active_file_index(|idx| idx.cached_metrics(face).cloned()) {
        return Some(FontMetrics {
            family: canon.to_string(),
            typst_family: typst_fam.to_string(),
            word_single_ratio: m.word_single_ratio,
            typst_box_ratio: m.typst_box_ratio,
            ascent_ratio: m.ascent_ratio,
            descent_ratio: m.descent_ratio,
            win_ascent_ratio: m.win_ascent_ratio,
            win_descent_ratio: m.win_descent_ratio,
            ext_leading_ratio: m.ext_leading_ratio,
        });
    }
    let data = font_index::read_sfnt_metadata_bytes(&face.path)?;
    read_face_metrics(&data, face.index, canon, typst_fam)
}

pub fn get_font_metrics(font_name: Option<&str>, bold: bool, italic: bool) -> FontMetrics {
    let alternate = font_table_alternate(font_name);
    let font_name = alternate.as_deref().or(font_name);
    let emb_affects = embedded_affects_family(font_name);
    let style_slot = usize::from(bold) | (usize::from(italic) << 1);
    let raw_key = font_name.unwrap_or("");
    if !emb_affects {
        let raw_cache = RAW_METRICS_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
        if let Ok(guard) = raw_cache.read() {
            if let Some(slots) = guard.get(raw_key) {
                if let Some(ref m) = slots[style_slot] {
                    return m.clone();
                }
            }
        }
    }

    let cache = METRICS_CACHE.get_or_init(|| RwLock::new(HashMap::new()));

    let orig_low = font_name
        .unwrap_or("")
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .to_lowercase();
    let is_korean_serif = matches!(
        orig_low.as_str(),
        "gungsuh" | "gungsuhche" | "batang" | "batangche"
    );
    let base_ms = canonical_ms_family(font_name);
    let base_ms_low = base_ms.to_ascii_lowercase();
    let canon = normalize_font_name(font_name);
    let canon_low = canon.to_lowercase();

    // Если активны встроенные `.odttf`-шрифты и точный системный файл отсутствует,
    // берем реальные OpenType OS/2 + hhea метрики напрямую из встроенного шрифта (без записи в глобальный кэш).
    if emb_affects {
        if let Some(m) = lookup_embedded_metrics(&orig_low, bold, italic)
            .or_else(|| lookup_embedded_metrics(&canon_low, bold, italic))
        {
            return m;
        }
    }

    let missing_orig = !canon_low.eq_ignore_ascii_case(&base_ms_low)
        || find_font_file_exact(&base_ms_low, bold, italic).is_none();
    // Apply DCMM vertical metrics for all Open substitutes of Aptos (including Carlito /
    // Liberation Sans / Liberation Sans Narrow in Open 53), while leaving native Windows
    // Calibri fallback unchanged.
    let match_vertical_metrics = match aptos::Family::parse(&base_ms_low) {
        Some(aptos) => {
            is_pure_rust()
                || aptos.alternatives().iter().any(|family| {
                    !family.eq_ignore_ascii_case("Calibri") && family.eq_ignore_ascii_case(&canon)
                })
        }
        None => {
            is_pure_rust()
                || open_metric_equivalents(&base_ms_low)
                    .iter()
                    .any(|family| family.eq_ignore_ascii_case(&canon))
        }
    };
    // Paragraph line boxes for Cambria Math text runs use text Cambria OS/2 win metrics
    // (avoiding the huge operator winAscent/winDescent in the MATH table).
    let mm_vert_family = if base_ms_low == "cambria math" {
        "Cambria"
    } else if base_ms_low == "segoe ui symbol" {
        "Segoe UI"
    } else if matches!(base_ms_low.as_str(), "ms ui gothic" | "kaiti" | "fangsong") {
        "MS Gothic"
    } else if is_pure_rust()
        && matches!(base_ms_low.as_str(), "ubuntu" | "arial nova" | "perpetua")
        && lookup_profile_vertical_metrics(base_ms.as_str(), bold, italic).is_none()
    {
        match base_ms_low.as_str() {
            "arial nova" => "Calibri",
            "perpetua" => "Times New Roman",
            _ => "Arial",
        }
    } else {
        base_ms.as_str()
    };
    let mm_vert = if missing_orig && match_vertical_metrics {
        lookup_profile_vertical_metrics(mm_vert_family, bold, italic)
    } else {
        None
    };
    let rtl_vert = if missing_orig {
        crate::bidi::line_metrics(&base_ms, bold)
            .map(|win| (win, crate::bidi::typo_metrics(&base_ms, bold).unwrap_or(win)))
    } else {
        None
    };
    let orig_word_ratio = if find_font_file_exact(&orig_low, false, false).is_none() {
        known_ms_word_single_ratio(&orig_low)
    } else if missing_orig && orig_low != base_ms_low {
        known_ms_word_single_ratio(&base_ms_low)
    } else {
        None
    };
    let cache_name = if is_korean_serif
        || orig_word_ratio.is_some()
        || mm_vert.is_some()
        || rtl_vert.is_some()
        || missing_orig
        || base_ms_low == "segoe ui symbol"
    {
        format!("{orig_low}|{base_ms_low}->{canon_low}")
    } else {
        canon.clone()
    };
    let key = (cache_name, bold, italic);
    if !emb_affects {
        if let Ok(guard) = cache.read() {
            if let Some(m) = guard.get(&key) {
                let raw_cache = RAW_METRICS_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
                if let Ok(mut rg) = raw_cache.write() {
                    rg.entry(raw_key.to_string()).or_default()[style_slot] = Some(m.clone());
                }
                return m.clone();
            }
        }
    }

    let low = canon_low;
    // The MATH face supplies glyphs and formula metrics. Paragraph line boxes
    // use text Cambria, since math's Win ascent/descent includes large operators.
    let line_family = if low == "cambria math" && !missing_orig { "cambria" } else { &low };
    let mut computed = if let Some((fp, open_fam)) = find_font_face_or_open(line_family, bold, italic) {
        let tfam = open_fam.as_deref().unwrap_or(&canon);
        read_metrics_from_file(&fp, &canon, tfam).unwrap_or_else(|| {
            let mut d = FontMetrics::default_tnr();
            d.family = canon.clone();
            d.typst_family = tfam.to_string();
            d
        })
    } else {
        let mut d = FontMetrics::default_tnr();
        d.family = canon.clone();
        d.typst_family = if low == "symbol" || low == "wingdings" {
            normalize_font_name(Some("Times New Roman"))
        } else {
            canon.clone()
        };
        d
    };
    if let Some(((win_asc, win_desc), (typo_asc, typo_desc))) = rtl_vert {
        // Synchronize compiler line-height and paragraph-spacing calculations with
        // the native MS face's OS/2 win and typographic metrics when substituted.
        computed.word_single_ratio = win_asc + win_desc;
        computed.typst_box_ratio = typo_asc + typo_desc;
        computed.ascent_ratio = typo_asc;
        computed.descent_ratio = typo_desc;
        computed.win_ascent_ratio = win_asc;
        computed.win_descent_ratio = win_desc;
        computed.ext_leading_ratio = 0.0;
    } else if let Some(vm) = mm_vert {
        // При Metric-Matched Shaping `ShapedText::measure` использует вертикальные OS/2 метрики
        // целевого MS-шрифта `base_ms`, поэтому `compute_typst_leading` синхронизируется с ними 1-в-1.
        computed.word_single_ratio = vm.word_single_ratio;
        computed.typst_box_ratio = vm.typst_box_ratio;
        computed.ascent_ratio = vm.ascent_ratio;
        computed.descent_ratio = vm.descent_ratio;
        computed.win_ascent_ratio = vm.win_ascent_ratio;
        computed.win_descent_ratio = vm.win_descent_ratio;
        let raw_ext = (vm.word_single_ratio - (vm.win_ascent_ratio + vm.win_descent_ratio)).max(0.0);
        // Only apply legacy GDI `tmExternalLeading` (e.g. Times New Roman 0.0425, Arial 0.0327);
        // larger gaps in profiles reflect `USE_TYPO_METRICS` `sTypoLineGap`, not a top baseline offset.
        computed.ext_leading_ratio = if raw_ext <= 0.08 { raw_ext } else { 0.0 };
        if base_ms_low == "century gothic" {
            // Century Gothic (`GOTHIC.TTF`) has `hhea.ascent = 2060 > usWinAscent = 1989`.
            computed.win_ascent_ratio = computed.win_ascent_ratio.max(2060.0 / 2048.0);
        }
        if base_ms_low == "pmingliu" {
            // Native PMingLiU has useTypo=0 and winAscent+winDescent = 820+204 = 1024 (1.0em).
            computed.word_single_ratio = 1.0;
        }
    }
    if is_korean_serif
        && matches!(
            canon.as_str(),
            "Malgun Gothic" | "Carlito" | "Liberation Sans" | "DejaVu Sans"
        )
    {
        // Реальный межстрочный шаг Gungsuh/Batang в Windows = 1.300em (27.3pt при 14pt 1.5x).
        computed.word_single_ratio = 1.300;
    } else if mm_vert.is_none() {
        if let Some(target_ratio) = orig_word_ratio {
            if missing_orig || find_font_file_exact(&orig_low, false, false).is_none() {
                computed.word_single_ratio = target_ratio;
            }
        }
    }

    if base_ms_low == "segoe ui symbol" {
        // Synchronize compiler leading with `ShapedText::measure`'s Segoe UI Symbol
        // winAscent/winDescent expansion (+369/2048 em over Arial) so pure Segoe UI Symbol
        // paragraphs retain exact 2724/2048 word_single line pitch.
        computed.ascent_ratio = 1780.0 / 2048.0;
        computed.descent_ratio = 511.0 / 2048.0;
        computed.typst_box_ratio = 2291.0 / 2048.0;
    } else if missing_orig && mm_vert.is_none() {
        if base_ms_low == "arial black" {
            computed.win_ascent_ratio = 2254.0 / 2048.0;
            computed.win_descent_ratio = 634.0 / 2048.0;
        } else if base_ms_low == "ebrima" {
            computed.win_ascent_ratio = 2210.0 / 2048.0;
            computed.win_descent_ratio = 514.0 / 2048.0;
        } else if base_ms_low == "colonna mt" {
            computed.win_ascent_ratio = 1460.0 / 2048.0;
            computed.win_descent_ratio = 705.0 / 2048.0;
        } else if base_ms_low == "baskerville old face" {
            computed.win_ascent_ratio = 1805.0 / 2048.0;
            computed.win_descent_ratio = 531.0 / 2048.0;
        } else if matches!(base_ms_low.as_str(), "dubai" | "dubai light" | "dubai medium") {
            computed.win_ascent_ratio = 1129.0 / 1000.0;
            computed.win_descent_ratio = 559.0 / 1000.0;
        } else if base_ms_low == "eb garamond" {
            computed.win_ascent_ratio = 1007.0 / 1000.0;
            computed.win_descent_ratio = 298.0 / 1000.0;
        }
    }

    if !emb_affects {
        if let Ok(mut guard) = cache.write() {
            guard.insert(key, computed.clone());
        }
        let raw_cache = RAW_METRICS_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
        if let Ok(mut rg) = raw_cache.write() {
            rg.entry(raw_key.to_string()).or_default()[style_slot] = Some(computed.clone());
        }
    }
    computed
}

pub(crate) fn uses_intos_substitute(requested: &str, resolved: &str) -> bool {
    if !is_pure_rust() {
        return false;
    }
    let req_low = requested.to_ascii_lowercase();
    if let Some(family) = aptos::Family::parse(&req_low) {
        return family.alternatives().iter().any(|alt| {
            !alt.eq_ignore_ascii_case("Calibri") && resolved.eq_ignore_ascii_case(alt)
        });
    }
    if matches!(
        req_low.as_str(),
        "calibri" | "calibri light" | "corbel" | "candara" | "constantia"
    ) {
        return open_metric_equivalents(&req_low)
            .iter()
            .any(|alt| resolved.eq_ignore_ascii_case(alt));
    }
    false
}

fn is_corbel_family(font_name: Option<&str>, resolved_family: &str) -> bool {
    font_name.is_some_and(|n| {
        n.trim()
            .trim_matches(['"', '\''])
            .eq_ignore_ascii_case("corbel")
    }) || resolved_family.eq_ignore_ascii_case("corbel")
}

pub fn compute_typst_leading(
    font_name: Option<&str>,
    size_pt: f64,
    line_val: Option<f64>,
    line_rule: Option<&str>,
    bold: bool,
    italic: bool,
) -> (f64, f64) {
    let fm = get_font_metrics(font_name, bold, italic);
    let fm_reg = if bold || italic {
        get_font_metrics(font_name, false, false)
    } else {
        fm.clone()
    };
    let word_single = fm.word_single_ratio.max(fm_reg.word_single_ratio) * size_pt;
    let typst_box = fm.typst_box_ratio * size_pt;

    let rule_low = line_rule.unwrap_or("auto").to_lowercase();
    let mut target = match line_val {
        None => word_single,
        Some(lv) => match rule_low.as_str() {
            "exact" => lv / 20.0,
            "atleast" => word_single.max(lv / 20.0),
            _ => (lv / 240.0) * word_single,
        },
    };
    // Windows Word quantizes proportional/single ClearType line pitch for Corbel
    // to the 600 DPI device grid (0.12 pt = 1/600 in). Check the requested name
    // as well as the resolved family so Open/Linux substitution keeps the grid.
    if is_corbel_family(font_name, &fm.family) && !matches!(rule_low.as_str(), "exact" | "atleast")
    {
        target = (target / 0.12).round() * 0.12;
    }

    let mut leading = target - typst_box;
    let min_lead = if line_rule
        .unwrap_or("")
        .eq_ignore_ascii_case("exact")
    {
        -typst_box * 0.85
    } else {
        -typst_box * 0.45
    };
    if leading < min_lead {
        leading = min_lead;
    }
    (
        (leading * 10000.0).round() / 10000.0,
        (target * 10000.0).round() / 10000.0,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn east_asian_story_prefilter_covers_jamo_and_supplementary_ideographs() {
        for ch in ['\u{1100}', '\u{fac0}', '\u{20000}'] {
            let story = format!(
                r#"<w:p xmlns:w="{}"><w:r><w:t>{ch}</w:t></w:r></w:p>"#,
                crate::xml_util::W_NS,
            );
            let parts = HashMap::from([("word/document.xml".into(), story.into_bytes())]);
            assert!(parts_contain_cjk(&parts), "{ch:?}");
        }
    }

    #[test]
    fn latin_web_faces_use_metric_substitutes_only_when_missing() {
        for (family, substitute) in [
            ("Roboto", "Lato"), ("Proxima Nova", "Tahoma"),
            ("Droid Serif", "Cambria"), ("PT Serif", "Calibri"), ("PT Sans", "Segoe UI"),
            ("Source Sans Pro", "Candara"),
            ("Noto Sans", "Open Sans"), ("Noto Serif", "Georgia"), ("Helvetica Neue", "Arial"),
        ] {
            let mut catalog = FontIndex::from_filenames(HashMap::new());
            catalog.add_named_face(&substitute.to_lowercase(), PathBuf::from("substitute.ttf"));
            assert_eq!(resolve_family_in_index(Some(family), &catalog), substitute, "{family}");
            catalog.add_named_face(&family.to_lowercase(), PathBuf::from("original.ttf"));
            assert_eq!(resolve_family_in_index(Some(family), &catalog), family);
        }
    }

    #[test]
    fn authored_open_faces_are_not_virtual_office_aliases() {
        for (face, office) in [
            ("Carlito", "Calibri"), ("Caladea", "Cambria"),
            ("Liberation Sans", "Arial"), ("Liberation Serif", "Times New Roman"),
            ("Liberation Mono", "Courier New"),
        ] {
            let mut index = FontIndex::from_filenames(HashMap::new());
            index.add_named_face(&office.to_ascii_lowercase(), PathBuf::from("office.ttf"));
            assert_eq!(resolve_family_in_index(Some(face), &index), office);
            index.add_named_face(&face.to_ascii_lowercase(), PathBuf::from("native.ttf"));
            assert_eq!(resolve_family_in_index(Some(face), &index), face);
            if has_exact_font(face) {
                assert_eq!(canonical_ms_family(Some(face)), face);
            }
        }
        assert_eq!(canonical_ms_family(Some("Carlito OpenText")), "Aptos");
    }

    #[test]
    fn lato_resolves_native_faces_or_regular_arial_substitute() {
        let index = [
            ("lato-regular.ttf", PathBuf::from("Lato-Regular.ttf")),
            ("lato-bold.ttf", PathBuf::from("Lato-Bold.ttf")),
            ("lato-italic.ttf", PathBuf::from("Lato-Italic.ttf")),
            ("lato-bolditalic.ttf", PathBuf::from("Lato-BoldItalic.ttf")),
        ]
        .into_iter()
        .map(|(key, path)| (key.to_string(), path))
        .collect::<HashMap<_, _>>();
        let index = FontIndex::from_filenames(index);
        assert_eq!(resolve_family_in_index(Some("Lato"), &index), "Lato");
        assert_eq!(
            lookup_in_index(&index, "lato", true, true).map(|face| face.path),
            Some(PathBuf::from("Lato-BoldItalic.ttf"))
        );
        let substitute = FontIndex::from_filenames(HashMap::from([
            ("arial.ttf".to_string(), PathBuf::from("arial.ttf")),
        ]));
        assert_eq!(resolve_family_in_index(Some("Lato"), &substitute), "Arial");
    }

    #[test]
    fn open_virtual_aliases_preserve_original_ms_line_metrics() {
        assert_eq!(canonical_ms_family(Some("DejaVu OpenTradArabic")), "Traditional Arabic");
        assert_eq!(canonical_ms_family(Some("DejaVu OpenSimpArabic")), "Simplified Arabic");
        assert_eq!(canonical_ms_family(Some("DejaVu OpenArabTypeset")), "Arabic Typesetting");
        assert_eq!(canonical_ms_family(Some("DejaVu OpenSakkalMajalla")), "Sakkal Majalla");
        assert_eq!(canonical_ms_family(Some("Carlito OpenSegoeUI")), "Segoe UI");
        assert_eq!(canonical_ms_family(Some("DejaVu OpenSegoeSym")), "Segoe UI Symbol");
        let trad = get_font_metrics(Some("DejaVu OpenTradArabic"), false, false);
        assert!(
            (trad.word_single_ratio - 1.494).abs() < 0.01,
            "got {}",
            trad.word_single_ratio
        );
        let segoe_sym = get_font_metrics(Some("DejaVu OpenSegoeSym"), false, false);
        assert!(
            (segoe_sym.word_single_ratio - 2724.0 / 2048.0).abs() < 0.01,
            "got {}",
            segoe_sym.word_single_ratio
        );
    }

    #[test]
    fn normalize_font_name_handles_aliases_and_cjk() {
        assert!(matches!(
            normalize_font_name(None).as_str(),
            "Times New Roman" | "Liberation Serif" | "DejaVu Serif"
        ));
        assert!(matches!(
            normalize_font_name(Some("")).as_str(),
            "Times New Roman" | "Liberation Serif" | "DejaVu Serif"
        ));
        assert!(matches!(
            normalize_font_name(Some("Times")).as_str(),
            "Times New Roman" | "Liberation Serif" | "DejaVu Serif"
        ));
        assert!(matches!(
            normalize_font_name(Some("Aptos")).as_str(),
            "Aptos" | "Intos" | "Calibri" | "Carlito" | "Liberation Sans" | "DejaVu Sans"
        ));
        assert!(matches!(
            normalize_font_name(Some("Helvetica")).as_str(),
            "Arial" | "Liberation Sans" | "DejaVu Sans"
        ));
        assert!(matches!(
            normalize_font_name(Some("Gungsuh")).as_str(),
            "Malgun Gothic" | "Carlito" | "Liberation Sans" | "DejaVu Sans"
        ));
        assert!(matches!(
            normalize_font_name(Some("BatangChe")).as_str(),
            "Malgun Gothic" | "Carlito" | "Liberation Sans" | "DejaVu Sans"
        ));
        assert!(matches!(
            normalize_font_name(Some("CustomCodeMono")).as_str(),
            "Courier New" | "Liberation Mono" | "DejaVu Sans Mono"
        ));
        assert!(matches!(
            normalize_font_name(Some("CustomGrotesqueSans")).as_str(),
            "Arial" | "Liberation Sans" | "DejaVu Sans"
        ));
    }

    #[test]
    fn open_source_metric_equivalents_map_ms_fonts_without_proprietary_files() {
        // Имитация Linux-окружения с открытыми метрически-совместимыми шрифтами (без MS Core Fonts)
        let mut idx = HashMap::new();
        idx.insert(
            "liberationserif-regular.ttf".to_string(),
            PathBuf::from("/usr/share/fonts/LiberationSerif-Regular.ttf"),
        );
        idx.insert(
            "liberationsans-regular.ttf".to_string(),
            PathBuf::from("/usr/share/fonts/LiberationSans-Regular.ttf"),
        );
        idx.insert(
            "liberationmono-regular.ttf".to_string(),
            PathBuf::from("/usr/share/fonts/LiberationMono-Regular.ttf"),
        );
        idx.insert(
            "carlito-regular.ttf".to_string(),
            PathBuf::from("/usr/share/fonts/Carlito-Regular.ttf"),
        );
        idx.insert(
            "caladea-regular.ttf".to_string(),
            PathBuf::from("/usr/share/fonts/Caladea-Regular.ttf"),
        );
        idx.insert(
            "stixtwomath-regular.otf".to_string(),
            PathBuf::from("/usr/share/fonts/STIXTwoMath-Regular.otf"),
        );

        let mut idx = FontIndex::from_filenames(idx);
        assert_eq!(resolve_family_in_index(Some("Times New Roman"), &idx), "Liberation Serif");
        assert_eq!(resolve_family_in_index(Some("Arial"), &idx), "Liberation Sans");
        assert_eq!(resolve_family_in_index(Some("Courier New"), &idx), "Liberation Mono");
        assert_eq!(resolve_family_in_index(Some("Calibri"), &idx), "Carlito");
        assert_eq!(resolve_family_in_index(Some("Cambria"), &idx), "Caladea");
        assert_eq!(resolve_family_in_index(Some("Cambria Math"), &idx), "STIX Two Math");
        assert_eq!(resolve_family_in_index(Some("Aptos"), &idx), "Carlito");
        for (aptos, intos, file) in [
            ("Aptos", "Intos", "intos-regular.ttf"),
            ("Aptos Display", "Intos Display", "intosdisplay-regular.ttf"),
            ("Aptos Narrow", "Intos Narrow", "intosnarrow-regular.ttf"),
        ] {
            idx.add_filename(file.to_owned(), PathBuf::from(file));
            assert_eq!(resolve_family_in_index(Some(aptos), &idx), intos);
        }
        assert_eq!(resolve_family_in_index(Some("Consolas"), &idx), "Liberation Mono");
    }

    #[test]
    fn cloud_sans_uses_native_face_or_calibri_alternative() {
        let windows = FontIndex::default();
        let open = FontIndex::from_filenames(HashMap::from([
            ("carlito-regular.ttf".into(), PathBuf::from("carlito-regular.ttf")),
        ]));
        for family in [
            "Daytona", "Daytona Condensed", "Grandview Display", "Posterama", "Montserrat",
            "Arial Nova Cond", "Congenial", "Selawik Semilight", "Verdana Pro Cond",
        ] {
            assert_eq!(resolve_family_in_index(Some(family), &windows), "Calibri");
            assert_eq!(resolve_family_in_index(Some(family), &open), "Carlito");
        }
        let installed = FontIndex::from_filenames(HashMap::from([
            ("daytona.ttf".into(), PathBuf::from("daytona.ttf")),
        ]));
        assert_eq!(resolve_family_in_index(Some("Daytona"), &installed), "Daytona");
        assert!(!is_office_cloud_sans_fallback("daytonas"));
        assert!(!is_office_cloud_sans_fallback("aptos serif"));
    }

    #[test]
    fn arabic_body_fallback_recognizes_legacy_presentation_forms() {
        for ch in ['\u{0639}', '\u{0870}', '\u{fba8}', '\u{fefb}'] {
            assert!(is_arabic_body_letter(ch));
        }
        for ch in ['A', '\u{05d0}', '\u{0651}', '\u{0661}', '\u{fd3e}'] {
            assert!(!is_arabic_body_letter(ch));
        }
    }

    #[test]
    fn arabic_body_fallback_requires_noto_and_preserves_native_arial() {
        let mut index = FontIndex::default();
        assert_eq!(open_arabic_body_font_in_index(&index, "Arial"), None);
        index.add_named_face("noto sans arabic", PathBuf::from("arabic.ttf"));
        assert_eq!(open_arabic_body_font_in_index(&index, "Arial"), Some(OPEN_ARABIC_ARIAL));
        assert_eq!(canonical_ms_family(Some(OPEN_ARABIC_ARIAL)), "Arial");
        assert_eq!(open_arabic_body_font_in_index(&index, "Times New Roman"), None);
        index.add_named_face("arial", PathBuf::from("arial.ttf"));
        assert_eq!(open_arabic_body_font_in_index(&index, "Arial"), None);
    }

    #[test]
    fn named_script_substitutions_require_a_matching_face_in_the_pool() {
        let mut index = FontIndex::default();
        assert_eq!(open_script_family_in_index(&index, "traditional arabic"), None);
        index.add_named_face("noto sans arabic", PathBuf::from("arabic.ttf"));
        for name in ["simplified arabic", "traditional arabic", "sakkal majalla"] {
            assert_eq!(open_script_family_in_index(&index, name).map(|(_, open)| open),
                Some("Noto Sans Arabic"));
        }
        assert_eq!(open_script_family_in_index(&index, "david"), None);
        index.add_named_face("noto sans hebrew", PathBuf::from("hebrew.ttf"));
        for name in ["david", "miriam", "frankruehl"] {
            assert_eq!(open_script_family_in_index(&index, name).map(|(_, open)| open),
                Some("Noto Sans Hebrew"));
        }
        // Static multi-weight Open faces take precedence over variable Noto fallbacks.
        index.add_named_face("dejavu sans", PathBuf::from("dejavusans.ttf"));
        index.add_named_face("liberation serif", PathBuf::from("liberationserif.ttf"));
        for name in ["simplified arabic", "traditional arabic", "arabic typesetting", "sakkal majalla"] {
            assert_eq!(open_script_family_in_index(&index, name).map(|(_, open)| open),
                Some("DejaVu Sans"));
        }
        assert_eq!(open_script_family_in_index(&index, "david").map(|(_, open)| open),
            Some("Liberation Serif"));
        assert_eq!(open_script_family_in_index(&index, "frankruehl").map(|(_, open)| open),
            Some("Liberation Serif"));
        assert_eq!(open_script_family_in_index(&index, "times new roman"), None);
    }

    #[test]
    fn korean_serif_fallback_preserves_word_single_ratio() {
        let fm = get_font_metrics(Some("Gungsuh"), false, false);
        assert!(matches!(
            fm.typst_family.as_str(),
            "Malgun Gothic" | "Carlito" | "Liberation Sans" | "DejaVu Sans"
        ));
        assert!((fm.word_single_ratio - 1.300).abs() < 1e-6);
        let (_, target_14_15x) =
            compute_typst_leading(Some("Gungsuh"), 14.0, Some(360.0), Some("auto"), false, false);
        assert!((target_14_15x - 27.3).abs() < 0.01);
    }

    #[test]
    fn compute_typst_leading_auto_single_and_one_half() {
        let (_, t_single) = compute_typst_leading(
            Some("Times New Roman"),
            12.0,
            Some(240.0),
            Some("auto"),
            false,
            false,
        );
        let (_, t_15x) = compute_typst_leading(
            Some("Times New Roman"),
            12.0,
            Some(360.0),
            Some("auto"),
            false,
            false,
        );
        assert!((t_15x / t_single - 1.5).abs() < 1e-4);
    }

    #[test]
    fn compute_typst_leading_exact_and_atleast() {
        let (_, t_exact) = compute_typst_leading(
            Some("Times New Roman"),
            12.0,
            Some(240.0),
            Some("exact"),
            false,
            false,
        );
        assert!((t_exact - 12.0).abs() < 1e-4);

        let (_, t_atleast_big) = compute_typst_leading(
            Some("Times New Roman"),
            12.0,
            Some(400.0),
            Some("atLeast"),
            false,
            false,
        );
        assert!((t_atleast_big - 20.0).abs() < 1e-4);

        let (_, t_single) =
            compute_typst_leading(Some("Times New Roman"), 12.0, None, None, false, false);
        let (_, t_atleast_small) = compute_typst_leading(
            Some("Times New Roman"),
            12.0,
            Some(100.0),
            Some("atLeast"),
            false,
            false,
        );
        assert!((t_atleast_small - t_single).abs() < 1e-4);
    }

    #[test]
    fn compute_typst_leading_bold_never_shrinks_below_regular() {
        let (_, t_reg) =
            compute_typst_leading(Some("Calibri"), 11.0, Some(240.0), Some("auto"), false, false);
        let (_, t_bold) =
            compute_typst_leading(Some("Calibri"), 11.0, Some(240.0), Some("auto"), true, false);
        assert!(t_bold + 1e-6 >= t_reg);
    }

    #[test]
    fn tahoma_and_calibri_light_map_to_accurate_open_equivalents() {
        let mut idx = HashMap::new();
        idx.insert(
            "liberationsans-regular.ttf".to_string(),
            PathBuf::from("/usr/share/fonts/LiberationSans-Regular.ttf"),
        );
        idx.insert(
            "carlito-regular.ttf".to_string(),
            PathBuf::from("/usr/share/fonts/Carlito-Regular.ttf"),
        );
        let idx = FontIndex::from_filenames(idx);
        assert_eq!(resolve_family_in_index(Some("Tahoma"), &idx), "Liberation Sans");
        assert_eq!(resolve_family_in_index(Some("Calibri Light"), &idx), "Carlito");
    }

    #[test]
    fn missing_segoe_weights_and_garamond_use_closer_open_faces() {
        for family in ["segoe ui light", "segoe ui semilight"] {
            assert!(canonical_known_name(family).is_some());
            assert_eq!(open_metric_equivalents(family).first(), Some(&"Carlito OpenSegoeUI"));
            assert_eq!(known_ms_word_single_ratio(family), known_ms_word_single_ratio("segoe ui"));
        }
        assert_eq!(open_metric_equivalents("garamond").first(), Some(&"Linux Libertine G"));
        assert_eq!(known_ms_word_single_ratio("garamond"), Some(1.125));
    }

    #[test]
    fn known_ms_word_single_ratio_covers_tahoma_symbol_segoe_and_consolas() {
        assert!((known_ms_word_single_ratio("tahoma").unwrap() - 2472.0 / 2048.0).abs() < 1e-6);
        assert!((known_ms_word_single_ratio("symbol").unwrap() - 2506.0 / 2048.0).abs() < 1e-6);
        assert!((known_ms_word_single_ratio("segoe ui symbol").unwrap() - 2724.0 / 2048.0).abs() < 1e-6);
        assert!((known_ms_word_single_ratio("consolas").unwrap() - 2398.0 / 2048.0).abs() < 1e-6);
        assert!(known_ms_word_single_ratio("unknown_font_xyz").is_none());
    }

    #[test]
    fn math_open_font_scale_is_in_valid_physical_bounds() {
        let sc = math_open_font_scale();
        assert!((0.85..=1.0).contains(&sc), "unexpected scale {sc}");
    }

    #[test]
    fn embedded_font_metrics_guard_is_scoped_and_restores_tls_on_drop() {
        assert!(!has_active_embedded_fonts());
        {
            let _g = EmbeddedFontMetricsGuard::enter(&[]);
            assert!(!has_active_embedded_fonts());
        }
        assert!(!has_active_embedded_fonts());
    }

    #[test]
    fn metric_matched_vertical_ratios_available_for_open_font_substitutes() {
        for fam in ["Times New Roman", "Calibri", "Cambria", "Arial", "Tahoma", "Cambria Math"] {
            let vm = oxdocx_metrics::lookup_vertical_metrics(fam, false, false)
                .unwrap_or_else(|| panic!("expected DCMM vertical metrics for {fam}"));
            assert!(vm.word_single_ratio > 1.0 && vm.word_single_ratio < 1.5);
            assert!(vm.win_ascent_ratio > 0.7);
        }
    }

    #[test]
    fn office_cloud_sans_fonts_fall_back_to_calibri_and_carlito_when_absent() {
        let mut win_idx = HashMap::new();
        win_idx.insert("calibri.ttf".to_string(), PathBuf::from("C:/Windows/Fonts/calibri.ttf"));
        let mut open_idx = HashMap::new();
        open_idx.insert(
            "carlito-regular.ttf".to_string(),
            PathBuf::from("/usr/share/fonts/Carlito-Regular.ttf"),
        );
        let mut win_idx = FontIndex::from_filenames(win_idx);
        let open_idx = FontIndex::from_filenames(open_idx);
        for fam in ["Trade Gothic Next", "Trade Gothic Next Cond", "Tenorite", "Grandview"] {
            assert_eq!(resolve_family_in_index(Some(fam), &win_idx), "Calibri");
            assert_eq!(resolve_family_in_index(Some(fam), &open_idx), "Carlito");
        }
        // Если облачный шрифт установлен локально — используется он сам.
        win_idx.add_filename("tenorite.ttf".to_string(), PathBuf::from("C:/Fonts/tenorite.ttf"));
        assert_eq!(resolve_family_in_index(Some("Tenorite"), &win_idx), "Tenorite");
    }

    #[test]
    fn open53_aptos_aliases_and_extended_office_profiles_resolve_cleanly() {
        let mut idx = FontIndex::from_filenames(HashMap::from([
            ("carlito-regular.ttf".to_string(), PathBuf::from("Carlito-Regular.ttf")),
            ("caladea-regular.ttf".to_string(), PathBuf::from("Caladea-Regular.ttf")),
            (
                "liberationsansnarrow-regular.ttf".to_string(),
                PathBuf::from("LiberationSansNarrow-Regular.ttf"),
            ),
        ]));
        idx.add_named_face("carlito opentext", PathBuf::from("Carlito-Regular.ttf"));
        idx.add_named_face("carlito opendisplay", PathBuf::from("Carlito-Regular.ttf"));
        idx.add_named_face(
            "carlito opennarrow",
            PathBuf::from("LiberationSansNarrow-Regular.ttf"),
        );
        idx.add_named_face("caladea openserif", PathBuf::from("Caladea-Regular.ttf"));

        assert_eq!(resolve_family_in_index(Some("Aptos"), &idx), "Carlito OpenText");
        assert_eq!(resolve_family_in_index(Some("Aptos Display"), &idx), "Carlito OpenDisplay");
        assert_eq!(resolve_family_in_index(Some("Aptos Narrow"), &idx), "Carlito OpenNarrow");
        assert_eq!(resolve_family_in_index(Some("Aptos Serif"), &idx), "Caladea OpenSerif");

        assert_eq!(canonical_ms_family(Some("Carlito OpenText")), "Aptos");
        assert_eq!(canonical_ms_family(Some("Carlito OpenDisplay")), "Aptos Display");
        assert_eq!(canonical_ms_family(Some("Carlito OpenNarrow")), "Aptos Narrow");
        assert_eq!(canonical_ms_family(Some("Caladea OpenSerif")), "Aptos Serif");

        for fam in [
            "Aptos Serif",
            "Franklin Gothic Book",
            "Franklin Gothic Demi",
            "Gadugi",
            "Cascadia Code",
            "Corbel",
            "Candara",
            "Constantia",
        ] {
            assert!(canonical_known_name(&fam.to_ascii_lowercase()).is_some(), "{fam}");
            assert!(
                oxdocx_metrics::lookup_vertical_metrics(fam, false, false).is_some(),
                "missing DCMM vertical metrics for {fam}"
            );
        }
    }

    #[test]
    fn lucida_typewriter_mangal_segoe_symbol_and_cjk_cloud_aliases_resolve() {
        // Lucida Sans Typewriter maps to Liberation Mono in Open pools and preserves
        // its hhea 2406/2048 word_single_ratio.
        let open_idx = FontIndex::from_filenames(HashMap::from([
            (
                "liberationmono-regular.ttf".to_string(),
                PathBuf::from("LiberationMono-Regular.ttf"),
            ),
            (
                "carlito-regular.ttf".to_string(),
                PathBuf::from("Carlito-Regular.ttf"),
            ),
        ]));
        assert_eq!(
            resolve_family_in_index(Some("Lucida Sans Typewriter"), &open_idx),
            "Liberation Mono"
        );
        assert!(
            (known_ms_word_single_ratio("lucida sans typewriter").unwrap() - 2406.0 / 2048.0).abs()
                < 1e-6
        );

        // When native LTYPE.TTF (buggy positive OS/2.sTypoDescender = +420) is present,
        // typst_box_ratio matches Typst's clamped ascender (1579/2048) instead of (1579-420)/2048.
        if find_font_file_exact("lucida sans typewriter", false, false).is_some() {
            let ltype = get_font_metrics(Some("Lucida Sans Typewriter"), false, false);
            assert!(
                (ltype.typst_box_ratio - 1579.0 / 2048.0).abs() < 0.01,
                "expected clamped Typst box ~0.771, got {}",
                ltype.typst_box_ratio
            );
            assert!(
                (ltype.word_single_ratio - 2406.0 / 2048.0).abs() < 0.01,
                "expected word_single ~1.175, got {}",
                ltype.word_single_ratio
            );
        }

        // Mangal falls back to Nirmala UI on Windows (when present) and Carlito in Open pools.
        assert_eq!(canonical_known_name("mangal"), Some("Mangal"));
        assert_eq!(open_metric_equivalents("mangal").first(), Some(&"Nirmala UI"));
        assert_eq!(resolve_family_in_index(Some("Mangal"), &open_idx), "Carlito");
        let win_nirmala = FontIndex::from_filenames(HashMap::from([(
            "nirmala.ttc".to_string(),
            PathBuf::from("nirmala.ttc"),
        )]));
        assert_eq!(
            resolve_family_in_index(Some("Mangal"), &win_nirmala),
            "Nirmala UI"
        );

        // Segoe UI Symbol vertical box stays synced with ShapedText::measure's winAscent expansion.
        let sym = get_font_metrics(Some("Segoe UI Symbol"), false, false);
        assert!((sym.ascent_ratio - 1780.0 / 2048.0).abs() < 1e-6);
        assert!((sym.descent_ratio - 511.0 / 2048.0).abs() < 1e-6);
        assert!((sym.typst_box_ratio - 2291.0 / 2048.0).abs() < 1e-6);
    }

    #[test]
    fn fullwidth_japanese_ms_gothic_names_canonicalize_and_resolve_open_substitutes() {
        for (alias, canonical) in [
            ("ｍｓゴシック", "MS Gothic"),
            ("ＭＳ　Ｐゴシック", "MS PGothic"),
        ] {
            assert_eq!(canonical_known_name(alias), Some(canonical));
        }
        assert_eq!(canonical_known_name(&"ＭＳ ゴシック".to_lowercase()), Some("MS Gothic"));
        assert_eq!(canonical_known_name(&"ＭＳ Ｐゴシック".to_lowercase()), Some("MS PGothic"));
        assert_eq!(canonical_known_name("ms-pgothic"), Some("MS PGothic"));
        assert_eq!(canonical_ms_family(Some("ＭＳ ゴシック")), "MS Gothic");
        assert_eq!(canonical_ms_family(Some("ＭＳ Ｐゴシック")), "MS PGothic");

        let mut ow_idx = FontIndex::default();
        ow_idx.add_named_face("noto sans jp", PathBuf::from("NotoSansJP-Regular.ttf"));
        ow_idx.add_named_face("dejavu sans", PathBuf::from("DejaVuSans.ttf"));
        assert_eq!(
            open_script_family_in_index(&ow_idx, "ms gothic"),
            Some(("MS Gothic", "Noto Sans JP"))
        );
        assert_eq!(
            open_script_family_in_index(&ow_idx, "ms pgothic"),
            Some(("MS PGothic", "Noto Sans JP"))
        );

        let mut o53_idx = FontIndex::default();
        o53_idx.add_named_face("dejavu sans", PathBuf::from("DejaVuSans.ttf"));
        o53_idx.add_named_face("liberation sans", PathBuf::from("LiberationSans-Regular.ttf"));
        assert_eq!(
            open_script_family_in_index(&o53_idx, "ms gothic"),
            Some(("MS Gothic", "DejaVu Sans"))
        );
        assert_eq!(
            open_script_family_in_index(&o53_idx, "ms pgothic"),
            Some(("MS PGothic", "DejaVu Sans"))
        );
    }

    #[test]
    fn open_sans_uses_os2_line_ratio_and_sans_equivalents() {
        for family in ["open sans", "open sans semibold", "open sans light"] {
            assert!(canonical_known_name(family).is_some());
            assert_eq!(
                open_metric_equivalents(family),
                &["Arial", "Liberation Sans", "DejaVu Sans"]
            );
            assert!(
                (known_ms_word_single_ratio(family).unwrap() - 2789.0 / 2048.0).abs() < 1e-6
            );
        }
        assert!(canonical_known_name("open sans extrabold").is_none());
        let mut o53_idx = FontIndex::default();
        o53_idx.add_named_face("liberation sans", PathBuf::from("LiberationSans-Regular.ttf"));
        o53_idx.add_named_face("carlito", PathBuf::from("Carlito-Regular.ttf"));
        assert_eq!(
            resolve_family_in_index(Some("Open Sans"), &o53_idx),
            "Liberation Sans"
        );
    }

    #[test]
    fn corbel_auto_leading_quantizes_to_600dpi_grid() {
        for fam in ["Corbel"] {
            let (_, pitch_single) =
                compute_typst_leading(Some(fam), 11.0, None, None, false, false);
            let rem_single = (pitch_single / 0.12 - (pitch_single / 0.12).round()).abs();
            assert!(
                rem_single < 1e-4,
                "{fam} 11pt single pitch {pitch_single} is not on 0.12pt grid"
            );

            let (_, pitch_115) =
                compute_typst_leading(Some(fam), 11.0, Some(276.0), Some("auto"), false, false);
            let rem_115 = (pitch_115 / 0.12 - (pitch_115 / 0.12).round()).abs();
            assert!(
                rem_115 < 1e-4,
                "{fam} 11pt 1.15x pitch {pitch_115} is not on 0.12pt grid"
            );

            // Exact spacing must remain unquantized.
            let (_, pitch_exact) =
                compute_typst_leading(Some(fam), 11.0, Some(285.0), Some("exact"), false, false);
            assert!(
                (pitch_exact - 14.25).abs() < 1e-4,
                "{fam} exact 14.25pt should not be rounded, got {pitch_exact}"
            );
        }

        // Unrelated faces like Arial keep continuous Word line pitch.
        let arial_fm = get_font_metrics(Some("Arial"), false, false);
        let (_, arial_target) =
            compute_typst_leading(Some("Arial"), 11.0, None, None, false, false);
        let expected_arial = arial_fm.word_single_ratio * 11.0;
        assert!(
            (arial_target - expected_arial).abs() < 1e-3,
            "expected continuous Arial pitch {expected_arial}, got {arial_target}"
        );
    }

    #[test]
    fn packaged_alternate_disambiguates_default_font_placeholder() {
        let missing = "absent document text face";
        let mut face = EmbeddedFont {
            declared_family: "Calibri".into(),
            actual_family: "Subset".into(),
            bold: false,
            italic: false,
            supports_cyrillic: false,
            from_cloud: false,
            data: Vec::new(),
        };
        let accepts = |font: &EmbeddedFont| {
            can_use_font_alternate(missing, "calibri", std::slice::from_ref(font))
        };
        assert!(!is_safe_font_table_alt(missing, "Calibri"));
        if !is_pure_rust() || has_exact_font("Calibri") {
            assert!(accepts(&face));
        }
        face.bold = true;
        assert!(!accepts(&face));
        face.bold = false;
        face.from_cloud = true;
        assert!(!accepts(&face));
        face.from_cloud = false;
        face.declared_family = "Symbol".into();
        assert!(!can_use_font_alternate(missing, "Symbol", &[face]));
    }

    #[test]
    fn body_font_table_alternates_apply_only_to_safe_missing_faces_and_restore_on_drop() {
        const NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        let mut parts = HashMap::new();
        parts.insert(
            "word/fontTable.xml".to_string(),
            format!(
                r#"<w:fonts xmlns:w="{NS}">
                    <w:font w:name="Custom Display Face"><w:altName w:val="Verdana"/></w:font>
                    <w:font w:name="1"><w:altName w:val="Cambria"/></w:font>
                    <w:font w:name="Lohit Hindi"><w:altName w:val="Cambria"/></w:font>
                    <w:font w:name="Aptos"><w:altName w:val="Times New Roman"/></w:font>
                    <w:font w:name="Custom Cjk Target"><w:altName w:val="MS Mincho"/></w:font>
                    <w:font w:name="Arial"><w:altName w:val="Verdana"/></w:font>
                </w:fonts>"#
            )
            .into_bytes(),
        );
        stage_doc_font_alternates(&parts, &[]);
        {
            let _guard = EmbeddedFontMetricsGuard::enter(&[]);
            if find_font_file_exact("verdana", false, false).is_some()
                || open_metric_equivalents("verdana")
                    .iter()
                    .any(|f| find_font_file_exact(&f.to_ascii_lowercase(), false, false).is_some())
            {
                assert_eq!(
                    font_table_alternate(Some("Custom Display Face")).as_deref(),
                    Some("Verdana")
                );
            }
            assert_eq!(font_table_alternate(Some("1")), None);
            assert_eq!(font_table_alternate(Some("Lohit Hindi")), None);
            assert_eq!(font_table_alternate(Some("Aptos")), None);
            assert_eq!(font_table_alternate(Some("Custom Cjk Target")), None);
            assert_eq!(font_table_alternate(Some("Arial")), None);
        }
        // Clear staged alternates so later tests on this thread start clean.
        stage_doc_font_alternates(&HashMap::new(), &[]);
        assert_eq!(font_table_alternate(Some("Custom Display Face")), None);
    }

    #[test]
    fn packaged_style_fills_only_missing_native_slots() {
        let mut index = FontIndex::default();
        index.add_named_face("sample sans", PathBuf::from("regular.ttf"));
        let mut face = EmbeddedFontEntry {
            declared_low: "sample sans".into(),
            actual_family: "Subset".into(),
            actual_low: "subset".into(),
            bold: true,
            italic: true,
            from_cloud: false,
            supports_cyrillic: false,
            list_marker_coverage: 0,
            metrics: FontMetrics::default_tnr(),
        };
        // Ordinary system lookup succeeds by returning the regular face.
        assert!(lookup_in_index(&index, "sample sans", true, true).is_some());
        assert!(fills_missing_style(&index, "sample sans", (true, true), &face));
        assert!(!fills_missing_style(&index, "sample sans", (true, false), &face));
        assert!(!fills_missing_style(&index, "unknown", (true, true), &face));
        face.from_cloud = true;
        assert!(!fills_missing_style(&index, "sample sans", (true, true), &face));
        face.from_cloud = false;
        face.bold = false;
        face.italic = false;
        assert!(!fills_missing_style(&index, "sample sans", (false, false), &face));
    }

    #[test]
    fn embedded_unicode_family_resolves_only_available_style_slots() {
        if !has_exact_font("Arial") {
            return;
        }
        let Some(face) = find_font_file_exact("arial", false, false) else { return };
        let face = EmbeddedFont {
            declared_family: "École Sans".into(),
            actual_family: "___WRD_EMBED_SUB_1".into(),
            bold: true,
            italic: false,
            supports_cyrillic: true,
            from_cloud: false,
            data: std::fs::read(face.path).unwrap(),
        };
        let _guard = EmbeddedFontMetricsGuard::enter(&[face]);
        assert!(lookup_embedded_metrics("école sans", false, false).is_none());
        assert_eq!(lookup_embedded_font_for_style("ÉCOLE SANS", true, false).as_deref(),
            Some("___WRD_EMBED_SUB_1"));
        assert_eq!(lookup_embedded_metrics("école sans", true, false).unwrap().typst_family,
            "___WRD_EMBED_SUB_1");
    }

    #[test]
    fn embedded_fallback_uses_coverage_of_selected_face_regardless_of_order() {
        if !has_exact_font("Arial") || !has_exact_font("Times New Roman") {
            return;
        }
        let Some(face) = find_font_file_exact("arial", false, false) else { return };
        let regular = EmbeddedFont {
            declared_family: "Test Subset Sans".into(),
            actual_family: "___WRD_EMBED_SUB_27".into(),
            bold: false,
            italic: false,
            supports_cyrillic: true,
            from_cloud: false,
            data: std::fs::read(face.path).unwrap(),
        };
        let bold = EmbeddedFont { bold: true, supports_cyrillic: false, ..regular.clone() };
        for fonts in [[regular.clone(), bold.clone()], [bold, regular]] {
            let _guard = EmbeddedFontMetricsGuard::enter(&fonts);
            let name = "Test Subset Sans";
            assert!(font_supports_cyrillic(name));
        }
    }

    #[test]
    fn cloud_fonts_do_not_trigger_embedded_wrap_suppression_flag() {
        let mut ttf = None;
        for fam in ["arial", "calibri", "times new roman", "liberation sans"] {
            if let Some(face) = find_font_file_exact(fam, false, false) {
                if let Ok(bytes) = std::fs::read(&face.path) {
                    ttf = Some(bytes);
                    break;
                }
            }
        }
        let Some(bytes) = ttf else {
            return;
        };
        let cloud_ef = EmbeddedFont {
            declared_family: "Cloud Sample".to_string(),
            actual_family: "Cloud Sample".to_string(),
            bold: false,
            italic: false,
            supports_cyrillic: true,
            from_cloud: true,
            data: bytes.clone(),
        };
        {
            let _g = EmbeddedFontMetricsGuard::enter(&[cloud_ef]);
            assert!(has_any_tls_fonts());
            assert!(!has_active_embedded_fonts());
        }
        let doc_ef = EmbeddedFont {
            declared_family: "Embedded Sample".to_string(),
            actual_family: "Embedded Sample".to_string(),
            bold: false,
            italic: false,
            supports_cyrillic: true,
            from_cloud: false,
            data: bytes,
        };
        {
            let _g = EmbeddedFontMetricsGuard::enter(&[doc_ef]);
            assert!(has_any_tls_fonts());
            assert!(has_active_embedded_fonts());
        }
        assert!(!has_any_tls_fonts());
    }

    #[test]
    fn embedded_wrap_suppression_requires_a_document_font_reference() {
        const NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        let fonts = [EmbeddedFont {
            declared_family: "Example & Co".into(),
            actual_family: "Example Face".into(),
            bold: false,
            italic: false,
            supports_cyrillic: false,
            from_cloud: false,
            data: Vec::new(),
        }];
        let mut parts = HashMap::from([(
            "word/fontTable.xml".into(),
            format!(r#"<w:fonts xmlns:w="{NS}"><w:font w:name="Example &amp; Co"/></w:fonts>"#)
                .into_bytes(),
        )]);
        assert_eq!(parts_reference_embedded_fonts(&parts, &fonts), Some(false));
        let defaults = [EmbeddedFont {
            declared_family: "Times New Roman".into(),
            ..fonts[0].clone()
        }];
        assert_eq!(parts_reference_embedded_fonts(&parts, &defaults), Some(true));

        for family in ["example &amp; CO", "EXAMPLE FACE"] {
            parts.insert(
                "word/styles.xml".into(),
                format!(r#"<w:styles xmlns:w="{NS}"><w:rFonts w:ascii="{family}"/></w:styles>"#)
                    .into_bytes(),
            );
            assert_eq!(parts_reference_embedded_fonts(&parts, &fonts), Some(true));
        }
    }

    #[test]
    fn cjk_cloud_alias_maps_fullwidth_and_kanji_names() {
        assert_eq!(cjk_cloud_alias_low("ＭＳ 明朝"), Some("ms mincho"));
        assert_eq!(cjk_cloud_alias_low("MS-Mincho"), Some("ms mincho"));
        assert_eq!(cjk_cloud_alias_low("等线"), Some("dengxian"));
        assert_eq!(cjk_cloud_alias_low("DengXian Light"), Some("dengxian"));
        assert_eq!(cjk_cloud_alias_low("黑体"), Some("simhei"));
    }

    #[test]
    fn extended_open_families_and_light_aliases_preserve_expected_metrics() {
        let mut open_idx = FontIndex::from_filenames(HashMap::from([
            (
                "liberationsans-regular.ttf".to_string(),
                PathBuf::from("LiberationSans-Regular.ttf"),
            ),
            (
                "liberationserif-regular.ttf".to_string(),
                PathBuf::from("LiberationSerif-Regular.ttf"),
            ),
            (
                "carlito-regular.ttf".to_string(),
                PathBuf::from("Carlito-Regular.ttf"),
            ),
            (
                "intos-regular.ttf".to_string(),
                PathBuf::from("Intos-Regular.ttf"),
            ),
        ]));
        open_idx.add_named_face("noto sans sc", PathBuf::from("NotoSansSC-Regular.otf"));
        open_idx.add_named_face("carlito opencalibrilight", PathBuf::from("Carlito-Regular.ttf"));
        open_idx.add_named_face("carlito opensegoe", PathBuf::from("Carlito-Regular.ttf"));
        open_idx.add_named_face("carlito opensegoeui", PathBuf::from("Carlito-Regular.ttf"));

        // Aptos weight subfamilies fall back to Intos when absent.
        for fam in ["Aptos Light", "Aptos SemiBold", "Aptos ExtraBold", "Aptos Black"] {
            assert_eq!(resolve_family_in_index(Some(fam), &open_idx), "Intos");
            assert!(
                (known_ms_word_single_ratio(&fam.to_ascii_lowercase()).unwrap() - 2500.0 / 2048.0)
                    .abs()
                    < 1e-6
            );
        }

        // Arial Black and Ebrima map to Liberation Sans (never Liberation Serif) with real OS/2 pitch.
        assert_eq!(resolve_family_in_index(Some("Arial Black"), &open_idx), "Liberation Sans");
        assert!((known_ms_word_single_ratio("arial black").unwrap() - 2888.0 / 2048.0).abs() < 1e-6);
        assert_eq!(resolve_family_in_index(Some("Ebrima"), &open_idx), "Liberation Sans");
        assert!((known_ms_word_single_ratio("ebrima").unwrap() - 2781.0 / 2048.0).abs() < 1e-6);

        // Colonna MT, Aharoni, KaiTi, FangSong and Mangal metrics/equivalents.
        assert_eq!(canonical_known_name("colonnamt"), Some("Colonna MT"));
        assert!((known_ms_word_single_ratio("colonna mt").unwrap() - 2165.0 / 2048.0).abs() < 1e-6);
        assert!(is_office_cloud_sans_fallback("aharoni"));
        assert_eq!(resolve_family_in_index(Some("Aharoni"), &open_idx), "Carlito");
        assert_eq!(canonical_known_name("楷体"), Some("KaiTi"));
        assert_eq!(canonical_known_name("仿宋"), Some("FangSong"));
        assert!((known_ms_word_single_ratio("kaiti").unwrap() - 1.0).abs() < 1e-6);
        assert!((known_ms_word_single_ratio("fangsong").unwrap() - 1.0).abs() < 1e-6);
        assert_eq!(
            open_script_family_in_index(&open_idx, "kaiti"),
            Some(("KaiTi", "Noto Sans SC"))
        );
        assert_eq!(
            open_script_family_in_index(&open_idx, "fangsong"),
            Some(("FangSong", "Noto Sans SC"))
        );
        assert!((known_ms_word_single_ratio("mangal").unwrap() - 3440.0 / 2048.0).abs() < 1e-6);
        let mangal_vm = oxdocx_metrics::lookup_vertical_metrics("Mangal", false, false)
            .expect("Mangal DCMM vertical profile must exist");
        assert!((mangal_vm.word_single_ratio - 3440.0 / 2048.0).abs() < 1e-4);

        // Light/Semilight subfamilies use dedicated non-bold Open aliases.
        assert_eq!(
            resolve_family_in_index(Some("Calibri Light"), &open_idx),
            "Carlito OpenCalibriLight"
        );
        assert_eq!(canonical_ms_family(Some("Carlito OpenCalibriLight")), "Calibri Light");
        assert_eq!(
            resolve_family_in_index(Some("Segoe UI"), &open_idx),
            "Carlito OpenSegoe"
        );
        assert_eq!(
            resolve_family_in_index(Some("Segoe UI Semilight"), &open_idx),
            "Carlito OpenSegoeUI"
        );
    }

    #[test]
    fn corbel_grid_check_matches_requested_name_under_open_substitution() {
        assert!(is_corbel_family(Some("Corbel"), "Carlito"));
        assert!(is_corbel_family(Some("  \"Corbel\"  "), "Liberation Sans"));
        assert!(is_corbel_family(None, "Corbel"));
        assert!(!is_corbel_family(Some("Carlito"), "Carlito"));
        assert!(!is_corbel_family(Some("Arial"), "Liberation Sans"));
    }

    #[test]
    fn academy_engraved_alias_resolves_colonna_mt() {
        let open_idx = FontIndex::from_filenames(HashMap::from([(
            "liberationserif-regular.ttf".to_string(),
            PathBuf::from("LiberationSerif-Regular.ttf"),
        )]));
        assert_eq!(canonical_ms_family(Some("Academy Engraved LET")), "Colonna MT");
        assert_eq!(
            resolve_family_in_index(Some("Academy Engraved LET"), &open_idx),
            "Liberation Serif"
        );
    }

    #[test]
    fn open_cloud_sans_families_preserve_canonical_name_and_word_ratio() {
        let mut open_idx = FontIndex::from_filenames(HashMap::from([
            (
                "liberationsans-regular.ttf".to_string(),
                PathBuf::from("LiberationSans-Regular.ttf"),
            ),
            (
                "carlito-regular.ttf".to_string(),
                PathBuf::from("Carlito-Regular.ttf"),
            ),
            (
                "liberationserif-regular.ttf".to_string(),
                PathBuf::from("LiberationSerif-Regular.ttf"),
            ),
        ]));
        open_idx.add_named_face("carlito opensegoeui", PathBuf::from("Carlito-Regular.ttf"));
        for (req, canon, expected_open, expected_ratio) in [
            ("Ubuntu", "Ubuntu", "Liberation Sans", 1149.0 / 1000.0),
            (
                "Avenir Next LT Pro",
                "Avenir Next LT Pro",
                "Carlito",
                2484.0 / 2048.0,
            ),
            (
                "Avenir Next LT Pro Light",
                "Avenir Next LT Pro Light",
                "Carlito",
                2484.0 / 2048.0,
            ),
            (
                "Avenir Next LT Pro Demi",
                "Avenir Next LT Pro Demi",
                "Carlito",
                2484.0 / 2048.0,
            ),
            ("Fira Sans", "Fira Sans", "Liberation Sans", 1200.0 / 1000.0),
            (
                "Fira Sans Light",
                "Fira Sans Light",
                "Liberation Sans",
                1200.0 / 1000.0,
            ),
            (
                "Fira Sans Medium",
                "Fira Sans Medium",
                "Liberation Sans",
                1200.0 / 1000.0,
            ),
            (
                "Fira Sans SemiBold",
                "Fira Sans SemiBold",
                "Liberation Sans",
                1200.0 / 1000.0,
            ),
            ("Tenorite", "Tenorite", "Carlito", 2458.0 / 2048.0),
            ("Arial Nova", "Arial Nova", "Carlito", 2477.0 / 2048.0),
            ("Perpetua", "Perpetua", "Liberation Serif", 2347.0 / 2048.0),
            (
                "Segoe UI Light",
                "Segoe UI Light",
                "Carlito OpenSegoeUI",
                2724.0 / 2048.0,
            ),
            (
                "Segoe UI Semilight",
                "Segoe UI Semilight",
                "Carlito OpenSegoeUI",
                2724.0 / 2048.0,
            ),
        ] {
            assert_eq!(canonical_ms_family(Some(req)), canon);
            assert_eq!(resolve_family_in_index(Some(req), &open_idx), expected_open);
            let ratio = known_ms_word_single_ratio(&req.to_ascii_lowercase())
                .unwrap_or_else(|| panic!("missing word ratio for {req}"));
            assert!(
                (ratio - expected_ratio).abs() < 1e-6,
                "unexpected ratio for {req}: {ratio} vs {expected_ratio}"
            );
        }
    }

    #[test]
    fn with_active_file_index_does_not_deadlock_with_rayon_workers() {
        use rayon::prelude::*;
        let results: Vec<bool> = (0..16)
            .into_par_iter()
            .map(|_| with_active_file_index(|idx| !idx.font_has_glyph("nonexistent_xyz", 'A')))
            .collect();
        assert!(results.iter().all(|&ok| ok));
    }

    #[test]
    fn font_has_glyph_handles_empty_and_unknown_families() {
        assert!(!font_has_glyph("", 'A'));
        assert!(!font_has_glyph("NonExistentTestFamilyXYZ", 'A'));
        if has_exact_font("Times New Roman") {
            assert!(font_has_glyph("Times New Roman", 'A'));
            assert!(!font_has_glyph("Times New Roman", '\u{FD5E}'));
        }
    }

    #[test]
    fn baskerville_and_dfkai_resolve_windows_and_open_equivalents() {
        let win_idx = FontIndex::from_filenames(HashMap::from([
            ("baskvill.ttf".into(), PathBuf::from("baskvill.ttf")),
        ]));
        assert_eq!(
            canonical_ms_family(Some("Baskerville")),
            "Baskerville Old Face"
        );
        assert_eq!(
            resolve_family_in_index(Some("Baskerville"), &win_idx),
            "Baskerville Old Face"
        );
        assert_eq!(
            canonical_ms_family(Some("標楷體")),
            "Microsoft YaHei"
        );
        assert_eq!(
            canonical_ms_family(Some("DFKai-SB")),
            "Microsoft YaHei"
        );

        let open_idx = FontIndex::from_filenames(HashMap::from([
            (
                "liberationserif-regular.ttf".into(),
                PathBuf::from("LiberationSerif-Regular.ttf"),
            ),
            (
                "carlito-regular.ttf".into(),
                PathBuf::from("Carlito-Regular.ttf"),
            ),
        ]));
        assert_eq!(
            resolve_family_in_index(Some("Baskerville"), &open_idx),
            "Liberation Serif"
        );
        assert_eq!(
            resolve_family_in_index(Some("標楷體"), &open_idx),
            "Carlito"
        );
        assert!(
            (known_ms_word_single_ratio("baskerville").unwrap() - 2336.0 / 2048.0).abs() < 1e-6
        );
        assert!(
            (known_ms_word_single_ratio("baskerville old face").unwrap() - 2336.0 / 2048.0).abs()
                < 1e-6
        );
        assert!(
            (known_ms_word_single_ratio("dfkai-sb").unwrap() - 2703.0 / 2048.0).abs() < 1e-6
        );
        assert_eq!(cjk_cloud_alias_low("游明朝"), Some("yu mincho"));
        assert_eq!(cjk_cloud_alias_low("HG丸ｺﾞｼｯｸM-PRO"), Some("hgmarugothicmpro"));
        assert_eq!(cjk_cloud_alias_low("ＭＳ Ｐ明朝"), Some("ms pmincho"));
    }

    #[test]
    fn dubai_eb_garamond_and_century_gothic_open_metrics() {
        let mut open_idx = FontIndex::from_filenames(HashMap::from([
            ("carlito-regular.ttf".into(), PathBuf::from("Carlito-Regular.ttf")),
            ("liberationsans-regular.ttf".into(), PathBuf::from("LiberationSans-Regular.ttf")),
            ("liberationserif-regular.ttf".into(), PathBuf::from("LiberationSerif-Regular.ttf")),
        ]));
        open_idx.add_named_face("linux libertine g", PathBuf::from("LinLibertine_R_G.ttf"));

        assert_eq!(canonical_ms_family(Some("Dubai")), "Dubai");
        assert_eq!(canonical_ms_family(Some("Dubai Light")), "Dubai Light");
        assert_eq!(canonical_ms_family(Some("Dubai Medium")), "Dubai Medium");
        assert_eq!(resolve_family_in_index(Some("Dubai"), &open_idx), "Carlito");
        assert!((known_ms_word_single_ratio("dubai").unwrap() - 1688.0 / 1000.0).abs() < 1e-6);

        assert_eq!(canonical_ms_family(Some("EB Garamond")), "EB Garamond");
        assert_eq!(
            resolve_family_in_index(Some("EB Garamond"), &open_idx),
            "Linux Libertine G"
        );
        assert!(
            (known_ms_word_single_ratio("eb garamond").unwrap() - 1305.0 / 1000.0).abs() < 1e-6
        );

        // Century Gothic maps to Liberation Sans first so it does not collide with
        // Calibri -> Carlito in Symbol bullet edge matching.
        assert_eq!(
            resolve_family_in_index(Some("Century Gothic"), &open_idx),
            "Liberation Sans"
        );
    }

    #[test]
    fn open_cjk_script_substitutes_gate_on_cjk_text_nodes() {
        let mut open_idx = FontIndex::default();
        open_idx.add_named_face("noto sans jp", PathBuf::from("NotoSansJP-Regular.otf"));
        open_idx.add_named_face("noto sans sc", PathBuf::from("NotoSansSC-Regular.otf"));
        open_idx.add_named_face("liberation serif", PathBuf::from("LiberationSerif-Regular.ttf"));
        open_idx.add_named_face("carlito", PathBuf::from("Carlito-Regular.ttf"));

        for (name, expected_req, expected_open) in [
            ("MS Mincho", "MS Mincho", "Noto Sans JP"),
            ("ＭＳ 明朝", "MS Mincho", "Noto Sans JP"),
            ("ｍｓ明朝", "MS Mincho", "Noto Sans JP"),
            ("ＭＳ　ｐ明朝", "MS PMincho", "Noto Sans JP"),
            ("MS PMincho", "MS PMincho", "Noto Sans JP"),
            ("Yu Mincho", "Yu Mincho", "Noto Sans JP"),
            ("HG丸ｺﾞｼｯｸM-PRO", "MS Gothic", "Noto Sans JP"),
            ("SimHei", "SimHei", "Noto Sans SC"),
            ("黑体", "SimHei", "Noto Sans SC"),
            ("PMingLiU", "PMingLiU", "Noto Sans SC"),
            ("楷体", "KaiTi", "Noto Sans SC"),
            ("仿宋", "FangSong", "Noto Sans SC"),
        ] {
            let low = name.to_lowercase();
            assert_eq!(
                open_script_family_in_index_with_cjk(&open_idx, &low, true),
                Some((expected_req, expected_open)),
                "cjk_doc=true mismatch for {name}"
            );
        }
        // Non-CJK documents must not substitute Latin/bullet MS Mincho slots with Noto Sans JP.
        assert_eq!(
            open_script_family_in_index_with_cjk(&open_idx, "ms mincho", false),
            None
        );
        assert_eq!(
            open_script_family_in_index_with_cjk(&open_idx, "yu mincho", false),
            None
        );
        open_idx.add_named_face("noto sans tc", PathBuf::from("NotoSansTC-Regular.otf"));
        assert_eq!(
            open_script_family_in_index(&open_idx, "pmingliu"),
            Some(("PMingLiU", "Noto Sans TC"))
        );
        open_idx.add_named_face("noto serif tc", PathBuf::from("NotoSerifTC-Regular.otf"));
        assert_eq!(
            open_script_family_in_index(&open_idx, "pmingliu"),
            Some(("PMingLiU", "Noto Serif TC"))
        );

        // CJK characters in non-text metadata (e.g. `<wp:docPr name="図 1"/>`) do not
        // trigger `parts_contain_cjk`, whereas `<w:t>` CJK text does.
        let non_text_cjk = HashMap::from([(
            "word/document.xml".to_string(),
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"><w:body><w:p><w:r><w:drawing><wp:docPr id="1" name="図 1"/></w:drawing></w:r><w:r><w:t>Hello</w:t></w:r></w:p></w:body></w:document>"#.as_bytes().to_vec(),
        )]);
        assert!(!parts_contain_cjk(&non_text_cjk));

        let text_cjk = HashMap::from([(
            "word/document.xml".to_string(),
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>日本語</w:t></w:r></w:p></w:body></w:document>"#.as_bytes().to_vec(),
        )]);
        assert!(parts_contain_cjk(&text_cjk));

        // A file name alone cannot establish that a usable fallback is indexed.
        #[allow(unused_mut)]
        let mut latin_only_idx = FontIndex::from_filenames(HashMap::from([(
            "carlito-regular.ttf".into(),
            PathBuf::from("Carlito-Regular.ttf"),
        )]));
        assert!(open_cjk_exact_substitute_available(&open_idx, "メイリオ", true));
        assert!(open_cjk_exact_substitute_available(&open_idx, "kaiti", true));
        assert!(!open_cjk_exact_substitute_available(&latin_only_idx, "メイリオ", true));
        assert!(!open_cjk_exact_substitute_available(&latin_only_idx, "kaiti", true));
    }
}
