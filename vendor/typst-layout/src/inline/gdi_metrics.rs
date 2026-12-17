//! Режим Windows GDI / DirectWrite glyph-advance matching для точного совпадения
//! ширин строк Microsoft Word (`compat <= 14` GDI 600 DPI / `compat >= 15` Word Line Services).
//!
//! Поддерживает два физически обоснованных режима с O(1) потокобезопасным hot-cache:
//! 1. **Win32 GDI (`GetCharWidthI` из `gdi32.dll`)** — реальные принтерные/GDI ширины глифов
//! Windows TrueType (с защитой от screen-hinted сжатия и сохранением GPOS-кернинга).
//! 2. **DirectWrite `GDI_NATURAL` / Printer Grid Quantization (`Q600` / `Q1440`)** — точное
//! квантование OpenType `hmtx` к принтерной сетке 600 DPI / твипам 1440 DPI без искажений
//! экранного хинтинга `hdmx`/`LTSH` у Arial/Calibri (кроссплатформенно, 0 системных вызовов).

use comemo::Tracked;
use std::cell::{Cell, RefCell};
use std::sync::{Arc, OnceLock};
use typst_library::World;
use typst_library::layout::{Abs, Em};
use typst_library::text::FontInstance;
use typst_syntax::{FileId, RootedPath, VirtualPath, VirtualRoot};

/// Виртуальный путь конфиг-файла настроек Word внутри `MemoryWorld` (100% потокобезопасно при rayon work-stealing).
pub const WORD_CFG_VPATH: &str = "__directcore_word_cfg__";
const WORD_CFG_MAGIC: &[u8; 4] = b"DCWC";

/// Режим вычисления ширины глифа.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GdiEngine {
    #[default]
    Off,
    /// Нативный Win32 GDI `GetCharWidthI` (только для `Times New Roman` / совместимых шрифтов).
    WinGdiTnr,
    /// Нативный Win32 GDI `GetCharWidthI` для всех системных шрифтов Word.
    WinGdiAll,
    /// DirectWrite `GDI_NATURAL` — квантование `hmtx` к сетке `dpi` (600 / 1440 DPI).
    QuantGrid,
}

impl GdiEngine {
    fn to_u8(self) -> u8 {
        match self {
            GdiEngine::Off => 0,
            GdiEngine::WinGdiTnr => 1,
            GdiEngine::WinGdiAll => 2,
            GdiEngine::QuantGrid => 3,
        }
    }

    fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(GdiEngine::Off),
            1 => Some(GdiEngine::WinGdiTnr),
            2 => Some(GdiEngine::WinGdiAll),
            3 => Some(GdiEngine::QuantGrid),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WordGdiConfig {
    pub engine: GdiEngine,
    pub dpi: u16,
    pub blend_pct: u8,
    pub compat_mode: u8,
    pub hyph_zone_pt: f32,
}

/// Кодирует `WordGdiConfig` в 13-байтовый бинарный буфер для виртуального файла `World`.
pub fn encode_word_config(cfg: WordGdiConfig) -> Vec<u8> {
    let mut buf = Vec::with_capacity(13);
    buf.extend_from_slice(WORD_CFG_MAGIC);
    buf.push(cfg.engine.to_u8());
    buf.extend_from_slice(&cfg.dpi.to_le_bytes());
    buf.push(cfg.blend_pct);
    buf.push(cfg.compat_mode);
    buf.extend_from_slice(&cfg.hyph_zone_pt.to_le_bytes());
    buf
}

/// Декодирует 13-байтовый бинарный буфер `WordGdiConfig`.
pub fn decode_word_config(bytes: &[u8]) -> Option<WordGdiConfig> {
    if bytes.len() != 13 || &bytes[0..4] != WORD_CFG_MAGIC {
        return None;
    }
    let engine = GdiEngine::from_u8(bytes[4])?;
    let dpi = u16::from_le_bytes([bytes[5], bytes[6]]);
    let blend_pct = bytes[7].clamp(1, 100);
    let compat_mode = bytes[8].clamp(11, 16);
    let hz = f32::from_le_bytes([bytes[9], bytes[10], bytes[11], bytes[12]]);
    if !hz.is_finite() {
        return None;
    }
    Some(WordGdiConfig {
        engine,
        dpi,
        blend_pct,
        compat_mode,
        hyph_zone_pt: hz.clamp(0.0, 144.0),
    })
}

fn word_cfg_file_id() -> Option<FileId> {
    static CFG_ID: OnceLock<Option<FileId>> = OnceLock::new();
    *CFG_ID.get_or_init(|| {
        VirtualPath::new(WORD_CFG_VPATH)
            .ok()
            .map(|vp| FileId::new(RootedPath::new(VirtualRoot::Project, vp)))
    })
}

/// Возвращает настройки текущего документа Word непосредственно из `World`
/// (100% потокобезопасно при `rayon` work-stealing и учитывается кэшем `comemo`),
/// с fallback на `thread_local! ACTIVE_GDI`.
pub fn config_for_world(world: Tracked<dyn World + '_>) -> WordGdiConfig {
    if let Some(fid) = word_cfg_file_id()
        && let Ok(bytes) = world.file(fid)
        && let Some(cfg) = decode_word_config(bytes.as_slice())
    {
        return cfg;
    }
    ACTIVE_GDI.with(|c| c.get())
}

thread_local! {
    static ACTIVE_GDI: Cell<WordGdiConfig> = const {
        Cell::new(WordGdiConfig {
            engine: GdiEngine::Off,
            dpi: 0,
            blend_pct: 100,
            compat_mode: 15,
            hyph_zone_pt: 17.85,
        })
    };
    // Потоковый 1-элементный hot-cache для O(1) без RwLock и без String::clone на каждый глиф!
    // Ключ включает (font_ptr, ttc_index, lf_height, dpi), чтобы грани из одного .ttc файла не конфликтовали.
    static TL_LAST: RefCell<Option<(usize, u32, i32, u16, Option<Arc<Vec<i32>>>)>> = const {
        RefCell::new(None)
    };
}

/// Потокобезопасный RAII-гард включения Windows GDI / DirectWrite glyph-advance matching
/// на время компиляции одного документа Word (безопасен для `rayon::par_iter`).
pub struct WordGdiGuard {
    prev: WordGdiConfig,
    curr: WordGdiConfig,
}

impl WordGdiGuard {
    pub fn enter(compat_mode: i64) -> Self {
        Self::enter_with_options(compat_mode, None, false, 17.85)
    }

    pub fn enter_with_mode(compat_mode: i64, cli_mode: Option<&str>, pure_rust: bool) -> Self {
        Self::enter_with_options(compat_mode, cli_mode, pure_rust, 17.85)
    }

    pub fn enter_with_options(
        compat_mode: i64,
        cli_mode: Option<&str>,
        pure_rust: bool,
        hyph_zone_pt: f64,
    ) -> Self {
        let cm = compat_mode.clamp(11, 16) as u8;
        let hz = (hyph_zone_pt.clamp(0.0, 144.0)) as f32;
        let mut cfg = if let Some(mode) = cli_mode {
            let engine = parse_engine(mode);
            let dpi = std::env::var("DIRECTCORE_GDI_DPI")
                .ok()
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(600);
            WordGdiConfig {
                engine,
                dpi,
                blend_pct: 100,
                compat_mode: cm,
                hyph_zone_pt: hz,
            }
        } else {
            let mut c = resolve_config(cm);
            c.hyph_zone_pt = hz;
            c
        };
        if pure_rust && matches!(cfg.engine, GdiEngine::WinGdiTnr | GdiEngine::WinGdiAll) {
            cfg.engine = GdiEngine::Off;
        }
        let prev = ACTIVE_GDI.with(|c| {
            let old = c.get();
            c.set(cfg);
            old
        });
        Self { prev, curr: cfg }
    }

    /// Возвращает закодированные байты текущей конфигурации для записи в виртуальный файл `World`.
    pub fn encode_world_bytes(&self) -> Vec<u8> {
        encode_word_config(self.curr)
    }
}

impl Drop for WordGdiGuard {
    fn drop(&mut self) {
        ACTIVE_GDI.with(|c| c.set(self.prev));
    }
}

fn parse_engine(s: &str) -> GdiEngine {
    match s.to_ascii_lowercase().as_str() {
        "off" | "none" | "0" => GdiEngine::Off,
        "tnr" | "gdi_tnr" => GdiEngine::WinGdiTnr,
        "all" | "gdi_all" | "gdi" => GdiEngine::WinGdiAll,
        "quant" | "grid" | "dwrite" | "natural" => GdiEngine::QuantGrid,
        _ => GdiEngine::Off,
    }
}

fn resolve_config(compat_mode: u8) -> WordGdiConfig {
    let blend_pct = std::env::var("DIRECTCORE_GDI_BLEND")
        .ok()
        .and_then(|s| s.parse::<u8>().ok())
        .map(|v| v.clamp(1, 100))
        .unwrap_or(100);

    let env_eng_key = if compat_mode <= 14 {
        "DIRECTCORE_GDI_C14_ENGINE"
    } else {
        "DIRECTCORE_GDI_C15_ENGINE"
    };
    let env_dpi_key = if compat_mode <= 14 {
        "DIRECTCORE_GDI_C14_DPI"
    } else {
        "DIRECTCORE_GDI_C15_DPI"
    };

    if let Ok(es) = std::env::var(env_eng_key).or_else(|_| std::env::var("DIRECTCORE_GDI_ENGINE")) {
        let engine = parse_engine(&es);
        let dpi = std::env::var(env_dpi_key)
            .or_else(|_| std::env::var("DIRECTCORE_GDI_DPI"))
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(600);
        return WordGdiConfig {
            engine,
            dpi,
            blend_pct,
            compat_mode,
            hyph_zone_pt: 17.85,
        };
    }

    // По умолчанию выключено; включается явно через DIRECTCORE_GDI_* или для compat-профилей.
    WordGdiConfig {
        engine: GdiEngine::Off,
        dpi: 0,
        blend_pct: 100,
        compat_mode,
        hyph_zone_pt: 17.85,
    }
}

fn is_word_system_font(family: &str) -> bool {
    matches!(
        family.to_ascii_lowercase().as_str(),
        "times new roman"
            | "arial"
            | "calibri"
            | "calibri light"
            | "cambria"
            | "aptos"
            | "aptos display"
            | "courier new"
            | "consolas"
            | "tahoma"
            | "verdana"
            | "georgia"
            | "segoe ui"
            | "trebuchet ms"
            | "palatino linotype"
            | "garamond"
            | "book antiqua"
            | "century gothic"
            | "lucida console"
            | "ms mincho"
            | "ms gothic"
            | "yu mincho"
            | "yu gothic"
            | "meiryo"
            | "simsun"
            | "microsoft yahei"
            | "malgun gothic"
    )
}

#[cfg(windows)]
mod win_gdi {
    use super::*;
    use rustc_hash::FxHashMap;
    use std::ffi::c_void;
    use std::sync::{OnceLock, RwLock};
    use typst_library::text::FontStyle;

    #[repr(C)]
    struct LogFontW {
        lf_height: i32,
        lf_width: i32,
        lf_escapement: i32,
        lf_orientation: i32,
        lf_weight: i32,
        lf_italic: u8,
        lf_underline: u8,
        lf_strike_out: u8,
        lf_char_set: u8,
        lf_out_precision: u8,
        lf_clip_precision: u8,
        lf_quality: u8,
        lf_pitch_and_family: u8,
        lf_face_name: [u16; 32],
    }

    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
        fn DeleteDC(hdc: *mut c_void) -> i32;
        fn CreateFontIndirectW(lplf: *const LogFontW) -> *mut c_void;
        fn SelectObject(hdc: *mut c_void, h: *mut c_void) -> *mut c_void;
        fn DeleteObject(ho: *mut c_void) -> i32;
        fn GetCharWidthI(
            hdc: *mut c_void,
            gi_first: u32,
            cgi: u32,
            pgi: *const u16,
            pi_widths: *mut i32,
        ) -> i32;
    }

    #[derive(Debug, Clone, PartialEq, Eq, Hash)]
    struct CacheKey {
        family: String,
        weight: u16,
        italic: bool,
        lf_height: i32,
        num_glyphs: u16,
    }

    static WIDTH_CACHE: OnceLock<RwLock<FxHashMap<CacheKey, Option<Arc<Vec<i32>>>>>> =
        OnceLock::new();

    fn fetch_glyph_widths(key: &CacheKey) -> Option<Arc<Vec<i32>>> {
        let ng = key.num_glyphs as usize;
        if ng == 0 || key.lf_height == 0 {
            return None;
        }
        let mut face_buf = [0u16; 32];
        for (i, u) in key.family.encode_utf16().take(31).enumerate() {
            face_buf[i] = u;
        }
        let lf = LogFontW {
            lf_height: key.lf_height,
            lf_width: 0,
            lf_escapement: 0,
            lf_orientation: 0,
            lf_weight: key.weight as i32,
            lf_italic: if key.italic { 1 } else { 0 },
            lf_underline: 0,
            lf_strike_out: 0,
            lf_char_set: 1,
            lf_out_precision: 0,
            lf_clip_precision: 0,
            lf_quality: 0,
            lf_pitch_and_family: 0,
            lf_face_name: face_buf,
        };

        unsafe {
            let hdc = CreateCompatibleDC(std::ptr::null_mut());
            if hdc.is_null() {
                return None;
            }
            let hfont = CreateFontIndirectW(&lf);
            if hfont.is_null() {
                DeleteDC(hdc);
                return None;
            }
            let old = SelectObject(hdc, hfont);
            let mut widths = vec![0i32; ng];
            let ok = GetCharWidthI(hdc, 0, ng as u32, std::ptr::null(), widths.as_mut_ptr());
            SelectObject(hdc, old);
            DeleteObject(hfont);
            DeleteDC(hdc);
            if ok != 0 { Some(Arc::new(widths)) } else { None }
        }
    }

    pub fn get_gdi_table(
        font: &FontInstance,
        lf_height: i32,
        num_glyphs: u16,
        dpi: u16,
    ) -> Option<Arc<Vec<i32>>> {
        // Быстрый потоковый hot-cache по (указателю на байты шрифта, индексу грани TTC, lf_height, dpi).
        let font_ptr = font.data().as_ptr() as usize;
        let font_idx = font.index();
        let tl_hit = TL_LAST.with(|cell| {
            let borrow = cell.borrow();
            if let Some((fp, fi, lh, dp, ref tbl)) = *borrow {
                if fp == font_ptr && fi == font_idx && lh == lf_height && dp == dpi {
                    return Some(tbl.clone());
                }
            }
            None
        });
        if let Some(hit) = tl_hit {
            return hit;
        }

        let info = font.info();
        let key = CacheKey {
            family: info.family.clone(),
            weight: info.variant.weight.to_number(),
            italic: info.variant.style != FontStyle::Normal,
            lf_height,
            num_glyphs,
        };
        let cache = WIDTH_CACHE.get_or_init(|| RwLock::new(FxHashMap::default()));
        let table = if let Ok(guard) = cache.read() {
            if let Some(hit) = guard.get(&key) {
                hit.clone()
            } else {
                drop(guard);
                let computed = fetch_glyph_widths(&key);
                if let Ok(mut wguard) = cache.write() {
                    wguard.insert(key, computed.clone());
                }
                computed
            }
        } else {
            return None;
        };

        TL_LAST.with(|cell| {
            *cell.borrow_mut() = Some((font_ptr, font_idx, lf_height, dpi, table.clone()));
        });
        table
    }
}

#[cfg(not(windows))]
mod win_gdi {
    use super::*;
    pub fn get_gdi_table(
        _font: &FontInstance,
        _lf_height: i32,
        _num_glyphs: u16,
        _dpi: u16,
    ) -> Option<Arc<Vec<i32>>> {
        None
    }
}

pub fn lookup_advance_with_cfg(
    cfg: WordGdiConfig,
    font: &FontInstance,
    size: Abs,
    glyph_id: u16,
    shaped_x_adv: i32,
) -> Option<Em> {
    if cfg.engine == GdiEngine::Off || cfg.dpi == 0 {
        return None;
    }
    let size_pt = size.to_pt();
    if !(3.0..=144.0).contains(&size_pt) {
        return None;
    }
    let info = font.info();
    let ok_font = match cfg.engine {
        GdiEngine::WinGdiTnr => info.family.eq_ignore_ascii_case("Times New Roman"),
        GdiEngine::WinGdiAll | GdiEngine::QuantGrid => is_word_system_font(&info.family),
        GdiEngine::Off => false,
    };
    if !ok_font {
        return None;
    }

    let ttf = font.ttf();
    let num_glyphs = ttf.number_of_glyphs();
    if glyph_id >= num_glyphs {
        return None;
    }
    let raw_hmtx = ttf.glyph_hor_advance(ttf_parser::GlyphId(glyph_id))? as i32;
    if raw_hmtx <= 0 {
        return None;
    }

    let ideal_em = font.to_em(raw_hmtx);
    let ideal_pt = ideal_em.get() * size_pt;
    let dpi_f = cfg.dpi as f64;

    let target_pt = match cfg.engine {
        GdiEngine::QuantGrid => {
            // DirectWrite DWRITE_MEASURING_MODE_GDI_NATURAL / Printer Grid:
            // квантование истинной ширины OpenType hmtx к принтерной сетке (600 / 1440 DPI).
            (ideal_pt * dpi_f / 72.0).round() * 72.0 / dpi_f
        }
        GdiEngine::WinGdiTnr | GdiEngine::WinGdiAll => {
            let lf_height = -((size_pt * dpi_f / 72.0).round() as i32);
            if lf_height == 0 {
                return None;
            }
            let widths = win_gdi::get_gdi_table(font, lf_height, num_glyphs, cfg.dpi)?;
            let gdi_px = *widths.get(glyph_id as usize)?;
            if gdi_px <= 0 {
                return None;
            }
            // Компенсируем целочисленное округление LOGFONT.lfHeight (например 14pt @ 600DPI:
            // lfHeight=-117 -> 14.04pt, 10pt -> -83 -> 9.96pt), чтобы сохранить точный кегль
            // и брать из GDI только истинные посимвольные пропорции TrueType/hinting.
            let actual_lf_pt = (-lf_height as f64) * 72.0 / dpi_f;
            let raw_gdi_pt = (gdi_px as f64) * 72.0 / dpi_f;
            let gdi_pt = if actual_lf_pt > 0.1 {
                raw_gdi_pt * (size_pt / actual_lf_pt)
            } else {
                raw_gdi_pt
            };
            if (gdi_pt - ideal_pt).abs() > size_pt * 0.30 {
                return None;
            }
            gdi_pt
        }
        GdiEngine::Off => return None,
    };

    let eff_base_pt = if cfg.blend_pct < 100 {
        let k = cfg.blend_pct as f64 / 100.0;
        ideal_pt + (target_pt - ideal_pt) * k
    } else {
        target_pt
    };

    let gpos_delta_em = font.to_em(shaped_x_adv - raw_hmtx);
    Some(Em::new(eff_base_pt / size_pt) + gpos_delta_em)
}
