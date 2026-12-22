//! Полный резолвер стилей OOXML: docDefaults, theme1, styles.xml, table styles + cnfStyle, settings.xml.
use crate::xml_util::{
    A_NS, M_NS, WP_NS, WPS_NS, attr_w, child_ns, child_w, desc_ns,
    in_selected_alternate_content, int_attr, is_ns, is_w, onoff, parse_color,
};
use roxmltree::{Document, Node};
use std::collections::{HashMap, HashSet};

#[inline]
fn last_child_w<'a, 'input>(node: Node<'a, 'input>, local: &str) -> Option<Node<'a, 'input>> {
    node.children().filter(|c| is_w(*c, local)).last()
}

std::thread_local! {
    static BALANCE_EAST_ASIA_SPACES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn balance_east_asia_spaces() -> bool {
    BALANCE_EAST_ASIA_SPACES.with(|c| c.get())
}

#[derive(Debug, Clone, PartialEq)]
pub struct BorderDef {
    pub none: bool,
    pub pt: f64,
    pub eff_pt: f64,
    pub color: String,
    pub dash: Option<String>,
}

pub(crate) fn resolve_theme_color(
    node: Node,
    colors: &HashMap<String, String>,
    [name, tint, shade]: [&str; 3],
) -> Option<String> {
    let name = match attr_w(node, name)? {
        "dark1" => "dk1",
        "light1" => "lt1",
        "dark2" => "dk2",
        "light2" => "lt2",
        "hyperlink" => "hlink",
        "followedHyperlink" => "folHlink",
        name => name,
    };
    let color = colors.get(name)?;
    let factor = |attribute| {
        let value = attr_w(node, attribute)?;
        (value.len() == 2).then(|| u8::from_str_radix(value, 16).ok()).flatten()
            .map(|value| f64::from(value) / 255.0)
    };
    let tint = factor(tint);
    let shade = factor(shade);
    if tint.is_none() && shade.is_none() {
        return Some(color.clone());
    }

    // Word adjusts HSL luminance and keeps hue and saturation. A tint wins
    // when the producer wrote both modifiers.
    let rgb = u32::from_str_radix(color.strip_prefix('#')?, 16).ok()?;
    let channels = [16, 8, 0].map(|shift| f64::from((rgb >> shift) & 255) / 255.0);
    if tint.or(shade) == Some(1.0) {
        return Some(color.clone());
    }
    // WordprocessingML theme modifiers use byte HSL components. Keep
    // DrawingML transforms in floating point until their own final paint.
    let (h, s, l) = crate::xml_util::rgb_to_hsl(channels);
    let byte = |x: f64| (x * 255.0).round() / 255.0;
    let lightness = byte(l);
    let adjusted = if let Some(tint) = tint {
        1.0 - (1.0 - lightness) * tint
    } else {
        lightness * shade.unwrap_or(1.0)
    };
    let [r, g, b] = crate::xml_util::hsl_to_rgb(byte(h), byte(s), adjusted)
        .map(|x| (x * 255.0 + 1e-9) as u8);
    Some(format!("#{r:02X}{g:02X}{b:02X}"))
}

fn parse_hex_rgb_channels(hex: &str) -> Option<[f64; 3]> {
    let raw = hex.strip_prefix('#')?;
    if raw.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(raw, 16).ok()?;
    Some([
        f64::from((v >> 16) & 0xFF),
        f64::from((v >> 8) & 0xFF),
        f64::from(v & 0xFF),
    ])
}

fn blend_hex_rgb(fg_hex: &str, bg_hex: &str, fg_weight: f64) -> Option<String> {
    let fg = parse_hex_rgb_channels(fg_hex)?;
    let bg = parse_hex_rgb_channels(bg_hex)?;
    let p = fg_weight.clamp(0.0, 1.0);
    let r = (fg[0] * p + bg[0] * (1.0 - p)).round().clamp(0.0, 255.0) as u8;
    let g = (fg[1] * p + bg[1] * (1.0 - p)).round().clamp(0.0, 255.0) as u8;
    let b = (fg[2] * p + bg[2] * (1.0 - p)).round().clamp(0.0, 255.0) as u8;
    Some(format!("#{r:02X}{g:02X}{b:02X}"))
}

fn shading_pattern_weight(val: &str) -> Option<f64> {
    match val {
        "pct5" => Some(0.05),
        "pct10" => Some(0.10),
        "pct12" => Some(0.125),
        "pct15" => Some(0.15),
        "pct20" => Some(0.20),
        "pct25" => Some(0.25),
        "pct30" => Some(0.30),
        "pct35" => Some(0.35),
        "pct37" => Some(0.375),
        "pct40" => Some(0.40),
        "pct45" => Some(0.45),
        "pct50" => Some(0.50),
        "pct55" => Some(0.55),
        "pct60" => Some(0.60),
        "pct62" => Some(0.625),
        "pct65" => Some(0.65),
        "pct70" => Some(0.70),
        "pct75" => Some(0.75),
        "pct80" => Some(0.80),
        "pct85" => Some(0.85),
        "pct87" => Some(0.875),
        "pct90" => Some(0.90),
        "pct95" => Some(0.95),
        "thinhorzstripe" | "thinvertstripe" | "thinreversediagstripe" | "thindiagstripe" => {
            Some(0.15)
        }
        "horzstripe" | "vertstripe" | "reversediagstripe" | "diagstripe" => Some(0.25),
        "thinhorzcross" | "thindiagcross" => Some(0.25),
        "horzcross" | "diagcross" => Some(0.35),
        _ => None,
    }
}

pub(crate) fn shading_fill(node: Node, colors: &HashMap<String, String>) -> Option<String> {
    let val = attr_w(node, "val").unwrap_or("clear").trim().to_ascii_lowercase();
    if matches!(val.as_str(), "nil" | "none") {
        return None;
    }
    let bg = resolve_theme_color(node, colors, ["themeFill", "themeFillTint", "themeFillShade"])
        .or_else(|| parse_color(attr_w(node, "fill"), Some(colors)));
    let fg = resolve_theme_color(node, colors, ["themeColor", "themeTint", "themeShade"])
        .or_else(|| parse_color(attr_w(node, "color"), Some(colors)));
    if val == "solid" {
        if let Some(c) = fg {
            return Some(c);
        }
        if attr_w(node, "color").is_some_and(|c| c.eq_ignore_ascii_case("auto")) {
            return Some("#000000".to_owned());
        }
        return bg.or_else(|| Some("#000000".to_owned()));
    }
    if let Some(weight) = shading_pattern_weight(&val) {
        let fg_hex = fg.as_deref().unwrap_or("#000000");
        let bg_hex = bg.as_deref().unwrap_or("#FFFFFF");
        return blend_hex_rgb(fg_hex, bg_hex, weight);
    }
    bg
}

pub(crate) fn shading_clears_background(node: Node, colors: &HashMap<String, String>) -> bool {
    shading_fill(node, colors).is_none()
        && matches!(
            attr_w(node, "val").unwrap_or("clear").trim().to_ascii_lowercase().as_str(),
            "" | "nil" | "none" | "clear"
        )
}

pub(crate) fn resolve_color_node(node: Node, colors: &HashMap<String, String>) -> Option<String> {
    resolve_theme_color(node, colors, ["themeColor", "themeTint", "themeShade"])
        .or_else(|| parse_color(attr_w(node, "val"), Some(colors)))
}

fn parse_w14_text_fill_color(node: Node, colors: &HashMap<String, String>) -> Option<String> {
    const W14: &str = "http://schemas.microsoft.com/office/word/2010/wordml";
    fn read_w14_attr<'a>(el: Node<'a, '_>, name: &str) -> Option<&'a str> {
        el.attribute((W14, name)).or_else(|| el.attribute(name))
    }
    let resolve_clr_el = |clr_el: Node| -> Option<String> {
        let base_hex = match clr_el.tag_name().name() {
            "srgbClr" => parse_color(read_w14_attr(clr_el, "val"), Some(colors))?,
            "schemeClr" => {
                let raw_key = read_w14_attr(clr_el, "val")?;
                let (mapped_key, fallback_key) = match raw_key {
                    "tx1" | "text1" => ("t1", "dk1"),
                    "bg1" | "background1" => ("bg1", "lt1"),
                    "tx2" | "text2" => ("t2", "dk2"),
                    "bg2" | "background2" => ("bg2", "lt2"),
                    "dark1" => ("dark1", "dk1"),
                    "light1" => ("light1", "lt1"),
                    "dark2" => ("dark2", "dk2"),
                    "light2" => ("light2", "lt2"),
                    "hyperlink" => ("hyperlink", "hlink"),
                    "followedHyperlink" => ("followedHyperlink", "folHlink"),
                    other => (other, other),
                };
                colors
                    .get(mapped_key)
                    .or_else(|| colors.get(fallback_key))?
                    .clone()
            }
            _ => return None,
        };
        let mut rgb = parse_hex_rgb_channels(&base_hex)?;
        let mut channels = [rgb[0] / 255.0, rgb[1] / 255.0, rgb[2] / 255.0];
        let mut lum_mod: Option<f64> = None;
        let mut lum_off: Option<f64> = None;
        let mut tint: Option<f64> = None;
        let mut shade: Option<f64> = None;
        let mut alpha: Option<f64> = None;
        for m in clr_el.children().filter(|c| c.is_element()) {
            let v = read_w14_attr(m, "val").and_then(|s| s.parse::<f64>().ok());
            match m.tag_name().name() {
                "lumMod" => lum_mod = v.map(|x| x / 100_000.0),
                "lumOff" => lum_off = v.map(|x| x / 100_000.0),
                "tint" => tint = v.map(|x| x / 100_000.0),
                "shade" => shade = v.map(|x| x / 100_000.0),
                "alpha" => alpha = v.map(|x| (x / 100_000.0).clamp(0.0, 1.0)),
                _ => {}
            }
        }
        if lum_mod.is_some() || lum_off.is_some() {
            let (h, s, mut l) = crate::xml_util::rgb_to_hsl(channels);
            if let Some(lm) = lum_mod {
                l *= lm;
            }
            if let Some(lo) = lum_off {
                l += lo;
            }
            channels = crate::xml_util::hsl_to_rgb(h, s, l.clamp(0.0, 1.0));
        }
        if let Some(t) = tint {
            for c in &mut channels {
                *c = (*c * t + (1.0 - t)).clamp(0.0, 1.0);
            }
        }
        if let Some(sh) = shade {
            for c in &mut channels {
                *c = (*c * sh).clamp(0.0, 1.0);
            }
        }
        rgb = [channels[0] * 255.0, channels[1] * 255.0, channels[2] * 255.0];
        if let Some(a) = alpha {
            for c in &mut rgb {
                *c = (*c * a + 255.0 * (1.0 - a)).clamp(0.0, 255.0);
            }
        }
        Some(format!(
            "#{:02X}{:02X}{:02X}",
            rgb[0].round() as u8,
            rgb[1].round() as u8,
            rgb[2].round() as u8
        ))
    };

    if let Some(sf) = node
        .children()
        .find(|c| c.is_element() && c.tag_name().name() == "solidFill")
    {
        return sf
            .children()
            .filter(|c| c.is_element())
            .find_map(resolve_clr_el);
    }
    if let Some(gf) = node
        .children()
        .find(|c| c.is_element() && c.tag_name().name() == "gradFill")
    {
        if let Some(gslst) = gf
            .children()
            .find(|c| c.is_element() && c.tag_name().name() == "gsLst")
        {
            return gslst
                .children()
                .filter(|c| c.is_element() && c.tag_name().name() == "gs")
                .find_map(|gs| gs.children().filter(|c| c.is_element()).find_map(resolve_clr_el));
        }
    }
    None
}

fn border_color(node: Node, colors: &HashMap<String, String>) -> String {
    resolve_theme_color(node, colors, ["themeColor", "themeTint", "themeShade"])
        .or_else(|| parse_color(attr_w(node, "color"), Some(colors)))
        .unwrap_or_else(|| "#000000".to_owned())
}

pub fn parse_border_node(node: Node, theme_colors: &HashMap<String, String>) -> BorderDef {
    let val = attr_w(node, "val").unwrap_or("none").to_ascii_lowercase();
    if matches!(val.as_str(), "none" | "nil") {
        return BorderDef {
            none: true,
            pt: 0.0,
            eff_pt: 0.0,
            color: String::new(),
            dash: None,
        };
    }
    let sz = (int_attr(Some(node), "sz").unwrap_or(4) as f64) / 8.0;
    let clr = border_color(node, theme_colors);
    let dash = if val.contains("dash") {
        Some("dashed".to_string())
    } else if val.contains("dot") {
        Some("dotted".to_string())
    } else {
        None
    };
    let is_compound = ["double", "triple", "thickthin", "thinthick"]
        .iter()
        .any(|k| val.contains(k));
    let pt = sz.clamp(0.25, 6.0);
    let eff_pt = if is_compound {
        (sz * 1.85).min(8.0)
    } else {
        pt
    };
    BorderDef {
        none: false,
        pt,
        eff_pt,
        color: clr,
        dash,
    }
}

pub fn extract_borders(
    el: Option<Node>,
    theme_colors: &HashMap<String, String>,
) -> HashMap<String, BorderDef> {
    let mut res = HashMap::new();
    let Some(node) = el else {
        return res;
    };
    for (side, preferred) in [
        ("top", "top"),
        ("bottom", "bottom"),
        ("left", "start"),
        ("right", "end"),
        ("insideH", "insideH"),
        ("insideV", "insideV"),
    ] {
        if let Some(n) = child_w(node, preferred).or_else(|| child_w(node, side)) {
            res.insert(side.to_string(), parse_border_node(n, theme_colors));
        }
    }
    res
}

pub fn extract_cell_mar(el: Option<Node>) -> HashMap<String, f64> {
    let mut res = HashMap::new();
    let Some(node) = el else {
        return res;
    };
    for side in ["top", "bottom", "left", "right", "start", "end"] {
        if let Some(n) = child_w(node, side) {
            if let Some(w) = int_attr(Some(n), "w") {
                let t = attr_w(n, "type").unwrap_or("dxa").to_ascii_lowercase();
                if t == "dxa" {
                    let key = match side {
                        "start" => "left",
                        "end" => "right",
                        _ => side,
                    };
                    res.insert(key.to_string(), (w as f64 / 20.0).max(0.0));
                }
            }
        }
    }
    res
}

#[derive(Debug, Clone)]
pub struct Theme {
    pub major_latin: String,
    pub minor_latin: String,
    pub has_font_scheme: bool,
    major_complex: String,
    minor_complex: String,
    major_ea: HashMap<String, String>,
    minor_ea: HashMap<String, String>,
    major_ea_default: Option<String>,
    minor_ea_default: Option<String>,
    ea_script: Option<String>,
    has_settings_ea_jpan: bool,
    compat_mode: u32,
    declared_fonts: Option<HashSet<String>>,
    pub colors: HashMap<String, String>,
}

impl Theme {
    pub(crate) fn ea_script_for_lang(lang: &str) -> Option<&'static str> {
        let low = lang.trim().to_ascii_lowercase();
        let mut tags = low.split(['-', '_']);
        match tags.next()? {
            "ja" => Some("Jpan"),
            "ko" => Some("Hang"),
            "zh" if tags.any(|tag| matches!(tag, "hant" | "tw" | "hk" | "mo")) => {
                Some("Hant")
            }
            "zh" => Some("Hans"),
            _ => None,
        }
    }

    pub fn resolve_east_asia(&self, theme_ref: &str) -> Option<&str> {
        let is_major = theme_ref.to_ascii_lowercase().contains("major");
        let map = if is_major { &self.major_ea } else { &self.minor_ea };
        let def = if is_major {
            self.major_ea_default.as_deref()
        } else {
            self.minor_ea_default.as_deref()
        };
        if let Some(script) = self.ea_script.as_deref() {
            if let Some(face) = map.get(&script.to_ascii_lowercase()) {
                return Some(face.as_str());
            }
        }
        if def.is_some() {
            return def;
        }
        // ECMA-376 §17.15.1.88 / Word 2013+: when `<a:fontScheme>` leaves `<a:ea typeface=""/>`
        // empty and omits `<a:font script="Jpan"/>` under `ja-*` `themeFontLang`, Word 2013+
        // resolves `majorEastAsia`/`minorEastAsia` to the modern Japanese Gothic theme default.
        if self.has_font_scheme && self.has_settings_ea_jpan && self.compat_mode >= 15 {
            return Some("Yu Gothic");
        }
        None
    }

    pub(crate) fn resolve_minor_east_asia_for_lang(&self, lang: Option<&str>) -> Option<&str> {
        // ECMA-376 §17.15.1.88: `<w:themeFontLang w:eastAsia="..."/>` governs `minorEastAsia`
        // theme font resolution across the document regardless of per-run `<w:lang>` tags.
        if let Some(script) = self.ea_script.as_deref() {
            if let Some(face) = self.minor_ea.get(&script.to_ascii_lowercase()) {
                return Some(face.as_str());
            }
        }
        if let Some(script) = lang.and_then(Self::ea_script_for_lang) {
            if let Some(face) = self.minor_ea.get(&script.to_ascii_lowercase()) {
                return Some(face.as_str());
            }
        }
        if self.minor_ea_default.is_some() {
            return self.minor_ea_default.as_deref();
        }
        if self.has_font_scheme && self.has_settings_ea_jpan && self.compat_mode >= 15 {
            return Some("Yu Gothic");
        }
        None
    }
}

pub(crate) fn document_rel_part_path(
    parts: &HashMap<String, Vec<u8>>,
    rel_suffix: &str,
    fallback: &str,
) -> Option<String> {
    use crate::xml_util::{rels_path_for, resolve_zip_target};
    use crate::xml_util::{PKG_REL_NS, R_NS, STRICT_BASE};

    const MAIN: &str = "word/document.xml";
    let path = rels_path_for(MAIN);
    let linked = parts
        .get(&path)
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|xml| Document::parse(xml).ok())
        .and_then(|relationships| {
            for r in relationships.root_element().children() {
                if !is_ns(r, PKG_REL_NS, "Relationship")
                    || r.attribute("TargetMode")
                        .is_some_and(|mode| mode.eq_ignore_ascii_case("external"))
                {
                    continue;
                }
                let matches_type = r.attribute("Type").is_some_and(|uri| {
                    uri.strip_prefix(R_NS) == Some(rel_suffix)
                        || uri
                            .strip_prefix(STRICT_BASE)
                            .and_then(|rest| rest.strip_prefix("officeDocument/relationships"))
                            == Some(rel_suffix)
                });
                if matches_type && let Some(target) = r.attribute("Target") {
                    let resolved = resolve_zip_target(MAIN, target);
                    if parts.contains_key(&resolved) {
                        return Some(resolved);
                    }
                }
            }
            None
        });
    linked.or_else(|| parts.contains_key(fallback).then(|| fallback.to_owned()))
}

pub(crate) fn document_rel_part<'a>(
    parts: &'a HashMap<String, Vec<u8>>,
    rel_suffix: &str,
    fallback: &str,
) -> Option<&'a [u8]> {
    let path = document_rel_part_path(parts, rel_suffix, fallback)?;
    parts.get(&path).map(Vec::as_slice)
}

pub(crate) fn theme_part(parts: &HashMap<String, Vec<u8>>) -> Option<&[u8]> {
    document_rel_part(parts, "/theme", "word/theme/theme1.xml")
}

pub fn parse_theme(parts: &HashMap<String, Vec<u8>>) -> Theme {
    let mut colors = HashMap::new();
    for (k, v) in [
        ("dk1", "#000000"),
        ("lt1", "#FFFFFF"),
        ("dk2", "#44546A"),
        ("lt2", "#E7E6E6"),
        ("accent1", "#4472C4"),
        ("accent2", "#ED7D31"),
        ("accent3", "#A5A5A5"),
        ("accent4", "#FFC000"),
        ("accent5", "#5B9BD5"),
        ("accent6", "#70AD47"),
        ("hlink", "#0563C1"),
        ("folHlink", "#954F72"),
        ("text1", "#000000"),
        ("background1", "#FFFFFF"),
        ("text2", "#44546A"),
        ("background2", "#E7E6E6"),
    ] {
        colors.insert(k.to_string(), v.to_string());
    }
    let settings_doc = document_rel_part(parts, "/settings", "word/settings.xml")
        .and_then(|raw| std::str::from_utf8(raw).ok())
        .and_then(|txt| Document::parse(txt).ok());
    let settings_ea_script = settings_doc.as_ref().and_then(|doc| {
        child_w(doc.root_element(), "themeFontLang")
            .and_then(|n| attr_w(n, "eastAsia"))
            .and_then(Theme::ea_script_for_lang)
    });
    let compat_mode = settings_doc
        .as_ref()
        .and_then(|doc| child_w(doc.root_element(), "compat"))
        .and_then(|compat| {
            compat.children().find_map(|c| {
                (is_w(c, "compatSetting") && attr_w(c, "name") == Some("compatibilityMode"))
                    .then(|| attr_w(c, "val").and_then(|v| v.trim().parse::<u32>().ok()))
                    .flatten()
            })
        })
        .unwrap_or(12);
    let has_settings_ea_jpan = settings_ea_script == Some("Jpan");
    let ea_script = settings_ea_script
        .or_else(|| {
            document_rel_part(parts, "/styles", "word/styles.xml")
                .and_then(|raw| std::str::from_utf8(raw).ok())
                .and_then(|txt| Document::parse(txt).ok())
                .and_then(|doc| {
                    child_w(doc.root_element(), "docDefaults")
                        .and_then(|dd| child_w(dd, "rPrDefault"))
                        .and_then(|rd| child_w(rd, "rPr"))
                        .and_then(|rpr| child_w(rpr, "lang"))
                        .and_then(|l| attr_w(l, "eastAsia"))
                        .and_then(Theme::ea_script_for_lang)
                })
        })
        .map(str::to_owned);
    let bidi_script = crate::bidi::complex_theme::bidi_theme_script(parts);
    let mut theme = Theme {
        major_latin: "Calibri Light".to_string(),
        minor_latin: "Calibri".to_string(),
        has_font_scheme: false,
        major_complex: "Times New Roman".to_string(),
        minor_complex: "Times New Roman".to_string(),
        major_ea: HashMap::new(),
        minor_ea: HashMap::new(),
        major_ea_default: None,
        minor_ea_default: None,
        ea_script,
        has_settings_ea_jpan,
        compat_mode,
        declared_fonts: document_rel_part(parts, "/fontTable", "word/fontTable.xml").and_then(|bytes| {
            let doc = Document::parse(std::str::from_utf8(bytes).ok()?).ok()?;
            let root = doc.root_element();
            is_w(root, "fonts").then(|| {
                root.children()
                    .filter(|node| is_w(*node, "font"))
                    .filter_map(|node| attr_w(node, "name"))
                    .map(str::to_ascii_lowercase)
                    .collect()
            })
        }),
        colors,
    };
    let Some(raw) = theme_part(parts) else {
        return theme;
    };
    let Ok(txt) = std::str::from_utf8(raw) else {
        return theme;
    };
    let Ok(doc) = Document::parse(txt) else {
        return theme;
    };
    let root = doc.root_element();
    // parse_theme is also called directly, before package normalization.
    let drawing_ns = root.tag_name().namespace()
        .filter(|ns| crate::xml_util::strict_namespace(ns) == Some(A_NS))
        .unwrap_or(A_NS);
    if let Some(fs) = desc_ns(root, drawing_ns, "fontScheme") {
        theme.has_font_scheme = true;
        for (group, latin, complex, ea_map, ea_def) in [
            (
                "majorFont",
                &mut theme.major_latin,
                &mut theme.major_complex,
                &mut theme.major_ea,
                &mut theme.major_ea_default,
            ),
            (
                "minorFont",
                &mut theme.minor_latin,
                &mut theme.minor_complex,
                &mut theme.minor_ea,
                &mut theme.minor_ea_default,
            ),
        ] {
            let Some(fonts) = child_ns(fs, drawing_ns, group) else {
                continue;
            };
            let mut has_explicit_cs = false;
            for (script, family) in [("latin", latin), ("cs", complex)] {
                if let Some(typeface) = child_ns(fonts, drawing_ns, script)
                    .and_then(|node| node.attribute("typeface").map(str::trim))
                    .filter(|name| !name.is_empty())
                {
                    *family = typeface.to_owned();
                    if script == "cs" {
                        has_explicit_cs = true;
                    }
                }
            }
            if let Some(ea) = child_ns(fonts, drawing_ns, "ea")
                .and_then(|node| node.attribute("typeface").map(str::trim))
                .filter(|name| !name.is_empty())
            {
                *ea_def = Some(ea.to_owned());
            }
            for fnode in fonts.children().filter(|n| is_ns(*n, drawing_ns, "font")) {
                if let (Some(script), Some(typeface)) = (
                    fnode.attribute("script").map(str::trim).filter(|s| !s.is_empty()),
                    fnode.attribute("typeface").map(str::trim).filter(|s| !s.is_empty()),
                ) {
                    if !has_explicit_cs
                        && bidi_script
                            .as_deref()
                            .is_some_and(|want| script.eq_ignore_ascii_case(want))
                    {
                        *complex = typeface.to_owned();
                    }
                    ea_map.insert(script.to_ascii_lowercase(), typeface.to_owned());
                }
            }
        }
    }
    if let Some(cs) = desc_ns(root, drawing_ns, "clrScheme") {
        for ch in cs.children().filter(|c| c.is_element()) {
            let tag = ch.tag_name().name().to_string();
            if let Some(v) = child_ns(ch, drawing_ns, "srgbClr").and_then(|n| n.attribute("val")) {
                if !v.is_empty() {
                    theme.colors.insert(tag, format!("#{}", v.to_ascii_uppercase()));
                }
            } else if let Some(sys) = child_ns(ch, drawing_ns, "sysClr") {
                let resolved = sys
                    .attribute("lastClr")
                    .filter(|v| !v.is_empty())
                    .map(|v| format!("#{}", v.to_ascii_uppercase()))
                    .or_else(|| {
                        match sys.attribute("val").unwrap_or("") {
                            "windowText" | "captionText" | "menuText" | "btnText" | "infoText" => {
                                Some("#000000".to_string())
                            }
                            "window" | "highlightText" => Some("#FFFFFF".to_string()),
                            "grayText" => Some("#808080".to_string()),
                            "btnFace" | "menu" | "scrollBar" => Some("#F0F0F0".to_string()),
                            "highlight" => Some("#0078D7".to_string()),
                            _ => None,
                        }
                    });
                if let Some(hex) = resolved {
                    theme.colors.insert(tag, hex);
                }
            }
        }
        let dk1 = theme.colors.get("dk1").cloned().unwrap_or_else(|| "#000000".to_string());
        let lt1 = theme.colors.get("lt1").cloned().unwrap_or_else(|| "#FFFFFF".to_string());
        let dk2 = theme.colors.get("dk2").cloned().unwrap_or_else(|| "#44546A".to_string());
        let lt2 = theme.colors.get("lt2").cloned().unwrap_or_else(|| "#E7E6E6".to_string());
        theme.colors.insert("text1".to_string(), dk1);
        theme.colors.insert("background1".to_string(), lt1);
        theme.colors.insert("text2".to_string(), dk2);
        theme.colors.insert("background2".to_string(), lt2);
    }
    // ECMA-376 §17.15.1.20: apply `<w:clrSchemeMapping>` from `word/settings.xml`
    // so logical theme color references (`background1`, `text1`, `accent1`..`accent6`,
    // `hyperlink`, `followedHyperlink`) resolve through the document's active color map.
    if let Some(mapping) = settings_doc
        .as_ref()
        .and_then(|doc| child_w(doc.root_element(), "clrSchemeMapping"))
    {
        let base_slots = theme.colors.clone();
        let resolve_slot = |raw: &str| -> Option<String> {
            let key = match raw {
                "dark1" | "dk1" => "dk1",
                "light1" | "lt1" => "lt1",
                "dark2" | "dk2" => "dk2",
                "light2" | "lt2" => "lt2",
                "hyperlink" | "hlink" => "hlink",
                "followedHyperlink" | "folHlink" => "folHlink",
                other => other,
            };
            base_slots.get(key).cloned()
        };
        for (attr_name, targets) in [
            ("bg1", &["background1", "bg1"][..]),
            ("t1", &["text1", "tx1"][..]),
            ("bg2", &["background2", "bg2"][..]),
            ("t2", &["text2", "tx2"][..]),
            ("accent1", &["accent1"][..]),
            ("accent2", &["accent2"][..]),
            ("accent3", &["accent3"][..]),
            ("accent4", &["accent4"][..]),
            ("accent5", &["accent5"][..]),
            ("accent6", &["accent6"][..]),
            ("hyperlink", &["hlink", "hyperlink"][..]),
            ("followedHyperlink", &["folHlink", "followedHyperlink"][..]),
        ] {
            if let Some(hex) = attr_w(mapping, attr_name).and_then(resolve_slot) {
                for &dst in targets {
                    theme.colors.insert(dst.to_string(), hex.clone());
                }
            }
        }
    }
    theme
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ComplexScriptStyle {
    force: Option<bool>,
    pub font: Option<String>,
    pub size_pt: Option<f64>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub(crate) pre_cs_font: Option<String>,
}

/// Optional OpenType features selected by w14:ligatures. The required
/// shaping feature rlig is independent of these run properties.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Ligatures {
    pub standard: bool,
    pub contextual: bool,
    pub historical: bool,
    pub discretionary: bool,
}

impl Ligatures {
    pub(crate) fn mask(self) -> u8 {
        u8::from(self.standard)
            | (u8::from(self.contextual) << 1)
            | (u8::from(self.historical) << 2)
            | (u8::from(self.discretionary) << 3)
    }

    fn parse(value: &str) -> Option<Self> {
        // The four sets occur in schema order, in lower camel case.
        let all = value == "all";
        let mut rest = value;
        let mut take = |first: &str, next: &str| {
            let name = if rest == value { first } else { next };
            if let Some(tail) = rest.strip_prefix(name) {
                rest = tail;
                true
            } else {
                all
            }
        };
        let result = Self {
            standard: take("standard", "Standard"),
            contextual: take("contextual", "Contextual"),
            historical: take("historical", "Historical"),
            discretionary: take("discretional", "Discretional"),
        };
        (all || value == "none" || (!value.is_empty() && rest.is_empty())).then_some(result)
    }
}

#[derive(Debug, Clone)]
pub struct RPr {
    pub font: String,
    pub high_ansi_font: Option<String>,
    pub(crate) east_asia_hint: Option<bool>,
    pub size_pt: f64,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub double_underline: bool,
    pub strike: bool,
    pub double_strike: bool,
    pub caps: bool,
    pub small_caps: bool,
    pub vanish: bool,
    pub vert_align: Option<String>,
    pub color: Option<String>,
    pub highlight: Option<String>,
    pub bg: Option<String>,
    pub border: Option<ParaBorder>,
    pub tracking_pt: f64,
    /// True when `expands_japanese_grid_tracking` already doubled `tracking_pt`.
    pub grid_tracking_doubled: bool,
    pub position_pt: f64,
    pub kern_pt: f64,
    pub(crate) ligatures: Ligatures,
    pub text_scale_pct: u16,
    pub rtl: bool,
    pub complex: ComplexScriptStyle,
    pub east_asia_font: Option<String>,
    pub language: Option<String>,
    pub east_asia_language: Option<String>,
    pub bidi_language: Option<String>,
    pub emphasis_mark: Option<String>,
    pub east_asian_combine: bool,
    pub east_asian_combine_brackets: Option<String>,
    pub east_asian_vert: bool,
    pub east_asian_vert_compress: bool,
    pub east_asian_id: Option<i64>,
}

#[derive(Debug, Clone, Default)]
pub struct RPrPatch {
    pub font: Option<String>,
    pub high_ansi_font: Option<String>,
    east_asia_hint: Option<bool>,
    mixed_symbol_bullet: bool,
    pub size_pt: Option<f64>,
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub double_underline: Option<bool>,
    pub strike: Option<bool>,
    pub double_strike: Option<bool>,
    pub caps: Option<bool>,
    pub small_caps: Option<bool>,
    pub vanish: Option<bool>,
    pub vert_align: Option<Option<String>>,
    pub color: Option<Option<String>>,
    pub highlight: Option<Option<String>>,
    pub bg: Option<Option<String>>,
    pub border: Option<Option<ParaBorder>>,
    pub tracking_pt: Option<f64>,
    pub position_pt: Option<f64>,
    pub kern_pt: Option<f64>,
    ligatures: Option<Ligatures>,
    pub text_scale_pct: Option<u16>,
    pub rtl: Option<bool>,
    pub complex: ComplexScriptStyle,
    pub east_asia_font: Option<String>,
    pub language: Option<String>,
    pub east_asia_language: Option<String>,
    pub bidi_language: Option<String>,
    pub emphasis_mark: Option<Option<String>>,
    pub east_asian_combine: Option<bool>,
    pub east_asian_combine_brackets: Option<Option<String>>,
    pub east_asian_vert: Option<bool>,
    pub east_asian_vert_compress: Option<bool>,
    pub east_asian_id: Option<Option<i64>>,
}

fn resolve_david_face(font: &str) -> String {
    // David Libre derives from the David design. Use its outlines and metrics
    // in every applicable slot when only that face is in the active inventory.
    if font.eq_ignore_ascii_case("David")
        && !crate::metrics::has_exact_font(font)
        && crate::metrics::has_exact_font("David Libre")
    {
        "David Libre".to_owned()
    } else {
        font.to_owned()
    }
}

fn resolve_japanese_theme_face(font: &str, theme: &Theme) -> String {
    // In Japanese layouts, preserve the Japanese Gothic line metrics when the
    // optional Meiryo UI face is absent from the portable font inventory.
    if theme.has_settings_ea_jpan
        && font.trim().eq_ignore_ascii_case("Meiryo UI")
        && crate::metrics::is_pure_rust()
        && !crate::metrics::has_exact_font(font)
    {
        return "Yu Gothic".to_owned();
    }
    // A face omitted from fontTable can be loaded from Office's private
    // cloud cache even though Word uses its installed Japanese fallback.
    if theme.has_settings_ea_jpan
        && (font.eq_ignore_ascii_case("Yu Mincho") || font == "游明朝")
        && theme.declared_fonts.as_ref().is_some_and(|fonts| {
            !fonts.contains("yu mincho") && !fonts.contains("游明朝")
        })
        && let Some(fallback) = crate::metrics::installed_japanese_fallback()
    {
        return fallback.to_owned();
    }
    resolve_david_face(font)
}

fn resolve_east_asia_face(font: &str, is_para_style: bool, theme: &Theme) -> String {
    let trimmed = font.trim();
    // Optional UI-only Japanese font (`Meiryo UI`) declared on paragraph styles
    // resolves in Windows Word to the theme's major East Asian Gothic face
    // (`MS Gothic`) when `themeFontLang` is not `ja-*` and the theme explicitly
    // sets `<a:ea typeface="MS Gothic"/>`.
    if is_para_style && trimmed.eq_ignore_ascii_case("Meiryo UI") && !theme.has_settings_ea_jpan {
        let theme_major_is_ms_gothic = theme.major_ea_default.as_deref().is_some_and(|f| {
            matches!(f.trim(), "MS Gothic" | "\u{ff2d}\u{ff33} \u{30b4}\u{30b7}\u{30c3}\u{30af}")
        });
        if theme_major_is_ms_gothic {
            return "MS Gothic".to_owned();
        }
    }
    // Under Word 2013+ with `ja-*` `themeFontLang` and an empty East Asian font scheme
    // (`<a:ea typeface=""/>` with no `<a:font script="Jpan"/>`), paragraph styles declaring
    // the optional UI-only `Meiryo UI` face resolve East Asian runs to `Yu Gothic`.
    if is_para_style
        && trimmed.eq_ignore_ascii_case("Meiryo UI")
        && theme.has_settings_ea_jpan
        && theme.compat_mode >= 15
        && theme.has_font_scheme
        && theme.major_ea_default.is_none()
        && theme.minor_ea_default.is_none()
        && !theme.major_ea.contains_key("jpan")
        && !theme.minor_ea.contains_key("jpan")
    {
        return "Yu Gothic".to_owned();
    }
    // Keep the Korean system fallback's metrics on portable hosts. Noto
    // Sans KR draws precomposed Hangul in a 0.92em cell, versus Malgun's 1em.
    if theme.ea_script.as_deref() == Some("Hang")
        && crate::metrics::is_pure_rust()
        && trimmed.chars().any(|ch| matches!(ch, '\u{ac00}'..='\u{d7a3}'))
        && !crate::metrics::has_profile_vertical_metrics(trimmed)
        && !crate::metrics::has_exact_font(trimmed)
        && crate::metrics::has_exact_font("Noto Sans KR")
    {
        return "Malgun Gothic".to_owned();
    }
    resolve_japanese_theme_face(trimmed, theme)
}

fn is_round_bullet_at_mixed_list_start(properties: Node) -> bool {
    let Some(level) = properties.parent().filter(|level| is_w(*level, "lvl")) else {
        return false;
    };
    if attr_w(level, "ilvl") != Some("0")
        || child_w(level, "numFmt").and_then(|fmt| attr_w(fmt, "val")) != Some("bullet")
        || child_w(level, "lvlText").and_then(|text| attr_w(text, "val")) != Some("\u{f0b7}")
        || child_w(properties, "sz").is_some()
        || child_w(properties, "szCs").is_some()
    {
        return false;
    }
    level.parent().is_some_and(|list| {
        is_w(list, "abstractNum")
            && child_w(list, "multiLevelType").and_then(|kind| attr_w(kind, "val")) == Some("multilevel")
            && list.children().filter(|child| is_w(*child, "lvl")).any(|other| {
                child_w(other, "numFmt").and_then(|fmt| attr_w(fmt, "val")) == Some("decimal")
            })
    })
}

impl RPrPatch {
    pub fn from_node(node: Node, theme: &Theme) -> Self {
        let mut p = Self::default();
        let is_paragraph_mark = node.parent().is_some_and(|parent| is_w(parent, "pPr"));
        // Merge duplicate child property elements in document order (last-wins),
        // matching MS Word recovery of producer-duplicated `<w:rPr>` children.
        for rf in node.children().filter(|c| is_w(*c, "rFonts")) {
            if let Some(hint) = attr_w(rf, "hint") {
                p.east_asia_hint = Some(hint == "eastAsia");
            }
            let complex_theme = attr_w(rf, "cstheme").or_else(|| attr_w(rf, "csTheme"));
            let complex_font = match complex_theme {
                Some("majorBidi") => Some(theme.major_complex.as_str()),
                Some("minorBidi") => Some(theme.minor_complex.as_str()),
                // The theme attribute selects a font scheme family even when
                // the run is using a different script slot for formatting.
                Some("majorAscii" | "majorHAnsi") if theme.has_font_scheme => {
                    Some(theme.major_latin.as_str())
                }
                Some("minorAscii" | "minorHAnsi") if theme.has_font_scheme => {
                    Some(theme.minor_latin.as_str())
                }
                Some(reference @ ("majorEastAsia" | "minorEastAsia")) => {
                    theme.resolve_east_asia(reference)
                }
                _ => None,
            }
            .or_else(|| attr_w(rf, "cs").filter(|s| !s.is_empty()))
            .map(resolve_david_face);
            if complex_font.is_some() {
                p.complex.font = complex_font;
            }
            let in_doc_defaults = node.parent().is_some_and(|parent| is_w(parent, "rPrDefault"));
            let is_para_style = node.parent().is_some_and(|parent| {
                is_w(parent, "style") && attr_w(parent, "type") == Some("paragraph")
            });
            let explicit_east_asia = attr_w(rf, "eastAsia").filter(|s| !s.is_empty());
            let east_asia_font = attr_w(rf, "eastAsiaTheme")
                .filter(|tr| {
                    let low = tr.to_ascii_lowercase();
                    low.contains("major")
                        || (low.contains("eastasia") && (!in_doc_defaults || explicit_east_asia.is_some()))
                })
                .and_then(|tr| theme.resolve_east_asia(tr))
                .or(explicit_east_asia)
                .map(|face| resolve_east_asia_face(face, is_para_style, theme));
            if east_asia_font.is_some() {
                p.east_asia_font = east_asia_font;
            }
            let resolve_latin_theme = |reference: &str| {
                let latin = if reference.to_ascii_lowercase().contains("major") {
                    theme.major_latin.as_str()
                } else {
                    theme.minor_latin.as_str()
                };
                match reference {
                    // A list label inherits the paragraph mark's font. Its
                    // line metrics follow the mark's authored theme reference.
                    "majorEastAsia" | "minorEastAsia" if is_paragraph_mark => {
                        theme.resolve_east_asia(reference).unwrap_or(latin)
                    }
                    _ => latin,
                }
            };
            let no_font_table = theme.declared_fonts.is_none();
            let ascii_direct = attr_w(rf, "ascii")
                .filter(|s| !s.is_empty())
                .map(|raw| {
                    if no_font_table
                        && raw.contains(',')
                        && (raw.trim_start().starts_with('"') || raw.trim_start().starts_with('\''))
                    {
                        "Cambria"
                    } else {
                        raw
                    }
                });
            let hansi_direct = attr_w(rf, "hAnsi")
                .filter(|s| !s.is_empty())
                .map(|raw| {
                    if no_font_table
                        && raw.contains(',')
                        && (raw.trim_start().starts_with('"') || raw.trim_start().starts_with('\''))
                    {
                        "Cambria"
                    } else {
                        raw
                    }
                });
            let ascii_theme = attr_w(rf, "asciiTheme").map(resolve_latin_theme);
            let hansi_theme = attr_w(rf, "hAnsiTheme").map(resolve_latin_theme);
            // Resolve the two Latin slots separately at every cascade level.
            // A high ANSI override alone must not replace inherited ASCII.
            let high_ansi = if theme.has_font_scheme {
                hansi_theme.or(hansi_direct)
            } else {
                hansi_direct.or(hansi_theme)
            };
            if let Some(face) = high_ansi {
                p.high_ansi_font = Some(resolve_japanese_theme_face(face, theme));
            }
            if high_ansi.is_some() && ascii_direct.or(ascii_theme).is_none() {
                continue;
            }
            let explicit_latin = ascii_direct;
            let theme_ref = attr_w(rf, "asciiTheme");
            // ECMA-376 Part 1 §17.3.2.26: `asciiTheme` overrides `ascii` and
            // `hAnsiTheme` overrides `hAnsi` when a theme fontScheme is loaded.
            let latin = if theme.has_font_scheme && explicit_latin.is_some() {
                ascii_theme.or(ascii_direct)
            } else {
                explicit_latin
            };
            // ECMA-376 Part 1 §17.3.2.26: when a style, numbering level, paragraph mark,
            // or run sets only non-Latin font slots (e.g. `w:cs` alone or `w:eastAsia`+`w:cs`)
            // without setting `ascii`/`hAnsi` or Latin theme refs, the Western Latin
            // font inherits from its parent style / `docDefaults` instead of being
            // overwritten by the Complex Script face.
            let direct_run_or_para = node.parent().is_some_and(|parent| {
                is_w(parent, "r")
                    || (is_w(parent, "pPr")
                        && parent.parent().is_some_and(|paragraph| is_w(paragraph, "p")))
            });
            let inherit_latin = theme_ref.is_none()
                && (direct_run_or_para
                    || node.parent().is_some_and(|parent| {
                        is_w(parent, "lvl")
                            || (is_w(parent, "style")
                                && matches!(attr_w(parent, "type"), Some("paragraph" | "character")))
                    }));
            let cs = attr_w(rf, "cs").filter(|_| !inherit_latin);
            let latin_theme = ascii_theme;
            // When the default paragraph style pairs a minor Latin theme slot with matching
            // explicit `eastAsia` and `cs` faces (common in WPS/legacy Cyrillic templates),
            // preserve the explicit `cs` face as the paragraph fallback so bare space runs
            // with `w:hint="default"` do not inflate line height via a taller theme sans face.
            let default_minor_ea_cs_override = node.parent().is_some_and(|parent| {
                is_w(parent, "style")
                    && attr_w(parent, "type") == Some("paragraph")
                    && attr_w(parent, "default")
                        .is_some_and(|v| matches!(v, "1" | "true" | "on"))
            }) && theme_ref.is_some_and(|tr| !tr.to_ascii_lowercase().contains("major"))
                && p.east_asia_font
                    .as_deref()
                    .is_some_and(|ea| cs.is_some_and(|c| ea.eq_ignore_ascii_case(c)));
            let font = latin
                .or_else(|| {
                    latin_theme.filter(|name| {
                        (theme.has_font_scheme && !default_minor_ea_cs_override)
                            || crate::metrics::prefers_latin_theme_over_cs(name, cs)
                    })
                })
                .or(cs)
                .or(latin_theme)
                .map(|face| resolve_japanese_theme_face(face, theme));
            if let Some(f) = font {
                if !f.is_empty() {
                    p.font = Some(f);
                }
            }
        }
        if let Some(sz) = last_child_w(node, "sz") {
            if let Some(v) = int_attr(Some(sz), "val") {
                if v >= 0 {
                    p.size_pt = Some(if v == 0 { 0.5 } else { v as f64 / 2.0 });
                }
            }
        }
        for lang in node.children().filter(|c| is_w(*c, "lang")) {
            if let Some(ea) = attr_w(lang, "eastAsia") {
                p.east_asia_language = Some(ea.to_owned());
            }
            if let Some(val) = attr_w(lang, "val") {
                p.language = Some(val.to_owned());
            }
            if let Some(bidi) = attr_w(lang, "bidi") {
                p.bidi_language = Some(bidi.to_owned());
            }
        }
        p.rtl = last_child_w(node, "rtl").map(|n| onoff(Some(n), false));
        p.complex.force = last_child_w(node, "cs").map(|n| onoff(Some(n), false));
        p.complex.size_pt = int_attr(last_child_w(node, "szCs"), "val")
            .filter(|v| *v >= 0)
            .map(|v| (v as f64 / 2.0).max(0.5));
        p.complex.bold = last_child_w(node, "bCs").map(|n| onoff(Some(n), false));
        p.complex.italic = last_child_w(node, "iCs").map(|n| onoff(Some(n), false));
        if let Some(b) = last_child_w(node, "b") {
            p.bold = Some(onoff(Some(b), false));
        }
        if let Some(it) = last_child_w(node, "i") {
            p.italic = Some(onoff(Some(it), false));
        }
        // Word inherits the underline style when w:u has no w:val.
        if let Some(u_val) = last_child_w(node, "u").and_then(|u| attr_w(u, "val")) {
            let lower = u_val.to_ascii_lowercase();
            let active = !matches!(lower.as_str(), "none" | "0" | "false");
            p.underline = Some(active);
            p.double_underline = Some(active && lower == "double");
        }
        if let Some(st) = last_child_w(node, "strike") {
            p.strike = Some(onoff(Some(st), false));
        }
        if let Some(ds) = last_child_w(node, "dstrike") {
            p.double_strike = Some(onoff(Some(ds), false));
        }
        if let Some(c) = last_child_w(node, "caps") {
            p.caps = Some(onoff(Some(c), false));
        }
        if let Some(sc) = last_child_w(node, "smallCaps") {
            p.small_caps = Some(onoff(Some(sc), false));
        }
        if let Some(v) = last_child_w(node, "vanish") {
            p.vanish = Some(onoff(Some(v), false));
        }
        if let Some(va) = last_child_w(node, "vertAlign") {
            p.vert_align = Some(attr_w(va, "val").map(|s| s.to_string()));
        }
        for clr in node.children().filter(|c| is_w(*c, "color")) {
            let val = attr_w(clr, "val");
            let c = resolve_theme_color(clr, &theme.colors, ["themeColor", "themeTint", "themeShade"])
                .or_else(|| parse_color(val, Some(&theme.colors)));
            if let Some(hex) = c {
                p.color = Some(Some(hex));
            } else if val.unwrap_or("").eq_ignore_ascii_case("auto") {
                p.color = Some(None);
            }
        }
        if let Some(hl) = last_child_w(node, "highlight") {
            let hv = attr_w(hl, "val").unwrap_or("").to_ascii_lowercase();
            let mapped = match hv.as_str() {
                "yellow" => Some("#FFFF00"),
                "green" => Some("#00FF00"),
                "cyan" => Some("#00FFFF"),
                "magenta" => Some("#FF00FF"),
                "blue" => Some("#0000FF"),
                "red" => Some("#FF0000"),
                "darkblue" => Some("#000080"),
                "darkcyan" => Some("#008080"),
                "darkgreen" => Some("#008000"),
                "darkmagenta" => Some("#800080"),
                "darkred" => Some("#800000"),
                "darkyellow" => Some("#808000"),
                "darkgray" => Some("#808080"),
                "lightgray" => Some("#C0C0C0"),
                "black" => Some("#000000"),
                "white" => Some("#FFFFFF"),
                _ => None,
            };
            p.highlight = Some(mapped.map(|s| s.to_string()));
        }
        for shd in node.children().filter(|c| is_w(*c, "shd")) {
            if let Some(fill) = shading_fill(shd, &theme.colors) {
                p.bg = Some(Some(fill));
            } else if shading_clears_background(shd, &theme.colors) {
                p.bg = Some(None);
            }
        }
        if let Some(bdr) = last_child_w(node, "bdr") {
            let bval = attr_w(bdr, "val").unwrap_or("none").to_ascii_lowercase();
            if matches!(bval.as_str(), "none" | "nil") {
                p.border = Some(None);
            } else {
                let sz = (int_attr(Some(bdr), "sz").unwrap_or(4) as f64) / 8.0;
                let clr = border_color(bdr, &theme.colors);
                let sp = int_attr(Some(bdr), "space").unwrap_or(0).max(0) as f64;
                p.border = Some(Some(ParaBorder {
                    style: bval,
                    pt: sz.clamp(0.25, 6.0),
                    color: clr,
                    space_pt: sp,
                }));
            }
        }
        if let Some(sp) = last_child_w(node, "spacing") {
            if let Some(sv) = int_attr(Some(sp), "val") {
                p.tracking_pt = Some(sv as f64 / 20.0);
            }
        }
        if let Some(pos) = last_child_w(node, "position") {
            if let Some(pv) = int_attr(Some(pos), "val") {
                p.position_pt = Some(pv as f64 / 2.0);
            }
        }
        const W14: &str = "http://schemas.microsoft.com/office/word/2010/wordml";
        p.ligatures = node.children().filter(|c| is_ns(*c, W14, "ligatures"))
            .filter_map(|c| c.attribute((W14, "val")).and_then(Ligatures::parse))
            .next_back();
        if let Some(tf) = node.children().filter(|c| is_ns(*c, W14, "textFill")).next_back() {
            if let Some(hex) = parse_w14_text_fill_color(tf, &theme.colors) {
                p.color = Some(Some(hex));
            }
        }
        if let Some(krn) = last_child_w(node, "kern") {
            if let Some(kv) = int_attr(Some(krn), "val") {
                p.kern_pt = Some(kv as f64 / 2.0);
            }
        }
        if let Some(w_el) = last_child_w(node, "w") {
            if let Some(wv) = int_attr(Some(w_el), "val") {
                if (10..=600).contains(&wv) {
                    p.text_scale_pct = Some(wv as u16);
                }
            }
        }
        if let Some(em_el) = last_child_w(node, "em") {
            let val = attr_w(em_el, "val").unwrap_or("none").trim().to_ascii_lowercase();
            if val.is_empty() || val == "none" {
                p.emphasis_mark = Some(None);
            } else {
                p.emphasis_mark = Some(Some(val));
            }
        }
        if let Some(eal) = last_child_w(node, "eastAsianLayout") {
            if let Some(c_val) = attr_w(eal, "combine") {
                let on = !matches!(c_val.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off");
                p.east_asian_combine = Some(on);
            }
            if let Some(br) = attr_w(eal, "combineBrackets") {
                let low = br.trim().to_ascii_lowercase();
                if low.is_empty() || low == "none" {
                    p.east_asian_combine_brackets = Some(None);
                } else {
                    p.east_asian_combine_brackets = Some(Some(low));
                }
            }
            if let Some(v_val) = attr_w(eal, "vert") {
                let on = !matches!(v_val.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off");
                p.east_asian_vert = Some(on);
            }
            if let Some(vc_val) = attr_w(eal, "vertCompress") {
                let on = !matches!(vc_val.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off");
                p.east_asian_vert_compress = Some(on);
            }
            if let Some(id_v) = int_attr(Some(eal), "id") {
                p.east_asian_id = Some(Some(id_v));
            }
        }
        p.mixed_symbol_bullet = p.font.as_deref()
            .is_some_and(|font| font.eq_ignore_ascii_case("Symbol"))
            && is_round_bullet_at_mixed_list_start(node);
        p
    }

    pub fn apply(&self, base: &mut RPr) {
        if self.mixed_symbol_bullet && base.font.eq_ignore_ascii_case("Corbel") {
            // The round Symbol glyph has no Unicode entry in the legacy cmap.
            // Use the Calibri metric family for the unscaled marker in a Corbel
            // list. Carlito provides the Unicode outline in the Open profiles.
            base.font = "Calibri".into();
            if self.bold.is_none() {
                base.bold = false;
            }
        } else if let Some(ref f) = self.font {
            base.font.clone_from(f);
        }
        if let Some(face) = &self.high_ansi_font {
            base.high_ansi_font = Some(face.clone());
        }
        if let Some(hint) = self.east_asia_hint {
            base.east_asia_hint = Some(hint);
        }
        if let Some(sz) = self.size_pt {
            base.size_pt = sz;
        }
        if let Some(v) = self.bold {
            base.bold = v;
        }
        if let Some(v) = self.italic {
            base.italic = v;
        }
        if let Some(v) = self.underline {
            base.underline = v;
        }
        if let Some(v) = self.double_underline {
            base.double_underline = v;
        }
        if let Some(v) = self.strike {
            base.strike = v;
        }
        if let Some(v) = self.double_strike {
            base.double_strike = v;
        }
        if let Some(v) = self.caps {
            base.caps = v;
        }
        if let Some(v) = self.small_caps {
            base.small_caps = v;
        }
        if let Some(v) = self.vanish {
            base.vanish = v;
        }
        if let Some(ref v) = self.vert_align {
            base.vert_align = v.clone();
        }
        if let Some(ref v) = self.color {
            base.color = v.clone();
        }
        if let Some(ref v) = self.highlight {
            base.highlight = v.clone();
        }
        if let Some(ref v) = self.bg {
            base.bg = v.clone();
        }
        if let Some(ref v) = self.border {
            base.border = v.clone();
        }
        if let Some(v) = self.tracking_pt {
            base.tracking_pt = v;
        }
        if let Some(v) = self.position_pt {
            base.position_pt = v;
        }
        if let Some(v) = self.ligatures {
            base.ligatures = v;
        }
        if let Some(v) = self.kern_pt {
            base.kern_pt = v;
        }
        if let Some(v) = self.text_scale_pct {
            base.text_scale_pct = v;
        }
        if let Some(v) = self.rtl {
            base.rtl = v;
        }
        if self.complex.force.is_some() {
            base.complex.force = self.complex.force;
        }
        if let Some(ref f) = self.complex.font {
            base.complex.font = Some(f.clone());
        }
        if self.complex.size_pt.is_some() {
            base.complex.size_pt = self.complex.size_pt;
        }
        if self.complex.bold.is_some() {
            base.complex.bold = self.complex.bold;
        }
        if self.complex.italic.is_some() {
            base.complex.italic = self.complex.italic;
        }
        if let Some(ref lang) = self.east_asia_language {
            base.east_asia_language = Some(lang.clone());
        }
        if let Some(ref language) = self.language {
            base.language = Some(language.clone());
        }
        if let Some(ref bidi_lang) = self.bidi_language {
            base.bidi_language = Some(bidi_lang.clone());
        }
        if let Some(ref f) = self.east_asia_font {
            base.east_asia_font = Some(f.clone());
        }
        if let Some(ref em) = self.emphasis_mark {
            base.emphasis_mark = em.clone();
        }
        if let Some(v) = self.east_asian_combine {
            base.east_asian_combine = v;
        }
        if let Some(ref br) = self.east_asian_combine_brackets {
            base.east_asian_combine_brackets = br.clone();
        }
        if let Some(v) = self.east_asian_vert {
            base.east_asian_vert = v;
        }
        if let Some(v) = self.east_asian_vert_compress {
            base.east_asian_vert_compress = v;
        }
        if let Some(id) = self.east_asian_id {
            base.east_asian_id = id;
        }
    }
}

impl RPr {
    // Resolved ASCII/East Asian/complex font metadata is needed for nested
    // properties, but it must not split a run with identical visible formatting.
    pub fn same_rendering(&self, other: &Self) -> bool {
        self.rtl == other.rtl
            && self.font == other.font
            && self.size_pt == other.size_pt
            && self.bold == other.bold
            && self.italic == other.italic
            && self.underline == other.underline
            && self.double_underline == other.double_underline
            && self.strike == other.strike
            && self.double_strike == other.double_strike
            && self.caps == other.caps
            && self.small_caps == other.small_caps
            && self.vanish == other.vanish
            && self.vert_align == other.vert_align
            && self.color == other.color
            && self.highlight == other.highlight
            && self.bg == other.bg
            && self.border == other.border
            && self.tracking_pt == other.tracking_pt
            && self.position_pt == other.position_pt
            && self.kern_pt == other.kern_pt
            && self.ligatures == other.ligatures
            && self.text_scale_pct == other.text_scale_pct
            && self.emphasis_mark == other.emphasis_mark
            && self.east_asian_combine == other.east_asian_combine
            && self.east_asian_combine_brackets == other.east_asian_combine_brackets
            && self.east_asian_vert == other.east_asian_vert
            && self.east_asian_vert_compress == other.east_asian_vert_compress
            && self.east_asian_id == other.east_asian_id
    }

    /// An explicit hint overrides the language for ambiguous punctuation.
    pub(crate) fn east_asian_symbol_context(&self) -> bool {
        self.east_asia_hint.unwrap_or_else(|| {
            self.east_asia_language.as_deref().is_some_and(|tag|
                matches!(tag.split('-').next(), Some("ja" | "zh" | "ko")))
        })
    }

    pub(crate) fn latin_high_ansi(&self) -> Option<&str> {
        if self.rtl || self.complex.force == Some(true) {
            return None;
        }
        self.high_ansi_font.as_deref()
    }

    // List markers are ambiguous symbols. Test coverage in the slot that
    // would actually supply the glyph, before measuring the line.
    pub(crate) fn marker_face(&self) -> &str {
        if self.east_asian_symbol_context() {
            &self.font
        } else {
            self.latin_high_ansi().unwrap_or(&self.font)
        }
    }

    pub(crate) fn apply_embedded_marker_fallback(&mut self, text: &str) -> bool {
        if self.rtl
            || self.complex.force == Some(true)
            || !crate::metrics::has_active_embedded_fonts()
        {
            return false;
        }
        let mut chars = text.chars().filter(|ch| !ch.is_whitespace());
        if let (Some(ch), None) = (chars.next(), chars.next())
            && let Some(family) = crate::metrics::embedded_marker_fallback(
                self.marker_face(),
                self.bold,
                self.italic,
                ch,
            )
        {
            self.font = family.to_owned();
            self.high_ansi_font = None;
            return true;
        }
        false
    }

    fn apply_complex_script_style(&mut self, declared_fonts: Option<&HashSet<String>>) {
        self.complex.pre_cs_font = Some(self.font.clone());
        if let Some(ref font) = self.complex.font {
            // If the exporter omitted a missing complex face from its font
            // table, use the run's native ordinary face when one is available.
            // Open font substitutes do not necessarily cover the same scripts.
            let keep_ordinary_face = declared_fonts.is_some_and(|fonts| {
                !fonts.contains(&font.to_ascii_lowercase())
                    && !crate::metrics::has_exact_font(font)
                    && crate::metrics::has_exact_font(&crate::metrics::canonical_ms_family(Some(&self.font)))
            });
            if !keep_ordinary_face {
                self.font = font.clone();
            }
        }
        // ECMA-376 §17.3.2.39: complex-script runs default to 10pt when no w:szCs
        // is set anywhere in the style hierarchy, rather than inheriting Latin w:sz.
        self.size_pt = self.complex.size_pt.unwrap_or(10.0);
        self.bold = self.complex.bold.unwrap_or(false);
        self.italic = self.complex.italic.unwrap_or(false);
    }
}

#[derive(Debug, Clone)]
pub struct TabStop {
    pub pos_pt: f64,
    pub val: String,
    pub leader: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParaBorder {
    pub style: String,
    pub pt: f64,
    pub color: String,
    pub space_pt: f64,
}

#[derive(Debug, Clone, Copy)]
struct LineUnitSpacing {
    hundredths: i64,
    has_twip_fallback: bool,
}

#[derive(Debug, Clone)]
pub struct PPr {
    pub style_id: Option<String>,
    pub align: String,
    pub bidi: bool,
    pub space_before_pt: f64,
    pub space_after_pt: f64,
    pub(crate) inline_rule_descent_pad_pt: f64,
    pub before_auto: bool,
    pub after_auto: bool,
    pub line_val: Option<f64>,
    pub line_rule: Option<String>,
    pub ind_left_pt: f64,
    pub ind_right_pt: f64,
    pub ind_first_pt: f64,
    pub ind_hanging_pt: f64,
    ind_left_raw_pt: Option<f64>,
    ind_hanging_raw_pt: Option<f64>,
    pub(crate) ind_left_chars: Option<i64>,
    pub(crate) ind_right_chars: Option<i64>,
    pub(crate) ind_first_chars: Option<i64>,
    pub(crate) ind_hanging_chars: Option<i64>,
    space_before_lines: Option<LineUnitSpacing>,
    space_after_lines: Option<LineUnitSpacing>,
    pub style_ind_left: bool,
    pub style_ind_right: bool,
    pub style_ind_fh: bool,
    pub(crate) list_style_ind_fh: bool,
    pub keep_next: bool,
    pub keep_lines: bool,
    pub page_break_before: bool,
    pub widow_control: bool,
    pub(crate) explicit_widow_control: bool,
    pub suppress_line_numbers: bool,
    pub frame: Option<FrameProps>,
    pub contextual_spacing: bool,
    pub suppress_hyphens: bool,
    pub snap_to_grid: bool,
    pub adjust_right_ind: Option<bool>,
    pub auto_space_de: bool,
    pub auto_space_dn: bool,
    pub word_wrap: bool,
    pub overflow_punct: bool,
    pub kinsoku: bool,
    pub top_line_punct: bool,
    pub text_alignment: Option<String>,
    pub outline_lvl: Option<i64>,
    pub tabs: HashMap<i64, TabStop>,
    pub cleared_tabs: HashSet<i64>,
    pub bg: Option<String>,
    pub borders: HashMap<String, ParaBorder>,
    pub num_id: Option<i64>,
    pub num_ilvl: i64,
    pub rpr: RPr,
    pub p_mark_rpr: Option<RPr>,
}

fn only_body_drawing<'a, 'input>(paragraph: Node<'a, 'input>) -> Option<(Node<'a, 'input>, Node<'a, 'input>)> {
    let mut drawings = paragraph.descendants().filter(|n| is_w(*n, "drawing") && in_selected_alternate_content(*n));
    let drawing = drawings.next()?;
    if drawings.next().is_some() || paragraph.descendants().any(|n| {
        ((is_w(n, "t") && n.text().is_some_and(|text| !text.trim().is_empty()))
            || ["pict", "object", "tab", "br", "cr", "sym", "fldChar", "fldSimple", "instrText"]
                .iter().any(|name| is_w(n, name))
            || is_ns(n, M_NS, "oMath"))
            && in_selected_alternate_content(n)
    }) {
        return None;
    }
    let frame = child_ns(drawing, WP_NS, "inline").or_else(|| child_ns(drawing, WP_NS, "anchor"))?;
    let shape = desc_ns(frame, WPS_NS, "spPr")?;
    Some((frame, shape))
}

fn emu_attribute(node: Node, name: &str) -> Option<f64> {
    Some(node.attribute(name)?.parse::<u64>().ok()? as f64 / 12_700.0)
}

fn wrapped_rule_bottom(frame: Node, shape: Node, width: f64, height: f64) -> Option<f64> {
    let wrap = child_ns(frame, WP_NS, "wrapTopAndBottom")?;
    if width > height || height <= 0.0 || matches!(frame.attribute("behindDoc"), Some("1" | "true")) {
        return None;
    }
    let offset = child_ns(frame, WP_NS, "positionV")
        .filter(|pos| pos.attribute("relativeFrom") == Some("paragraph"))
        .and_then(|pos| child_ns(pos, WP_NS, "posOffset"))?
        .text()?.trim().parse::<i64>().ok()? as f64 / 12_700.0;
    if offset <= 0.0 {
        return None;
    }
    let shape_extent = child_ns(child_ns(shape, A_NS, "xfrm")?, A_NS, "ext")?;
    if emu_attribute(shape_extent, "cx")? <= emu_attribute(shape_extent, "cy")? {
        return None;
    }
    let paths = child_ns(child_ns(shape, A_NS, "custGeom")?, A_NS, "pathLst")?;
    let mut paths = paths.children().filter(Node::is_element);
    let mut commands = paths.next()?.children().filter(Node::is_element);
    let start = commands.next().filter(|n| is_ns(*n, A_NS, "moveTo"))?;
    let end = commands.next().filter(|n| is_ns(*n, A_NS, "lnTo"))?;
    let start_y = child_ns(start, A_NS, "pt")?.attribute("y")?;
    let end_y = child_ns(end, A_NS, "pt")?.attribute("y")?;
    if paths.next().is_some() || commands.next().is_some() || start_y != end_y {
        return None;
    }
    let distance = emu_attribute(wrap, "distB").or_else(|| emu_attribute(frame, "distB")).unwrap_or(0.0);
    let effect = child_ns(frame, WP_NS, "effectExtent")
        .and_then(|node| emu_attribute(node, "b")).unwrap_or(0.0);
    Some(offset + height + effect + distance)
}

impl PPr {
    fn apply_rule_line_spacing(&mut self, paragraph: Node) {
        if self.num_id.is_some()
            || self.line_rule.as_deref().is_some_and(|rule| rule != "auto")
            || !paragraph.parent().is_some_and(|parent| is_w(parent, "body"))
        {
            return;
        }
        let Some((frame, shape)) = only_body_drawing(paragraph) else {
            return;
        };
        let Some(extent) = child_ns(frame, WP_NS, "extent") else {
            return;
        };
        let (Some(width), Some(height)) = (emu_attribute(extent, "cx"), emu_attribute(extent, "cy")) else {
            return;
        };
        let mark = self.p_mark_rpr.as_ref().unwrap_or(&self.rpr);
        if is_ns(frame, WP_NS, "anchor") {
            // Some producers put a ruled separator in a small drawing wrapper.
            // The wrapped area extends through the lower edge of the drawing.
            // The paragraph mark still occupies one line below that exclusion.
            let Some(bottom) = wrapped_rule_bottom(frame, shape, width, height) else {
                return;
            };
            let (_, pitch) = crate::metrics::compute_typst_leading(
                Some(&mark.font), mark.size_pt, self.line_val, self.line_rule.as_deref(),
                mark.bold, mark.italic,
            );
            if bottom > pitch {
                self.line_rule = Some("exact".into());
                self.line_val = Some((bottom + pitch) * 20.0);
            }
        } else if let Some(stroke) = child_ns(shape, A_NS, "ln")
            .filter(|line| child_ns(*line, A_NS, "solidFill").is_some())
            .and_then(|line| emu_attribute(line, "w"))
            && height < stroke && stroke <= 2.0 && width > stroke
            && child_ns(shape, A_NS, "noFill").is_some()
            && matches!(
                (child_ns(shape, A_NS, "prstGeom").and_then(|geom| geom.attribute("prst")), height),
                (Some("rect"), _) | (Some("line"), 0.0)
            )
        {
            // An inline rule thinner than its stroke supplies no descent for
            // the paragraph mark. Reserve the mark's depth below the rule.
            let metrics = crate::metrics::get_font_metrics(Some(&mark.font), mark.bold, mark.italic);
            let pad = (metrics.win_descent_ratio * mark.size_pt - height).max(0.0);
            self.space_after_pt += pad;
            self.inline_rule_descent_pad_pt += pad;
        }
    }
    pub(crate) fn resolve_line_unit_spacing(&mut self, line_pt: f64, section_grid: bool) {
        // Without a line grid, Word can serialize the measured gap alongside
        // its line-unit setting. Use that twip fallback when both are present.
        if let Some(lines) = self.space_before_lines.filter(|spacing| {
            !self.before_auto && (section_grid || !spacing.has_twip_fallback)
        }) {
            self.space_before_pt = lines.hundredths as f64 * line_pt / 100.0;
        }
        if let Some(lines) = self.space_after_lines.filter(|spacing| {
            !self.after_auto && (section_grid || !spacing.has_twip_fallback)
        }) {
            self.space_after_pt = lines.hundredths as f64 * line_pt / 100.0;
        }
    }

    fn resolve_character_unit_indents(&mut self, char_pt: f64) {
        if let Some(chars) = self.ind_left_chars.filter(|chars| *chars != 0) {
            self.ind_left_pt = chars as f64 * char_pt / 100.0;
        }
        if let Some(chars) = self.ind_right_chars.filter(|chars| *chars != 0) {
            self.ind_right_pt = chars as f64 * char_pt / 100.0;
        }
        if let Some(chars) = self.ind_hanging_chars.filter(|chars| *chars != 0) {
            self.ind_hanging_pt = chars as f64 * char_pt / 100.0;
            self.ind_first_pt = 0.0;
        } else if let Some(chars) = self.ind_first_chars.filter(|chars| *chars != 0) {
            let first_pt = chars as f64 * char_pt / 100.0;
            let distance_twips = ((first_pt - self.ind_first_pt) * 20.0).round().abs();
            // Cached twips also preserve small adjustments made by Word's
            // formatter when writing character units and twips together.
            if self.ind_first_pt == 0.0 || distance_twips > 3.0 {
                self.ind_first_pt = first_pt;
            }
            self.ind_hanging_pt = 0.0;
        }
    }

    /// ECMA-376 §17.6.5 + §17.3.1.12: under a document grid (`w:docGrid`),
    /// `leftChars`/`rightChars` (`startChars`/`endChars`) resolve against the
    /// document character grid pitch (`Normal.size + charSpace`) rather than the
    /// paragraph mark's local font size. When paired with a hanging indent where
    /// Word serialized `leftChars` as the first-line offset (`left - hanging`),
    /// preserve the continuation indent (`leftChars + hanging`).
    pub(crate) fn resolve_grid_character_indents(&mut self, grid_char_pt: f64) {
        if let Some(chars) = self.ind_hanging_chars.filter(|chars| *chars > 0) {
            let hang_grid_pt = chars as f64 * grid_char_pt / 100.0;
            if let Some(raw_hang) = self.ind_hanging_raw_pt
                && (raw_hang - hang_grid_pt).abs() <= 0.6
            {
                self.ind_hanging_pt = raw_hang;
            }
        }
        if let Some(chars) = self.ind_left_chars.filter(|chars| *chars != 0) {
            let chars_pt = chars as f64 * grid_char_pt / 100.0;
            let eff_raw_left = self.ind_left_raw_pt.unwrap_or(0.0);
            if self.ind_hanging_pt > 0.0
                && ((eff_raw_left - self.ind_hanging_pt) - chars_pt).abs() <= 0.6
            {
                self.ind_left_pt = chars_pt + self.ind_hanging_pt;
            } else if self.ind_hanging_pt > 0.0
                && self.ind_left_raw_pt.is_none()
                && self.ind_hanging_chars.is_some_and(|hc| hc > 0 && chars == -hc)
            {
                self.ind_left_pt = 0.0;
            } else {
                self.ind_left_pt = chars_pt;
            }
        }
        if let Some(chars) = self.ind_right_chars.filter(|chars| *chars != 0) {
            self.ind_right_pt = chars as f64 * grid_char_pt / 100.0;
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FrameProps {
    pub vertical_anchor: Option<String>,
    pub wrap: Option<String>,
}

impl FrameProps {
    pub fn wraps_at_text(&self) -> bool {
        self.vertical_anchor.as_deref() == Some("text")
            && matches!(self.wrap.as_deref(), Some("around" | "auto" | "tight" | "through"))
    }
}

#[derive(Debug, Clone, Default)]
pub struct PPrPatch {
    pub align: Option<String>,
    pub bidi: Option<bool>,
    pub before_auto: Option<bool>,
    pub space_before_pt: Option<f64>,
    pub after_auto: Option<bool>,
    pub space_after_pt: Option<f64>,
    pub line_val: Option<f64>,
    pub line_rule: Option<String>,
    pub ind_left_pt: Option<f64>,
    pub ind_right_pt: Option<f64>,
    pub ind_first_pt: Option<f64>,
    pub ind_hanging_pt: Option<f64>,
    ind_left_chars: Option<i64>,
    ind_right_chars: Option<i64>,
    ind_first_chars: Option<i64>,
    ind_hanging_chars: Option<i64>,
    space_before_lines: Option<LineUnitSpacing>,
    space_after_lines: Option<LineUnitSpacing>,
    pub keep_next: Option<bool>,
    pub keep_lines: Option<bool>,
    pub page_break_before: Option<bool>,
    pub widow_control: Option<bool>,
    pub suppress_line_numbers: Option<bool>,
    pub frame: Option<FrameProps>,
    pub contextual_spacing: Option<bool>,
    pub suppress_hyphens: Option<bool>,
    pub snap_to_grid: Option<bool>,
    pub adjust_right_ind: Option<bool>,
    pub auto_space_de: Option<bool>,
    pub auto_space_dn: Option<bool>,
    pub word_wrap: Option<bool>,
    pub overflow_punct: Option<bool>,
    pub kinsoku: Option<bool>,
    pub top_line_punct: Option<bool>,
    pub text_alignment: Option<String>,
    pub outline_lvl: Option<i64>,
    pub tab_ops: Vec<(i64, Option<TabStop>)>,
    pub bg: Option<Option<String>>,
    pub border_ops: Vec<(String, Option<ParaBorder>)>,
    pub num_id: Option<i64>,
    pub num_ilvl: Option<i64>,
    pub mark_rpr_patch: Option<RPrPatch>,
}

impl PPrPatch {
    pub fn from_node(node: Node, theme: &Theme) -> Self {
        let mut p = Self::default();
        // Process duplicate child elements in document order (last-wins) so
        // producer-duplicated `<w:jc>`, `<w:spacing>`, `<w:ind>`, `<w:rPr>` match MS Word.
        for jc in node.children().filter(|c| is_w(*c, "jc")) {
            if let Some(v) = attr_w(jc, "val") {
                match v.to_ascii_lowercase().as_str() {
                    "left" | "right" | "start" | "end" => {
                        p.align = Some(v.to_ascii_lowercase());
                    }
                    "center" => p.align = Some("center".to_string()),
                    "distribute" => p.align = Some("distribute".to_string()),
                    "thaidistribute" => p.align = Some("thaiDistribute".to_string()),
                    // Kashida levels request full justification. Keep the
                    // paragraph justified when shaping lacks elongation.
                    "both" | "lowkashida" | "mediumkashida" | "highkashida" => {
                        p.align = Some("both".to_string());
                    }
                    _ => {}
                }
            }
        }
        p.bidi = last_child_w(node, "bidi").map(|n| onoff(Some(n), false));
        p.suppress_line_numbers = last_child_w(node, "suppressLineNumbers").map(|n| onoff(Some(n), false));
        for frame in node.children().filter(|c| is_w(*c, "framePr")) {
            let entry = p.frame.get_or_insert_with(FrameProps::default);
            if let Some(va) = attr_w(frame, "vAnchor") {
                entry.vertical_anchor = Some(va.to_owned());
            }
            if let Some(wr) = attr_w(frame, "wrap") {
                entry.wrap = Some(wr.to_owned());
            }
        }
        for sp in node.children().filter(|c| is_w(*c, "spacing")) {
            if let Some(ba) = attr_w(sp, "beforeAutospacing") {
                p.before_auto = Some(matches!(
                    ba.to_ascii_lowercase().as_str(),
                    "1" | "true" | "on"
                ));
            }
            if attr_w(sp, "before").is_some() {
                p.space_before_pt = Some(int_attr(Some(sp), "before").unwrap_or(0) as f64 / 20.0);
            }
            if let Some(aa) = attr_w(sp, "afterAutospacing") {
                p.after_auto = Some(matches!(
                    aa.to_ascii_lowercase().as_str(),
                    "1" | "true" | "on"
                ));
            }
            if attr_w(sp, "after").is_some() {
                p.space_after_pt = Some(int_attr(Some(sp), "after").unwrap_or(0) as f64 / 20.0);
            }
            if let Some(hundredths) = int_attr(Some(sp), "beforeLines") {
                p.space_before_lines = Some(LineUnitSpacing {
                    hundredths,
                    has_twip_fallback: attr_w(sp, "before").is_some(),
                });
            }
            if let Some(hundredths) = int_attr(Some(sp), "afterLines") {
                p.space_after_lines = Some(LineUnitSpacing {
                    hundredths,
                    has_twip_fallback: attr_w(sp, "after").is_some(),
                });
            }
            if attr_w(sp, "line").is_some() {
                p.line_val = Some(int_attr(Some(sp), "line").unwrap_or(240) as f64);
                p.line_rule = Some(attr_w(sp, "lineRule").unwrap_or("auto").to_string());
            }
        }
        for ind in node.children().filter(|c| is_w(*c, "ind")) {
            // Transitional left/right are the older names of the flow-relative
            // indents. Strict start/end take precedence when both are present.
            if let Some(v) = int_attr(Some(ind), "start").or_else(|| int_attr(Some(ind), "left")) {
                p.ind_left_pt = Some(v as f64 / 20.0);
            }
            if let Some(v) = int_attr(Some(ind), "end").or_else(|| int_attr(Some(ind), "right")) {
                p.ind_right_pt = Some(v as f64 / 20.0);
            }
            if attr_w(ind, "firstLine").is_some() {
                p.ind_first_pt = Some(int_attr(Some(ind), "firstLine").unwrap_or(0) as f64 / 20.0);
                p.ind_hanging_pt = Some(0.0);
            }
            if attr_w(ind, "hanging").is_some() {
                p.ind_hanging_pt = Some(int_attr(Some(ind), "hanging").unwrap_or(0) as f64 / 20.0);
                p.ind_first_pt = Some(0.0);
            }
            if let Some(lc) =
                int_attr(Some(ind), "startChars").or_else(|| int_attr(Some(ind), "leftChars"))
            {
                p.ind_left_chars = Some(lc);
            }
            if let Some(rc) =
                int_attr(Some(ind), "endChars").or_else(|| int_attr(Some(ind), "rightChars"))
            {
                p.ind_right_chars = Some(rc);
            }
            let first_chars = int_attr(Some(ind), "firstLineChars");
            let hanging_chars = int_attr(Some(ind), "hangingChars");
            // In this Transitional (left/leftChars) or Strict (start/startChars) form,
            // leftChars/startChars describes the first line while the length attributes
            // describe the continuation and its hanging offset.
            let is_transitional_pair = attr_w(ind, "start").is_none()
                && attr_w(ind, "startChars").is_none();
            let is_strict_pair = attr_w(ind, "start").is_some()
                && attr_w(ind, "startChars").is_some();
            if first_chars.unwrap_or(0) == 0
                && let (Some(left), Some(left_chars), Some(hanging), Some(hanging_chars)) =
                    (p.ind_left_pt, p.ind_left_chars, p.ind_hanging_pt, hanging_chars)
                && left_chars != 0
                && hanging > 0.0
                && hanging_chars > 0
                && ((is_transitional_pair
                    && ((left - hanging) - hanging * left_chars as f64 / hanging_chars as f64)
                        .abs()
                        <= 0.1)
                    || (is_strict_pair
                        && left_chars > 0
                        && left > hanging
                        && ((left - hanging) - hanging * left_chars as f64 / hanging_chars as f64)
                            .abs()
                            <= (left_chars as f64 / 100.0 * 1.5).max(0.5)))
            {
                p.ind_left_chars = Some(0);
                p.ind_first_chars = Some(0);
                p.ind_hanging_chars = Some(0);
            } else if first_chars.is_some() || hanging_chars.is_some() {
                p.ind_first_chars = Some(first_chars.unwrap_or(0));
                p.ind_hanging_chars = Some(hanging_chars.unwrap_or(0));
            }
        }
        if let Some(el) = last_child_w(node, "keepNext") {
            p.keep_next = Some(onoff(Some(el), false));
        }
        if let Some(el) = last_child_w(node, "keepLines") {
            p.keep_lines = Some(onoff(Some(el), false));
        }
        if let Some(el) = last_child_w(node, "pageBreakBefore") {
            p.page_break_before = Some(onoff(Some(el), false));
        }
        if let Some(el) = last_child_w(node, "widowControl") {
            p.widow_control = Some(onoff(Some(el), false));
        }
        if let Some(el) = last_child_w(node, "contextualSpacing") {
            p.contextual_spacing = Some(onoff(Some(el), false));
        }
        if let Some(el) = last_child_w(node, "suppressAutoHyphens") {
            p.suppress_hyphens = Some(onoff(Some(el), false));
        }
        p.snap_to_grid = last_child_w(node, "snapToGrid").map(|el| onoff(Some(el), true));
        p.adjust_right_ind = last_child_w(node, "adjustRightInd").map(|el| onoff(Some(el), true));
        p.auto_space_de = last_child_w(node, "autoSpaceDE").map(|el| onoff(Some(el), true));
        p.auto_space_dn = last_child_w(node, "autoSpaceDN").map(|el| onoff(Some(el), true));
        if let Some(el) = last_child_w(node, "wordWrap") {
            p.word_wrap = onoff(Some(el), true).into();
        }
        if let Some(op) = last_child_w(node, "overflowPunct") {
            p.overflow_punct = Some(onoff(Some(op), true));
        }
        if let Some(ks) = last_child_w(node, "kinsoku") {
            p.kinsoku = Some(onoff(Some(ks), true));
        }
        if let Some(tlp) = last_child_w(node, "topLinePunct") {
            p.top_line_punct = Some(onoff(Some(tlp), false));
        }
        if let Some(ta) = last_child_w(node, "textAlignment") {
            if let Some(val) = attr_w(ta, "val") {
                p.text_alignment = Some(val.to_string());
            }
        }
        if let Some(ol) = last_child_w(node, "outlineLvl") {
            p.outline_lvl = int_attr(Some(ol), "val");
        }
        p.tab_ops = Self::read_tab_ops(node);
        for shd in node.children().filter(|c| is_w(*c, "shd")) {
            if let Some(fill) = shading_fill(shd, &theme.colors) {
                p.bg = Some(Some(fill));
            } else if matches!(
                attr_w(shd, "val").unwrap_or("").to_ascii_lowercase().as_str(),
                "nil" | "none" | "clear"
            ) {
                p.bg = Some(None);
            }
        }
        for pbdr in node.children().filter(|c| is_w(*c, "pBdr")) {
            for (side, preferred) in [
                ("top", "top"),
                ("bottom", "bottom"),
                ("left", "start"),
                ("right", "end"),
                ("between", "between"),
                ("bar", "bar"),
            ] {
                if let Some(b) = last_child_w(pbdr, preferred).or_else(|| last_child_w(pbdr, side)) {
                    let bval = attr_w(b, "val").unwrap_or("none").to_ascii_lowercase();
                    if matches!(bval.as_str(), "none" | "nil") {
                        p.border_ops.push((side.to_string(), None));
                    } else {
                        let sz = (int_attr(Some(b), "sz").unwrap_or(4) as f64) / 8.0;
                        let clr = border_color(b, &theme.colors);
                        let sp = int_attr(Some(b), "space").unwrap_or(1).max(0) as f64;
                        p.border_ops.push((
                            side.to_string(),
                            Some(ParaBorder {
                                style: bval,
                                pt: sz.max(0.35),
                                color: clr,
                                space_pt: sp,
                            }),
                        ));
                    }
                }
            }
        }
        for num in node.children().filter(|c| is_w(*c, "numPr")) {
            if let Some(nid) = int_attr(last_child_w(num, "numId"), "val") {
                p.num_id = Some(nid);
            }
            if let Some(ilvl) = int_attr(last_child_w(num, "ilvl"), "val") {
                p.num_ilvl = Some(ilvl);
            }
        }
        if let Some(rpr) = last_child_w(node, "rPr") {
            p.mark_rpr_patch = Some(RPrPatch::from_node(rpr, theme));
        }
        p
    }

    pub(crate) fn read_tab_ops(node: Node) -> Vec<(i64, Option<TabStop>)> {
        let mut ops = Vec::new();
        for tabs in node.children().filter(|c| is_w(*c, "tabs")) {
            for tab in tabs.children().filter(|child| is_w(*child, "tab")) {
                let Some(pos) = int_attr(Some(tab), "pos") else {
                    continue;
                };
                let raw_val = attr_w(tab, "val").unwrap_or("left").to_ascii_lowercase();
                let val = match raw_val.as_str() {
                    "start" => "left".to_owned(),
                    "end" => "right".to_owned(),
                    _ => raw_val,
                };
                let leader = attr_w(tab, "leader").unwrap_or("none").to_ascii_lowercase();
                let pos_pt = pos as f64 / 20.0;
                let key = (pos_pt * 100.0).round() as i64;
                let stop = (val != "clear").then_some(TabStop { pos_pt, val, leader });
                ops.push((key, stop));
            }
        }
        ops
    }

    pub(crate) fn apply_tab_ops(
        operations: &[(i64, Option<TabStop>)],
        tabs: &mut HashMap<i64, TabStop>,
    ) {
        for (key, operation) in operations {
            if let Some(stop) = operation {
                tabs.insert(*key, stop.clone());
            } else {
                tabs.remove(key);
            }
        }
    }

    pub(crate) fn apply_tab_ops_tracking_clears(
        operations: &[(i64, Option<TabStop>)],
        tabs: &mut HashMap<i64, TabStop>,
        cleared_tabs: &mut HashSet<i64>,
    ) {
        for (key, operation) in operations {
            if let Some(stop) = operation {
                tabs.insert(*key, stop.clone());
                cleared_tabs.remove(key);
            } else {
                tabs.remove(key);
                cleared_tabs.insert(*key);
            }
        }
    }

    pub fn apply(&self, base: &mut PPr) {
        self.apply_with_start_indent(base, true);
    }

    fn apply_with_start_indent(&self, base: &mut PPr, apply_start_indent: bool) {
        if let Some(ref v) = self.align {
            base.align = v.clone();
        }
        if let Some(v) = self.bidi {
            base.bidi = v;
        }
        if let Some(v) = self.before_auto {
            base.before_auto = v;
        }
        if let Some(v) = self.space_before_pt {
            base.space_before_pt = v;
        }
        if let Some(v) = self.after_auto {
            base.after_auto = v;
        }
        if let Some(v) = self.space_after_pt {
            base.space_after_pt = v;
        }
        if let Some(v) = self.line_val {
            base.line_val = Some(v);
        }
        if let Some(ref v) = self.line_rule {
            base.line_rule = Some(v.clone());
        }
        // Resolve character and line units after the cascade. Nonzero
        // inherited units take precedence over point lengths in Word.
        if apply_start_indent {
            if let Some(v) = self.ind_left_pt {
                base.ind_left_pt = v;
                base.ind_left_raw_pt = Some(v);
            }
            if let Some(v) = self.ind_first_pt {
                base.ind_first_pt = v;
            }
            if let Some(v) = self.ind_hanging_pt {
                base.ind_hanging_pt = v;
                base.ind_hanging_raw_pt = Some(v);
            }
            base.ind_left_chars = self.ind_left_chars.or(base.ind_left_chars);
            base.ind_first_chars = self.ind_first_chars.or(base.ind_first_chars);
            base.ind_hanging_chars = self.ind_hanging_chars.or(base.ind_hanging_chars);
        }
        if let Some(v) = self.ind_right_pt {
            base.ind_right_pt = v;
        }
        base.ind_right_chars = self.ind_right_chars.or(base.ind_right_chars);
        base.space_before_lines = self.space_before_lines.or(base.space_before_lines);
        base.space_after_lines = self.space_after_lines.or(base.space_after_lines);
        if let Some(v) = self.keep_next {
            base.keep_next = v;
        }
        if let Some(v) = self.keep_lines {
            base.keep_lines = v;
        }
        if let Some(v) = self.page_break_before {
            base.page_break_before = v;
        }
        if let Some(v) = self.widow_control {
            base.widow_control = v;
            base.explicit_widow_control = true;
        }
        if let Some(v) = self.suppress_line_numbers {
            base.suppress_line_numbers = v;
        }
        if let Some(patch) = &self.frame {
            let base = base.frame.get_or_insert_with(FrameProps::default);
            if let Some(anchor) = &patch.vertical_anchor {
                base.vertical_anchor = Some(anchor.clone());
            }
            if let Some(wrap) = &patch.wrap {
                base.wrap = Some(wrap.clone());
            }
        }
        if let Some(v) = self.contextual_spacing {
            base.contextual_spacing = v;
        }
        if let Some(v) = self.snap_to_grid {
            base.snap_to_grid = v;
        }
        if let Some(v) = self.adjust_right_ind {
            base.adjust_right_ind = Some(v);
        }
        if let Some(v) = self.auto_space_de {
            base.auto_space_de = v;
        }
        if let Some(v) = self.auto_space_dn {
            base.auto_space_dn = v;
        }
        if let Some(v) = self.word_wrap {
            base.word_wrap = v;
        }
        if let Some(v) = self.suppress_hyphens {
            base.suppress_hyphens = v;
        }
        if let Some(v) = self.overflow_punct {
            base.overflow_punct = v;
        }
        if let Some(v) = self.kinsoku {
            base.kinsoku = v;
        }
        if let Some(v) = self.top_line_punct {
            base.top_line_punct = v;
        }
        if let Some(ref v) = self.text_alignment {
            base.text_alignment = Some(v.clone());
        }
        if let Some(v) = self.outline_lvl {
            base.outline_lvl = Some(v);
        }
        if self.num_id.is_some() || self.ind_hanging_pt.is_some_and(|h| h > 0.0) {
            base.cleared_tabs.clear();
        }
        Self::apply_tab_ops_tracking_clears(&self.tab_ops, &mut base.tabs, &mut base.cleared_tabs);
        if let Some(ref bg) = self.bg {
            base.bg = bg.clone();
        }
        for (side, op) in &self.border_ops {
            if let Some(b) = op {
                base.borders.insert(side.clone(), b.clone());
            } else {
                base.borders.remove(side);
            }
        }
        if let Some(v) = self.num_id {
            base.num_id = Some(v);
        }
        if let Some(v) = self.num_ilvl {
            base.num_ilvl = v;
        }
        if let Some(ref mr) = self.mark_rpr_patch {
            let mut mdict = base.p_mark_rpr.clone().unwrap_or_else(|| base.rpr.clone());
            mr.apply(&mut mdict);
            base.p_mark_rpr = Some(mdict);
        }
    }
}

#[derive(Debug, Clone)]
pub struct TblStylePrDef {
    pub ttype: String,
    pub ppr: Option<PPrPatch>,
    pub rpr: Option<RPrPatch>,
    pub tc_borders: HashMap<String, BorderDef>,
    pub tc_mar: HashMap<String, f64>,
    pub tc_bg: Option<String>,
    pub tc_bg_clear: bool,
    pub tc_valign: Option<String>,
}

/// Cell geometry and content share the same conditional cascade. Stable
/// sorting preserves base-to-derived order within each region.
pub(crate) fn table_regions<'a>(
    chain: &[&'a StyleDef],
    enabled: &HashMap<String, bool>,
) -> Vec<&'a TblStylePrDef> {
    let mut regions: Vec<_> = chain.iter().flat_map(|style| &style.tbl_style_prs)
        .filter(|region| enabled.get(&region.ttype).copied().unwrap_or(false))
        .collect();
    regions.sort_by_key(|region| tbl_style_pr_priority(&region.ttype));
    regions
}

fn tbl_style_pr_priority(ttype: &str) -> u8 {
    match ttype {
        "band1Horz" => 1,
        "band2Horz" => 2,
        "band1Vert" => 3,
        "band2Vert" => 4,
        "firstCol" => 5,
        "lastCol" => 6,
        "firstRow" => 7,
        "lastRow" => 8,
        "nwCell" => 9,
        "neCell" => 10,
        "swCell" => 11,
        "seCell" => 12,
        _ => 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StyleKind {
    Paragraph,
    Character,
    Table,
    Numbering,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct StyleDef {
    #[allow(dead_code)]
    pub id: String,
    #[allow(dead_code)]
    pub name: Option<String>,
    kind: StyleKind,
    pub based_on: Option<String>,
    pub ppr: Option<PPrPatch>,
    pub rpr: Option<RPrPatch>,
    pub tbl_bidi: Option<bool>,
    pub tbl_align: Option<String>,
    pub table_bands: [Option<usize>; 2],
    pub tbl_borders: HashMap<String, BorderDef>,
    pub tbl_mar: HashMap<String, f64>,
    pub tc_mar: HashMap<String, f64>,
    pub tbl_bg: Option<String>,
    pub tbl_style_prs: Vec<TblStylePrDef>,
    pub style_num_id: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct DocSettings {
    pub default_tab_stop_pt: f64,
    pub skip_hanging_numbering_tab: bool,
    pub no_tab_hang_ind: bool,
    pub auto_hyphenation: bool,
    pub hyphenation_zone_pt: f64,
    pub even_and_odd_headers: bool,
    pub mirror_margins: bool,
    pub dont_use_html_autospacing: bool,
    pub split_pg_break_and_para_mark: bool,
    pub do_not_expand_shift_return: bool,
    pub do_not_break_wrapped_tables: bool,
    pub allow_text_after_floating_table_break: bool,
    pub compatibility_mode: i64,
    pub has_explicit_compatibility_mode: bool,
    pub has_settings_xml: bool,
    pub use_fe_layout: bool,
    pub balance_single_byte_double_byte_width: bool,
    pub theme_east_asia_language: Option<String>,
    pub adjust_line_height_in_table: bool,
    pub compress_cjk_punctuation: bool,
    pub compress_cjk_kana: bool,
    pub no_punctuation_kerning: bool,
    pub no_leading: bool,
    pub break_math_before_operator: bool,
    pub link_styles: bool,
    pub has_attached_template: bool,
    pub borders_do_not_surround_header: bool,
    pub borders_do_not_surround_footer: bool,
    pub suppress_top_spacing: bool,
    pub suppress_bottom_spacing: bool,
    pub display_background_shape: Option<bool>,
}

impl Default for DocSettings {
    fn default() -> Self {
        Self {
            default_tab_stop_pt: 36.0,
            skip_hanging_numbering_tab: false,
            no_tab_hang_ind: false,
            auto_hyphenation: false,
            hyphenation_zone_pt: 17.85,
            even_and_odd_headers: false,
            mirror_margins: false,
            dont_use_html_autospacing: false,
            split_pg_break_and_para_mark: false,
            do_not_expand_shift_return: false,
            do_not_break_wrapped_tables: false,
            allow_text_after_floating_table_break: false,
            compatibility_mode: 12,
            has_explicit_compatibility_mode: false,
            has_settings_xml: false,
            use_fe_layout: false,
            balance_single_byte_double_byte_width: false,
            theme_east_asia_language: None,
            adjust_line_height_in_table: false,
            compress_cjk_punctuation: false,
            compress_cjk_kana: false,
            no_punctuation_kerning: false,
            no_leading: false,
            break_math_before_operator: true,
            link_styles: false,
            has_attached_template: false,
            borders_do_not_surround_header: false,
            borders_do_not_surround_footer: false,
            suppress_top_spacing: false,
            suppress_bottom_spacing: false,
            display_background_shape: None,
        }
    }
}

pub struct StyleResolver {
    pub theme: Theme,
    pub font_alt_names: HashMap<String, String>,
    pub styles_by_id: HashMap<String, StyleDef>,
    pub default_p_style: Option<String>,
    pub default_r_style: Option<String>,
    line_number_style_id: Option<String>,
    pub default_tbl_style: Option<String>,
    pub(crate) uses_template_defaults: bool,
    pub doc_ppr: Option<PPrPatch>,
    pub doc_rpr: Option<RPrPatch>,
    pub settings: DocSettings,
    div_margins: HashMap<String, (f64, f64)>,
    p_cache: std::cell::RefCell<HashMap<(Option<String>, Option<String>, bool), PPr>>,
}

impl StyleResolver {
    pub fn new(parts: &HashMap<String, Vec<u8>>) -> Self {
        let theme = parse_theme(parts);
        let font_alt_names = Self::parse_font_alt_names(parts);
        let settings = Self::parse_settings(parts);
        let div_margins = Self::parse_web_divs(parts);
        let mut r = Self {
            theme,
            font_alt_names,
            styles_by_id: HashMap::new(),
            default_p_style: None,
            default_r_style: None,
            line_number_style_id: None,
            default_tbl_style: None,
            uses_template_defaults: false,
            doc_ppr: None,
            doc_rpr: None,
            settings,
            div_margins,
            p_cache: std::cell::RefCell::new(HashMap::new()),
        };
        r.load_styles(parts);
        BALANCE_EAST_ASIA_SPACES.with(|c| c.set(r.is_balance_east_asia_spaces()));
        r
    }

    pub(crate) fn is_balance_east_asia_spaces(&self) -> bool {
        self.settings.balance_single_byte_double_byte_width
            && self.settings.theme_east_asia_language.as_deref().is_some_and(|lang| {
                lang.len() >= 2 && lang[..2].eq_ignore_ascii_case("zh")
            })
    }

    /// ECMA-376 §17.8.3.1: parse non-embedded `<w:font w:name="..."><w:altName w:val="..."/>`
    /// declarations from `word/fontTable.xml` for fallback resolution of absent fonts.
    fn parse_font_alt_names(parts: &HashMap<String, Vec<u8>>) -> HashMap<String, String> {
        let Some(raw) = document_rel_part(parts, "/fontTable", "word/fontTable.xml") else {
            return HashMap::new();
        };
        let Ok(txt) = std::str::from_utf8(raw) else {
            return HashMap::new();
        };
        let Ok(doc) = Document::parse(txt) else {
            return HashMap::new();
        };
        let mut map = HashMap::new();
        for font in doc.root_element().children().filter(|n| is_w(*n, "font")) {
            let Some(declared) = attr_w(font, "name").map(str::trim).filter(|s| !s.is_empty())
            else {
                continue;
            };
            if font.children().any(|c| {
                is_w(c, "embedRegular")
                    || is_w(c, "embedBold")
                    || is_w(c, "embedItalic")
                    || is_w(c, "embedBoldItalic")
            }) {
                continue;
            }
            if let Some(alt) = child_w(font, "altName")
                .and_then(|n| attr_w(n, "val"))
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(declared))
            {
                map.insert(declared.to_lowercase(), alt.to_owned());
            }
        }
        map
    }

    /// Resolves an absent font through `word/fontTable.xml` `<w:altName/>` when safe.
    pub fn resolve_font_alt<'a>(&'a self, family: &str) -> Option<&'a str> {
        let low = family.trim().trim_matches(['"', '\'']).to_lowercase();
        if low.is_empty() {
            return None;
        }
        let alt = self.font_alt_names.get(&low)?;
        crate::metrics::is_safe_font_table_alt(&low, alt).then_some(alt.as_str())
    }

    /// ECMA-376 §17.15.2.9: HTML `<div>` containers stored in `word/webSettings.xml`
    /// contribute cumulative left/right margins (`w:marLeft`, `w:marRight`) to any
    /// paragraph referencing `<w:divId w:val="..."/>`.
    fn parse_web_divs(parts: &HashMap<String, Vec<u8>>) -> HashMap<String, (f64, f64)> {
        let mut out = HashMap::new();
        let Some(raw) = document_rel_part(parts, "/webSettings", "word/webSettings.xml") else {
            return out;
        };
        let Ok(txt) = std::str::from_utf8(raw) else {
            return out;
        };
        let Ok(doc) = Document::parse(txt) else {
            return out;
        };
        let Some(divs) = child_w(doc.root_element(), "divs") else {
            return out;
        };
        fn walk_divs(
            container: Node,
            parent_left_pt: f64,
            parent_right_pt: f64,
            out: &mut HashMap<String, (f64, f64)>,
        ) {
            for div in container.children().filter(|n| is_w(*n, "div")) {
                let ml = int_attr(child_w(div, "marLeft"), "val").unwrap_or(0) as f64 / 20.0;
                let mr = int_attr(child_w(div, "marRight"), "val").unwrap_or(0) as f64 / 20.0;
                let cur_l = parent_left_pt + ml;
                let cur_r = parent_right_pt + mr;
                if let Some(id) = attr_w(div, "id") {
                    out.insert(id.to_string(), (cur_l, cur_r));
                }
                if let Some(children) = child_w(div, "divsChild") {
                    walk_divs(children, cur_l, cur_r, out);
                }
            }
        }
        walk_divs(divs, 0.0, 0.0, &mut out);
        out
    }

    fn parse_settings(parts: &HashMap<String, Vec<u8>>) -> DocSettings {
        let mut cfg = DocSettings::default();
        let Some(raw) = document_rel_part(parts, "/settings", "word/settings.xml") else {
            return cfg;
        };
        cfg.has_settings_xml = true;
        let Ok(txt) = std::str::from_utf8(raw) else {
            return cfg;
        };
        let Ok(doc) = Document::parse(txt) else {
            return cfg;
        };
        let root = doc.root_element();
        if let Some(position) = crate::xml_util::child_m(root, "mathPr")
            .and_then(|p| crate::xml_util::child_m(p, "brkBin"))
            .and_then(|p| crate::xml_util::attr_m(p, "val"))
        {
            cfg.break_math_before_operator = position == "before";
        }
        if let Some(dts) = child_w(root, "defaultTabStop") {
            if let Some(v) = int_attr(Some(dts), "val") {
                if v > 0 {
                    cfg.default_tab_stop_pt = v as f64 / 20.0;
                }
            }
        }
        if let Some(ah) = child_w(root, "autoHyphenation") {
            cfg.auto_hyphenation = onoff(Some(ah), false);
        }
        if let Some(hz) = child_w(root, "hyphenationZone") {
            if let Some(v) = int_attr(Some(hz), "val") {
                if v >= 0 {
                    cfg.hyphenation_zone_pt = (v as f64 / 20.0).min(144.0);
                }
            }
        }
        cfg.theme_east_asia_language = child_w(root, "themeFontLang")
            .and_then(|lang| attr_w(lang, "eastAsia")).map(str::to_owned);
        let csc_val = child_w(root, "characterSpacingControl").and_then(|n| attr_w(n, "val"));
        cfg.compress_cjk_punctuation = matches!(
            csc_val,
            Some("compressPunctuation" | "compressPunctuationAndJapaneseKana")
        );
        cfg.compress_cjk_kana = matches!(csc_val, Some("compressPunctuationAndJapaneseKana"));
        cfg.no_punctuation_kerning = onoff(child_w(root, "noPunctuationKerning"), false);
        cfg.mirror_margins = onoff(child_w(root, "mirrorMargins"), false);
        if let Some(eo) = child_w(root, "evenAndOddHeaders") {
            cfg.even_and_odd_headers = onoff(Some(eo), false);
        }
        if let Some(ls) = child_w(root, "linkStyles") {
            cfg.link_styles = onoff(Some(ls), false);
        }
        if let Some(dbs) = child_w(root, "displayBackgroundShape") {
            cfg.display_background_shape = Some(onoff(Some(dbs), true));
        }
        if child_w(root, "attachedTemplate").is_some() {
            cfg.has_attached_template = true;
        }
        cfg.borders_do_not_surround_header =
            onoff(child_w(root, "bordersDoNotSurroundHeader"), false);
        cfg.borders_do_not_surround_footer =
            onoff(child_w(root, "bordersDoNotSurroundFooter"), false);
        for d in root.descendants() {
            if is_w(d, "noTabHangInd") {
                let on = onoff(Some(d), false);
                cfg.no_tab_hang_ind |= on;
                cfg.skip_hanging_numbering_tab |= on;
            } else if is_w(d, "doNotUseIndentAsNumberingTabStop")
                || is_w(d, "dontUseIndentAsNumberingTabStop")
            {
                cfg.skip_hanging_numbering_tab |= onoff(Some(d), false);
            } else if is_w(d, "doNotUseHTMLParagraphAutoSpacing")
                || is_w(d, "dontUseHTMLParagraphAutoSpacing")
            {
                cfg.dont_use_html_autospacing = onoff(Some(d), false);
            } else if is_w(d, "splitPgBreakAndParaMark") {
                cfg.split_pg_break_and_para_mark = onoff(Some(d), true);
            } else if is_w(d, "doNotExpandShiftReturn") {
                cfg.do_not_expand_shift_return = onoff(Some(d), false);
            } else if is_w(d, "doNotBreakWrappedTables") {
                cfg.do_not_break_wrapped_tables = onoff(Some(d), true);
            } else if is_w(d, "adjustLineHeightInTable") {
                cfg.adjust_line_height_in_table = onoff(Some(d), true);
            } else if is_w(d, "useFELayout") {
                cfg.use_fe_layout = onoff(Some(d), true);
            } else if is_w(d, "balanceSingleByteDoubleByteWidth") {
                cfg.balance_single_byte_double_byte_width = onoff(Some(d), false);
            } else if is_w(d, "noLeading") {
                cfg.no_leading = onoff(Some(d), true);
            } else if is_w(d, "suppressTopSpacing") || is_w(d, "suppressTopSpacingWP") {
                cfg.suppress_top_spacing |= onoff(Some(d), false);
            } else if is_w(d, "suppressBottomSpacing") {
                cfg.suppress_bottom_spacing |= onoff(Some(d), false);
            } else if is_w(d, "compatSetting") {
                if attr_w(d, "name") == Some("allowTextAfterFloatingTableBreak")
                    && attr_w(d, "uri") == Some("http://schemas.microsoft.com/office/word")
                {
                    cfg.allow_text_after_floating_table_break = onoff(Some(d), false);
                }
            }
        }
        if let Some(compat) = child_w(root, "compat") {
            let mut legacy_mode = None;
            let mut office_mode = None;
            for setting in compat.children().filter(|n| is_w(*n, "compatSetting")) {
                if attr_w(setting, "name") != Some("compatibilityMode") {
                    continue;
                }
                let Some(mode) = int_attr(Some(setting), "val").filter(|mode| *mode > 0) else {
                    continue;
                };
                match attr_w(setting, "uri") {
                    Some("http://schemas.microsoft.com/office/word") => office_mode = Some(mode),
                    // Some producers omit the URI. Prefer a qualified setting when present.
                    None => legacy_mode = Some(mode),
                    _ => {}
                }
            }
            if let Some(mode) = office_mode.or(legacy_mode) {
                cfg.compatibility_mode = mode;
                cfg.has_explicit_compatibility_mode = true;
            }
        }
        cfg
    }

    fn load_styles(&mut self, parts: &HashMap<String, Vec<u8>>) {
        // Word opens a package without document defaults using the blank
        // document template. Standalone XML fragments have no package template.
        let package = parts.contains_key("_rels/.rels");
        let Some(raw) = document_rel_part(parts, "/styles", "word/styles.xml") else {
            if package {
                self.use_template_defaults(parts);
            }
            return;
        };
        let Ok(txt) = std::str::from_utf8(raw) else {
            return;
        };
        let Ok(doc) = Document::parse(txt) else {
            return;
        };
        let root = doc.root_element();
        if let Some(dd) = child_w(root, "docDefaults") {
            if let Some(rn) = child_w(dd, "rPrDefault").and_then(|n| child_w(n, "rPr")) {
                self.doc_rpr = Some(RPrPatch::from_node(rn, &self.theme));
            }
            if let Some(pprd) = child_w(dd, "pPrDefault") {
                if let Some(pn) = child_w(pprd, "pPr") {
                    self.doc_ppr = Some(PPrPatch::from_node(pn, &self.theme));
                }
            } else if package {
                self.doc_ppr = Some(PPrPatch {
                    space_after_pt: Some(8.0),
                    line_val: Some(276.0),
                    line_rule: Some("auto".to_owned()),
                    ..Default::default()
                });
            }
        } else if package {
            self.use_template_defaults(parts);
        }
        let mut normal = None;
        for st in root.children().filter(|c| is_w(*c, "style")) {
            let Some(sid) = attr_w(st, "styleId") else {
                continue;
            };
            let stype = attr_w(st, "type");
            let kind = match stype {
                None | Some("paragraph") => StyleKind::Paragraph,
                Some("character") => StyleKind::Character,
                Some("table") => StyleKind::Table,
                Some("numbering") => StyleKind::Numbering,
                Some(_) => StyleKind::Unknown,
            };
            if stype == Some("character")
                && child_w(st, "name").and_then(|n| attr_w(n, "val"))
                    .is_some_and(|name| name.eq_ignore_ascii_case("line number"))
            {
                self.line_number_style_id = Some(sid.to_string());
            }
            let based_on = child_w(st, "basedOn")
                .and_then(|n| attr_w(n, "val"))
                .map(|s| s.to_string());
            let ppr_node = child_w(st, "pPr");
            let ppr = ppr_node.map(|n| PPrPatch::from_node(n, &self.theme));
            let style_num_id = ppr_node
                .and_then(|n| child_w(n, "numPr"))
                .and_then(|n| child_w(n, "numId"))
                .and_then(|n| int_attr(Some(n), "val"));
            let rpr = child_w(st, "rPr").map(|n| RPrPatch::from_node(n, &self.theme));

            let tbl_bidi = child_w(st, "tblPr")
                .and_then(|p| child_w(p, "bidiVisual"))
                .map(|n| onoff(Some(n), false));
            let tbl_align = child_w(st, "tblPr")
                .and_then(|pr| child_w(pr, "jc"))
                .and_then(|node| attr_w(node, "val"))
                .map(|val| match val.to_ascii_lowercase().as_str() {
                    "start" => "left".to_owned(),
                    "end" => "right".to_owned(),
                    other => other.to_owned(),
                });
            let table_bands = ["tblStyleRowBandSize", "tblStyleColBandSize"].map(|tag| {
                // Zero explicitly disables a band inherited from a parent style.
                child_w(st, "tblPr").and_then(|p| int_attr(child_w(p, tag), "val"))
                    .and_then(|v| usize::try_from(v).ok())
            });
            let mut tbl_borders = HashMap::new();
            let mut tbl_mar = HashMap::new();
            let mut tbl_bg = None;
            if let Some(tpr) = child_w(st, "tblPr") {
                tbl_borders = extract_borders(child_w(tpr, "tblBorders"), &self.theme.colors);
                tbl_mar = extract_cell_mar(child_w(tpr, "tblCellMar"));
                if let Some(shd) = child_w(tpr, "shd") {
                    tbl_bg = shading_fill(shd, &self.theme.colors);
                }
            }

            let mut tbl_style_prs = Vec::new();
            for tsp in st.children().filter(|c| is_w(*c, "tblStylePr")) {
                if let Some(ttype) = attr_w(tsp, "type") {
                    let tppr = child_w(tsp, "pPr").map(|n| PPrPatch::from_node(n, &self.theme));
                    let trpr = child_w(tsp, "rPr").map(|n| RPrPatch::from_node(n, &self.theme));
                    let mut tc_borders = HashMap::new();
                    let mut tc_bg = None;
                    let mut tc_bg_clear = false;
                    let mut tc_valign = None;
                    if let Some(tcpr) = child_w(tsp, "tcPr") {
                        tc_borders =
                            extract_borders(child_w(tcpr, "tcBorders"), &self.theme.colors);
                        if let Some(sh) = child_w(tcpr, "shd") {
                            tc_bg = shading_fill(sh, &self.theme.colors);
                            if tc_bg.is_none() && shading_clears_background(sh, &self.theme.colors) {
                                tc_bg_clear = true;
                            }
                        }
                        if let Some(va) = child_w(tcpr, "vAlign").and_then(|n| attr_w(n, "val")) {
                            let vv = va.to_ascii_lowercase();
                            tc_valign = Some(match vv.as_str() {
                                "center" => "horizon".to_string(),
                                "bottom" => "bottom".to_string(),
                                _ => "top".to_string(),
                            });
                        }
                    }
                    tbl_style_prs.push(TblStylePrDef {
                        ttype: ttype.to_string(),
                        ppr: tppr,
                        rpr: trpr,
                        tc_borders,
                        tc_mar: extract_cell_mar(child_w(tsp, "tcPr").and_then(|tc| child_w(tc, "tcMar"))),
                        tc_bg,
                        tc_bg_clear,
                        tc_valign,
                    });
                }
            }

            // MS-OI29500 2.1.246: conditional formats override by region,
            // regardless of the order in which the producer serialized them.
            tbl_style_prs.sort_by_key(|pr| tbl_style_pr_priority(&pr.ttype));

            if attr_w(st, "default").is_some_and(|v| {
                v.eq_ignore_ascii_case("1")
                    || v.eq_ignore_ascii_case("true")
                    || v.eq_ignore_ascii_case("on")
            }) {
                match kind {
                    StyleKind::Paragraph => self.default_p_style = Some(sid.to_string()),
                    StyleKind::Character => self.default_r_style = Some(sid.to_string()),
                    StyleKind::Table => self.default_tbl_style = Some(sid.to_string()),
                    _ => {}
                }
            }

            let style_name = child_w(st, "name")
                .and_then(|n| attr_w(n, "val"))
                .map(str::to_owned);
            if kind == StyleKind::Paragraph {
                let named_normal = style_name.as_deref().is_some_and(|name| name.eq_ignore_ascii_case("normal"));
                if sid == "Normal" || (normal.is_none() && named_normal) {
                    // Some exports contain an empty Normal placeholder and
                    // another style with the same display name. Promoting the
                    // placeholder would also disable legacy end-of-cell metrics.
                    let has_format = based_on.is_some() || [ppr_node, child_w(st, "rPr")]
                        .into_iter().flatten().any(|node| node.children().any(|n| n.is_element()));
                    normal = Some((sid, has_format));
                }
            }
            self.styles_by_id.insert(
                sid.to_string(),
                StyleDef {
                    id: sid.to_string(),
                    name: style_name,
                    kind,
                    based_on,
                    ppr,
                    rpr,
                    tbl_bidi,
                    tbl_align,
                    table_bands,
                    tbl_borders,
                    tbl_mar,
                    tc_mar: extract_cell_mar(child_w(st, "tcPr").and_then(|pr| child_w(pr, "tcMar"))),
                    tbl_bg,
                    tbl_style_prs,
                    style_num_id,
                },
            );
        }

        // Explicit defaults win over both the conventional id and a localized id.
        if self.default_p_style.is_none() {
            self.default_p_style = normal.and_then(|(id, has_format)| has_format.then(|| id.to_owned()));
        }
        if self.default_tbl_style.is_none() {
            self.default_tbl_style = self
                .styles_by_id
                .values()
                .find(|s| {
                    s.kind == StyleKind::Table
                        && (s.id.eq_ignore_ascii_case("TableNormal")
                            || s.id.eq_ignore_ascii_case("NormalTable")
                            || s.name
                                .as_deref()
                                .is_some_and(|n| n.eq_ignore_ascii_case("normal table")))
                })
                .map(|s| s.id.clone());
        }

        // ECMA-376 §17.15.1.55: при <w:linkStyles/> без внешнего <w:attachedTemplate>
        // Microsoft Word автоматически обновляет базовый стиль Normal из шаблона Normal.dotm
        // (тема minor_latin + 11.0 pt, after=8pt, line=1.08x, без отступа первой строки).
        if self.settings.link_styles && !self.settings.has_attached_template {
            if let Some(def_sid) = self.default_p_style.clone() {
                if let Some(st) = self.styles_by_id.get_mut(&def_sid) {
                    let rp = st.rpr.get_or_insert_with(RPrPatch::default);
                    rp.font = Some(self.theme.minor_latin.clone());
                    rp.size_pt = Some(11.0);
                    let pp = st.ppr.get_or_insert_with(PPrPatch::default);
                    pp.space_after_pt = Some(8.0);
                    pp.line_val = Some(259.0);
                    pp.line_rule = Some("auto".to_string());
                    pp.ind_first_pt = Some(0.0);
                    pp.align = Some("left".to_string());
                }
            }
        }
    }

    fn use_template_defaults(&mut self, parts: &HashMap<String, Vec<u8>>) {
        self.uses_template_defaults = true;
        let font = if document_rel_part(parts, "/theme", "word/theme/theme1.xml").is_some() {
            self.theme.minor_latin.clone()
        } else {
            "Aptos".to_owned()
        };
        self.doc_rpr = Some(RPrPatch {
            font: Some(font.clone()),
            high_ansi_font: Some(font),
            size_pt: Some(12.0),
            complex: ComplexScriptStyle {
                font: Some("Times New Roman".to_owned()),
                size_pt: Some(12.0),
                ..Default::default()
            },
            ..Default::default()
        });
        self.doc_ppr = Some(PPrPatch {
            space_after_pt: Some(8.0),
            line_val: Some(278.0),
            line_rule: Some("auto".to_owned()),
            ..Default::default()
        });
    }

    fn lookup_style(&self, id: &str, expected_kind: Option<StyleKind>) -> Option<&StyleDef> {
        if let Some(st) = self.styles_by_id.get(id) {
            if expected_kind.is_none_or(|k| st.kind == k) {
                return Some(st);
            }
        }
        // Fallback for non-Word producers that reference styles case-insensitively or by display `w:name`.
        self.styles_by_id
            .values()
            .find(|st| {
                expected_kind.is_none_or(|k| st.kind == k) && st.id.eq_ignore_ascii_case(id)
            })
            .or_else(|| {
                self.styles_by_id.values().find(|st| {
                    expected_kind.is_none_or(|k| st.kind == k)
                        && st.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(id))
                })
            })
    }

    pub fn style_chain(&self, style_id: Option<&str>) -> Vec<&StyleDef> {
        let mut chain = Vec::new();
        let mut seen = HashSet::new();
        let mut cur = style_id;
        let mut expected_kind: Option<StyleKind> = None;
        while let Some(cid) = cur {
            let Some(st) = self.lookup_style(cid, expected_kind) else {
                break;
            };
            if !seen.insert(st.id.clone()) {
                break;
            }
            if expected_kind.is_none() {
                expected_kind = Some(st.kind);
            } else if expected_kind != Some(st.kind) {
                break;
            }
            chain.push(st);
            cur = st.based_on.as_deref();
        }
        chain.reverse();
        chain
    }

    pub(crate) fn style_numbering_id(&self, style_id: &str) -> Option<i64> {
        self.style_chain(Some(style_id)).iter().rev().find_map(|style| style.style_num_id)
    }

    pub fn base_rpr(&self) -> RPr {
        let mut res = RPr {
            // ECMA-376 §17.3.2.26: при отсутствии rFonts в docDefaults/Normal
            // базовым шрифтом Word является Times New Roman, а не theme.minor_latin.
            font: "Times New Roman".to_string(),
            high_ansi_font: None,
            east_asia_hint: None,
            size_pt: 10.0,
            bold: false,
            italic: false,
            underline: false,
            double_underline: false,
            strike: false,
            double_strike: false,
            caps: false,
            small_caps: false,
            vanish: false,
            vert_align: None,
            color: None,
            highlight: None,
            bg: None,
            border: None,
            tracking_pt: 0.0,
            grid_tracking_doubled: false,
            position_pt: 0.0,
            kern_pt: 0.0,
            ligatures: Ligatures::default(),
            text_scale_pct: 100,
            rtl: false,
            complex: ComplexScriptStyle::default(),
            east_asia_font: None,
            language: None,
            east_asia_language: None,
            bidi_language: None,
            emphasis_mark: None,
            east_asian_combine: false,
            east_asian_combine_brackets: None,
            east_asian_vert: false,
            east_asian_vert_compress: false,
            east_asian_id: None,
        };
        if let Some(ref dr) = self.doc_rpr {
            dr.apply(&mut res);
        }
        res
    }

    pub(crate) fn line_number_rpr(&self) -> RPr {
        let mut rpr = self.base_rpr();
        let line_number_style_id = self.line_number_style_id.as_deref().unwrap_or("LineNumber");
        for style_id in [self.default_p_style.as_deref(), Some(line_number_style_id)] {
            for style in self.style_chain(style_id) {
                if let Some(patch) = &style.rpr {
                    patch.apply(&mut rpr);
                }
            }
        }
        rpr
    }

    pub fn base_ppr(&self) -> PPr {
        let mut res = PPr {
            style_id: None,
            align: "start".to_string(),
            bidi: false,
            space_before_pt: 0.0,
            space_after_pt: 0.0,
            inline_rule_descent_pad_pt: 0.0,
            before_auto: false,
            after_auto: false,
            line_val: None,
            line_rule: None,
            ind_left_pt: 0.0,
            ind_right_pt: 0.0,
            ind_first_pt: 0.0,
            ind_hanging_pt: 0.0,
            ind_left_raw_pt: None,
            ind_hanging_raw_pt: None,
            ind_left_chars: None,
            ind_right_chars: None,
            ind_first_chars: None,
            ind_hanging_chars: None,
            space_before_lines: None,
            space_after_lines: None,
            style_ind_left: false,
            style_ind_right: false,
            style_ind_fh: false,
            list_style_ind_fh: false,
            keep_next: false,
            keep_lines: false,
            page_break_before: false,
            widow_control: true,
            explicit_widow_control: false,
            suppress_line_numbers: false,
            frame: None,
            contextual_spacing: false,
            suppress_hyphens: false,
            snap_to_grid: true,
            adjust_right_ind: None,
            auto_space_de: true,
            auto_space_dn: true,
            word_wrap: true,
            overflow_punct: true,
            kinsoku: true,
            top_line_punct: false,
            text_alignment: None,
            outline_lvl: None,
            tabs: HashMap::new(),
            cleared_tabs: HashSet::new(),
            bg: None,
            borders: HashMap::new(),
            num_id: None,
            num_ilvl: 0,
            rpr: self.base_rpr(),
            p_mark_rpr: None,
        };
        if let Some(ref dp) = self.doc_ppr {
            dp.apply(&mut res);
        }
        res
    }

    /// Effective font size (pt) of the default paragraph style (`Normal`) used
    /// as the base character width for `w:docGrid/@w:charSpace` character grids.
    pub(crate) fn normal_font_size_pt(&self) -> f64 {
        let mut rpr = self.base_ppr().rpr;
        for pst in self.style_chain(self.default_p_style.as_deref()) {
            if let Some(ref rp) = pst.rpr {
                rp.apply(&mut rpr);
            }
        }
        rpr.size_pt
    }

    fn fit_footer_table_end_mark(&self, paragraph: Node, props: &mut PPr) {
        if !paragraph.parent().is_some_and(|parent| is_w(parent, "ftr"))
            || paragraph.next_sibling_element().is_some()
            || !paragraph.prev_sibling_element().is_some_and(|table| {
                is_w(table, "tbl")
                    && child_w(table, "tblPr").and_then(|pr| child_w(pr, "tblpPr")).is_none()
            })
            || paragraph.children().filter(Node::is_element).any(|child| {
                !is_w(child, "pPr") || child_w(child, "rPr").is_some()
            })
            || props.num_id.is_some()
            || props.bg.is_some()
            || !props.borders.is_empty()
            || props.line_rule.as_deref().is_some_and(|rule| rule != "auto")
            || props.line_val.is_some_and(|line| line != 240.0)
        {
            return;
        }

        let mark = props.p_mark_rpr.as_ref().unwrap_or(&props.rpr);
        let Some(alternate) = self.font_alt_names.get(&mark.font.trim().to_lowercase()) else {
            return;
        };
        if mark.rtl {
            return;
        }
        let metrics = crate::metrics::get_font_metrics(Some(alternate), mark.bold, mark.italic);
        if !crate::metrics::has_exact_font(&metrics.family) {
            return;
        }
        // The terminal mark anchors the table to the footer distance. A substituted
        // mark needs the substitute's text box here. Its single-line pitch also
        // contains leading that belongs between two lines of text.
        props.line_rule = Some("exact".into());
        props.line_val = Some(metrics.typst_box_ratio * mark.size_pt * 20.0);
    }

    fn fit_centered_footer_cell_mark(paragraph: Node, props: &mut PPr) {
        let Some(cell) = paragraph.parent().filter(|parent| is_w(*parent, "tc")) else {
            return;
        };
        if !is_w(paragraph.document().root_element(), "ftr")
            || child_w(cell, "tcPr").and_then(|pr| child_w(pr, "vAlign"))
                .and_then(|align| attr_w(align, "val")) != Some("center")
            || !child_w(paragraph, "pPr").and_then(|pr| child_w(pr, "rPr"))
                .is_some_and(|mark| child_w(mark, "sz").is_some())
        {
            return;
        }

        let mut sizes = paragraph.children().filter(|run| is_w(*run, "r")).filter_map(|run| {
            child_w(run, "t").filter(|text| text.text().is_some_and(|s| !s.trim().is_empty()))?;
            Some(child_w(run, "rPr").and_then(|pr| last_child_w(pr, "sz"))
                .and_then(|size| int_attr(Some(size), "val")))
        });
        let Some(Some(size)) = sizes.next() else {
            return;
        };
        if size <= 0 || !sizes.all(|other| other == Some(size)) {
            return;
        }
        if let Some(mark) = &mut props.p_mark_rpr {
            // Vertically centered footer labels use the visible text's size
            // when the closing mark comes from a larger run style.
            mark.size_pt = mark.size_pt.min(size as f64 / 2.0);
        }
    }

    pub fn resolve_paragraph(
        &self,
        p_el: Node,
        table_style_id: Option<&str>,
        table_cnf: Option<&HashMap<String, bool>>,
    ) -> PPr {
        BALANCE_EAST_ASIA_SPACES.with(|c| c.set(self.is_balance_east_asia_spaces()));
        let pprs: Vec<_> = p_el.children().filter(|c| is_w(*c, "pPr"))
            .map(|node| (node, PPrPatch::from_node(node, &self.theme)))
            .collect();
        let style_id = pprs
            .iter()
            .rev()
            .find_map(|(node, _)| last_child_w(*node, "pStyle").and_then(|n| attr_w(n, "val")))
            .map(str::to_owned)
            .or_else(|| self.default_p_style.clone());

        // Preserve the requested ID for outline and field consumers even when the
        // style part omits it. Formatting falls back to the default paragraph style.
        let formatting_style = style_id.as_deref().and_then(|id| {
            match self.lookup_style(id, Some(StyleKind::Paragraph)) {
                Some(style) => Some(style.id.as_str()),
                // An undefined style in a running story preserves the docDefaults
                // line-box geometry used to reserve the page's text area, while a
                // mismatched character/table style falls back to the default paragraph style.
                None if self.lookup_style(id, None).is_none()
                    && p_el.ancestors().any(|node| is_w(node, "hdr") || is_w(node, "ftr")) =>
                {
                    None
                }
                _ => self.default_p_style.as_deref(),
            }
        });
        let has_cnf = table_cnf.map(|m| !m.is_empty()).unwrap_or(false);
        let suppress_style_numbering =
            pprs.iter().rev().find_map(|(_, patch)| patch.num_id) == Some(0);
        let cache_key = (
            formatting_style.map(str::to_owned),
            table_style_id.map(str::to_owned),
            suppress_style_numbering,
        );

        let mut res = if !has_cnf {
            if let Some(cached) = self.p_cache.borrow().get(&cache_key) {
                cached.clone()
            } else {
                let built = self.build_style_ppr(
                    formatting_style, table_style_id, None, suppress_style_numbering,
                );
                self.p_cache.borrow_mut().insert(cache_key, built.clone());
                built
            }
        } else {
            self.build_style_ppr(
                formatting_style, table_style_id, table_cnf, suppress_style_numbering,
            )
        };

        res.style_id = style_id;
        // Merge duplicate `<w:pPr>` children in document order so later elements
        // override earlier ones (matching MS Word recovery of producer-duplicated pPr).
        for (pn, patch) in pprs {
            let changes_list_level = (patch.num_id.is_some() && patch.num_id != res.num_id)
                || (patch.num_ilvl.is_some()
                    && patch.num_ilvl != Some(res.num_ilvl)
                    && patch.num_id.or(res.num_id).is_some_and(|id| id > 0));
            if changes_list_level {
                res.style_ind_left = false;
                res.style_ind_right = false;
                res.style_ind_fh = false;
            }
            // ECMA-376 §17.3.1.29: a character style (`w:rStyle`) inside `<w:pPr><w:rPr>`
            // formats the paragraph mark (`p_mark_rpr`) before direct `<w:pPr><w:rPr>` overrides.
            if let Some(rsid) = last_child_w(pn, "rPr")
                .and_then(|rpr| last_child_w(rpr, "rStyle"))
                .and_then(|rs| attr_w(rs, "val"))
            {
                let mut mdict = res.p_mark_rpr.clone().unwrap_or_else(|| res.rpr.clone());
                let inherited_bold = mdict.bold;
                let inherited_complex_bold = mdict.complex.bold;
                for rst in self.style_chain(Some(rsid)) {
                    if let Some(ref rp) = rst.rpr {
                        rp.apply(&mut mdict);
                    }
                }
                mdict.bold |= inherited_bold;
                if mdict.complex.bold == Some(false) {
                    mdict.complex.bold = inherited_complex_bold;
                }
                res.p_mark_rpr = Some(mdict);
            }
            patch.apply(&mut res);
            if let Some(div_id) = last_child_w(pn, "divId").and_then(|n| attr_w(n, "val"))
                && let Some(&(ml, mr)) = self.div_margins.get(div_id)
            {
                res.ind_left_pt += ml;
                res.ind_right_pt += mr;
            }
        }
        // Word's Transitional left/right values follow the paragraph
        // direction, as do start/end. Resolve after applying the full cascade.
        let alignment = match res.align.as_str() {
            "left" | "start" => Some(if res.bidi { "right" } else { "left" }),
            "right" | "end" => Some(if res.bidi { "left" } else { "right" }),
            _ => None,
        };
        if let Some(alignment) = alignment {
            res.align = alignment.to_string();
        }
        let auto_pt = if self.settings.dont_use_html_autospacing {
            5.0
        } else {
            14.0
        };
        // ECMA-376 Part 1 §17.3.1.33: automatic spacing takes precedence
        // over explicit spacing in both twips and line units.
        if res.before_auto {
            res.space_before_pt = auto_pt;
        }
        if res.after_auto {
            let ends_cell = p_el.parent().is_some_and(|cell| is_w(cell, "tc"))
                && !p_el.next_siblings().skip(1).any(|node| node.is_element());
            // HTML-style spacing after the final paragraph stays inside the cell.
            // Resolve its em in the paragraph style, before direct run formatting.
            let after_pt = if ends_cell && !self.settings.dont_use_html_autospacing {
                res.rpr.size_pt
            } else {
                auto_pt
            };
            res.space_after_pt = after_pt;
        }
        if res.p_mark_rpr.is_none() {
            res.p_mark_rpr = Some(res.rpr.clone());
        }
        let mark = res.p_mark_rpr.as_ref().unwrap_or(&res.rpr);
        let character_pt = mark.size_pt;
        let line_pt = if res.space_before_lines.is_some() || res.space_after_lines.is_some() {
            let metrics = crate::metrics::get_font_metrics(Some(&mark.font), mark.bold, mark.italic);
            Some(metrics.word_single_ratio * mark.size_pt)
        } else {
            None
        };
        res.resolve_character_unit_indents(character_pt);
        if let Some(line_pt) = line_pt {
            res.resolve_line_unit_spacing(line_pt, false);
        }
        res.apply_rule_line_spacing(p_el);
        self.fit_footer_table_end_mark(p_el, &mut res);
        Self::fit_centered_footer_cell_mark(p_el, &mut res);
        // ECMA-376 §22.1.2.77-78: when a bare `<m:oMath>` is the sole visible
        // content of a non-list body paragraph without explicit directional
        // alignment, MS Word promotes it to a centered display equation.
        if res.num_id.is_none()
            && !matches!(res.align.as_str(), "right" | "center")
            && is_sole_visible_body_omath(p_el)
        {
            let explicit_dir_jc = p_el
                .children()
                .filter(|c| is_w(*c, "pPr"))
                .filter_map(|ppr| last_child_w(ppr, "jc"))
                .last()
                .and_then(|j| attr_w(j, "val"))
                .is_some_and(|v| matches!(v, "left" | "start" | "right" | "end"));
            if !explicit_dir_jc {
                res.align = "center".to_string();
                res.ind_first_pt = 0.0;
            }
        }
        res
    }

    fn build_style_ppr(
        &self,
        style_id: Option<&str>,
        table_style_id: Option<&str>,
        table_cnf: Option<&HashMap<String, bool>>,
        suppress_style_numbering: bool,
    ) -> PPr {
        let mut res = self.base_ppr();
        if let Some(tsid) = table_style_id {
            let chain = self.style_chain(Some(tsid));
            // Apply whole-table formatting across the entire table-style inheritance
            // chain before conditional `tblStylePr` overrides so a derived style's
            // base properties do not clobber a parent style's conditional region.
            for tst in &chain {
                if let Some(ref pp) = tst.ppr {
                    pp.apply(&mut res);
                }
                if let Some(ref rp) = tst.rpr {
                    rp.apply(&mut res.rpr);
                }
            }
            if let Some(cnf) = table_cnf {
                for tsp in table_regions(&chain, cnf) {
                    if let Some(ref pp) = tsp.ppr {
                        pp.apply(&mut res);
                    }
                    if let Some(ref rp) = tsp.rpr {
                        rp.apply(&mut res.rpr);
                    }
                }
            }
        }
        for pst in self.style_chain(style_id) {
            if let Some(ref pp) = pst.ppr {
                let changes_list_level = (pp.num_id.is_some() && pp.num_id != res.num_id)
                    || (pp.num_ilvl.is_some()
                        && pp.num_ilvl != Some(res.num_ilvl)
                        && pp.num_id.or(res.num_id).is_some_and(|id| id > 0));
                if changes_list_level {
                    res.style_ind_left = false;
                    res.style_ind_right = false;
                    res.style_ind_fh = false;
                }
                // Cancelling inherited numbering also removes start indents
                // from its derived styles. Keep the indent on the style that
                // selects the list, as well as direct paragraph formatting.
                let inherits_numbering = pp.num_id.is_none() && res.num_id.is_some_and(|id| id > 0);
                pp.apply_with_start_indent(
                    &mut res,
                    !suppress_style_numbering || !inherits_numbering,
                );
                if res.num_id.is_some_and(|id| id > 0) {
                    res.style_ind_left |= pp.ind_left_pt.is_some();
                    res.style_ind_right |= pp.ind_right_pt.is_some();
                    let sets_fh = pp.ind_hanging_pt.is_some() || pp.ind_first_pt.is_some();
                    res.style_ind_fh |= sets_fh;
                    res.list_style_ind_fh |= sets_fh;
                }
            }
            if let Some(ref rp) = pst.rpr {
                rp.apply(&mut res.rpr);
            }
        }
        // ECMA-376 §17.7.2: when a table cell paragraph uses the default paragraph style
        // (`Normal`/`Standard`/`BodyText`), explicit default run properties in non-Word
        // `styles.xml` (such as `color="000000"` or `b="0"`) must not clobber conditional
        // `tblStylePr` (`firstRow`, `lastRow`, `firstCol`, `band*`, corner cells) run visuals.
        let is_default_p = style_id.is_some() && style_id == self.default_p_style.as_deref();
        if is_default_p {
            if let (Some(tsid), Some(cnf)) = (table_style_id, table_cnf) {
                let chain = self.style_chain(Some(tsid));
                for tsp in table_regions(&chain, cnf) {
                    if let Some(ref rp) = tsp.rpr {
                        if let Some(v) = rp.bold {
                            res.rpr.bold = v;
                        }
                        if let Some(v) = rp.italic {
                            res.rpr.italic = v;
                        }
                        if let Some(ref v) = rp.color {
                            res.rpr.color = v.clone();
                        }
                        if let Some(v) = rp.caps {
                            res.rpr.caps = v;
                        }
                        if let Some(v) = rp.small_caps {
                            res.rpr.small_caps = v;
                        }
                        if let Some(v) = rp.underline {
                            res.rpr.underline = v;
                        }
                        if let Some(v) = rp.double_underline {
                            res.rpr.double_underline = v;
                        }
                        if let Some(v) = rp.strike {
                            res.rpr.strike = v;
                        }
                        if let Some(ref v) = rp.bg {
                            res.rpr.bg = v.clone();
                        }
                    }
                }
            }
        }
        res
    }

    fn expands_japanese_grid_tracking(&self, run: Node, style: &RPr) -> bool {
        if style.tracking_pt <= 0.0 || style.rtl || style.complex.force == Some(true) {
            return false;
        }
        let script = style.east_asia_language.as_deref().and_then(Theme::ea_script_for_lang)
            .or_else(|| {
                self.settings.theme_east_asia_language.as_deref().and_then(Theme::ea_script_for_lang)
            });
        if script != Some("Jpan")
            || !onoff(child_w(run, "rPr").and_then(|props| child_w(props, "snapToGrid")), true)
            || !run.children().filter(|node| is_w(*node, "t")).filter_map(|node| node.text())
                .flat_map(str::chars).any(crate::metrics::world_cjk_character)
        {
            return false;
        }
        let Some(paragraph) = run.ancestors().find(|node| is_w(*node, "p")) else {
            return false;
        };
        let Some(body_block) = paragraph.ancestors().find(|node| {
            node.parent().is_some_and(|parent| is_w(parent, "body"))
                && (is_w(*node, "p") || is_w(*node, "tbl"))
        }) else {
            return false;
        };
        let section = body_block.next_siblings().find_map(|block| {
            if is_w(block, "sectPr") {
                Some(block)
            } else {
                child_w(block, "pPr").and_then(|props| child_w(props, "sectPr"))
            }
        });
        let has_character_grid = section.and_then(|section| child_w(section, "docGrid")).is_some_and(|grid| {
            attr_w(grid, "type").is_some_and(|kind| kind.eq_ignore_ascii_case("linesAndChars"))
                && int_attr(Some(grid), "charSpace").is_some_and(|delta| delta > 0)
        });
        if !has_character_grid {
            return false;
        }
        let table_style = if let Some(table) = paragraph.ancestors().find(|node| is_w(*node, "tbl")) {
            let (style, chain) = self.resolve_table_style_chain(table);
            // Conditional cell formatting is resolved by the table layout. Skip
            // this expansion when those regions also control grid snapping.
            if chain.iter().flat_map(|style| &style.tbl_style_prs).any(|region| {
                region.ppr.as_ref().is_some_and(|props| props.snap_to_grid.is_some())
            }) {
                return false;
            }
            style
        } else {
            None
        };
        self.resolve_paragraph(paragraph, table_style.as_deref(), None).snap_to_grid
    }

    pub fn resolve_run(&self, r_el: Node, para_rpr: &RPr) -> RPr {
        let mut res = para_rpr.clone();
        for rpr in r_el.children().filter(|c| is_w(*c, "rPr")) {
            if let Some(rsid) = last_child_w(rpr, "rStyle").and_then(|n| attr_w(n, "val")) {
                for rst in self.style_chain(Some(rsid)) {
                    if let Some(ref rp) = rst.rpr {
                        rp.apply(&mut res);
                    }
                }
                // A false character style value leaves the inherited weight in
                // place. Keep the existing behavior for true style values.
                res.bold |= para_rpr.bold;
                if res.complex.bold == Some(false) {
                    res.complex.bold = para_rpr.complex.bold;
                }
            }
            RPrPatch::from_node(rpr, &self.theme).apply(&mut res);
        }
        if !res.rtl && res.complex.force != Some(true) && crate::metrics::has_active_embedded_fonts()
            && r_el.children().all(|node| !node.is_element() || is_w(node, "rPr") || is_w(node, "t"))
        {
            let mut chars = r_el.children().filter(|node| is_w(*node, "t"))
                .filter_map(|node| node.text()).flat_map(str::chars).filter(|ch| !ch.is_whitespace());
            if let (Some(ch), None) = (chars.next(), chars.next())
                && let Some(family) = crate::metrics::embedded_marker_fallback(
                    res.marker_face(), res.bold, res.italic, ch,
                )
            {
                // This run has one visible glyph. Do not reselect the
                // missing face during the later Latin slot split.
                res.font = family.to_owned();
                res.high_ansi_font = None;
            }
        }
        // ECMA-376 §17.15.3.2 (`balanceSingleByteDoubleByteWidth`) in Chinese
        // layouts (`zh-*`): runs of 2+ consecutive ASCII spaces expand to half
        // of an ideographic em (`0.50em`). Skip the first run of an ordinary
        // grid-snapped body paragraph where the line-grid leading-space handler
        // already balances the prefix.
        if self.is_balance_east_asia_spaces()
            && res.tracking_pt.abs() < 0.05
            && res.text_scale_pct == 100
            && !res.rtl
            && !res.underline
            && !res.strike
            && res.highlight.is_none()
            && res.bg.is_none()
            && r_el
                .children()
                .all(|c| !c.is_element() || is_w(c, "rPr") || is_w(c, "t"))
        {
            let mut space_count = 0usize;
            let mut all_ascii_spaces = true;
            for t in r_el.children().filter(|c| is_w(*c, "t")) {
                if let Some(txt) = t.text() {
                    if txt.bytes().all(|b| b == b' ') {
                        space_count += txt.len();
                    } else {
                        all_ascii_spaces = false;
                        break;
                    }
                }
            }
            if all_ascii_spaces && space_count >= 2 {
                let has_prev_visible = r_el.prev_siblings().skip(1).any(|sib| {
                    sib.is_element()
                        && (is_w(sib, "r")
                            || is_w(sib, "hyperlink")
                            || is_w(sib, "sdt")
                            || is_w(sib, "fldSimple")
                            || is_w(sib, "ins")
                            || is_w(sib, "smartTag")
                            || crate::xml_util::is_m(sib, "oMath")
                            || crate::xml_util::is_m(sib, "oMathPara"))
                });
                let in_non_body_grid = r_el.ancestors().skip(1).any(|anc| {
                    is_w(anc, "tc")
                        || is_w(anc, "hdr")
                        || is_w(anc, "ftr")
                        || is_w(anc, "footnote")
                        || is_w(anc, "endnote")
                });
                let para_snap_disabled = r_el.parent().is_some_and(|p| {
                    is_w(p, "p")
                        && p.children()
                            .filter(|c| is_w(*c, "pPr"))
                            .filter_map(|ppr| last_child_w(ppr, "snapToGrid"))
                            .last()
                            .is_some_and(|sg| !onoff(Some(sg), true))
                });
                if has_prev_visible || in_non_body_grid || para_snap_disabled {
                    let base_ms = crate::metrics::canonical_ms_family(Some(&res.font));
                    let base_sp_ratio: f64 =
                        if base_ms.contains("Courier") || base_ms.contains("Consolas") {
                            0.60
                        } else if base_ms.contains("Arial") || base_ms.contains("Helvetica") {
                            0.278
                        } else if base_ms.contains("Calibri") {
                            0.226
                        } else {
                            0.25
                        };
                    if base_sp_ratio < 0.49 {
                        // Use positive tracking (emitted as zero-glyph `#h(...)`) for
                        // short/medium space gaps so oversized space glyphs never create
                        // artificial line-box overlaps, while keeping scaled breakable
                        // space glyphs for very long (>34 spaces) line-wrapping leaders.
                        if space_count <= 34 {
                            res.tracking_pt = (0.50 - base_sp_ratio) * res.size_pt;
                        } else {
                            res.text_scale_pct = ((0.50 / base_sp_ratio) * 100.0).round() as u16;
                        }
                    }
                }
            }
        }
        if res.rtl || res.complex.force == Some(true) {
            res.apply_complex_script_style(self.theme.declared_fonts.as_ref());
            if let Some(alt) = self.resolve_font_alt(&res.font) {
                res.font = alt.to_owned();
            }
            if let Some(fallback) = crate::metrics::open_arabic_coverage_font(
                &res.font,
                r_el.children()
                    .filter(|node| is_w(*node, "t"))
                    .filter_map(|node| node.text())
                    .flat_map(str::chars),
            ) {
                res.font = fallback.to_owned();
            }
            // Apply an Arabic fallback for the document's body face. Individual
            // font overrides in mixed-script documents retain their own mapping.
            let body_complex_font = self.doc_rpr.as_ref().and_then(|patch| patch.complex.font.as_deref());
            if body_complex_font.is_some_and(|font| font.eq_ignore_ascii_case(&res.font))
                && r_el.children()
                    .filter(|node| is_w(*node, "t"))
                    .filter_map(|node| node.text())
                    .flat_map(str::chars)
                    .any(crate::metrics::is_arabic_body_letter)
                && let Some(fallback) = crate::metrics::open_arabic_body_font(&res.font)
            {
                res.font = fallback.to_owned();
            }
        } else if let Some(alt) = self.resolve_font_alt(&res.font) {
            res.font = alt.to_owned();
        }
        if let Some(face) = res.east_asia_font.as_deref()
            && let Some(alt) = self.resolve_font_alt(face)
        {
            res.east_asia_font = Some(alt.to_owned());
        }
        if !res.rtl
            && res.vert_align.is_none()
            && let Some(face) = res.east_asia_font.as_deref()
        {
            let size = crate::metrics::japanese_glyph_box_size(face, res.size_pt);
            let mut chars = r_el.children()
                .filter(|node| is_w(*node, "t"))
                .filter_map(|node| node.text())
                .flat_map(str::chars)
                .filter(|ch| !ch.is_whitespace())
                .peekable();
            if size != res.size_pt && chars.peek().is_some()
                && chars.all(crate::metrics::world_cjk_character)
            {
                res.size_pt = size;
            }
        }
        if self.expands_japanese_grid_tracking(r_el, &res) {
            // Word applies the expansion at both edges of an East Asian grid character.
            // The section pitch is added separately when the run is laid out.
            res.tracking_pt *= 2.0;
            res.grid_tracking_doubled = true;
        }
        res
    }

    pub fn resolve_table_style_chain(&self, tbl_el: Node) -> (Option<String>, Vec<&StyleDef>) {
        let sid = child_w(tbl_el, "tblPr")
            .and_then(|tp| child_w(tp, "tblStyle"))
            .and_then(|ts| attr_w(ts, "val"))
            .map(|s| s.to_string())
            .or_else(|| self.default_tbl_style.clone());
        let chain = self.style_chain(sid.as_deref());
        (sid, chain)
    }
}

#[allow(dead_code)]
pub fn _keep_is_ns_used(n: Node) -> bool {
    is_ns(n, A_NS, "x")
}

/// Returns `true` when `p_el` is a direct `<w:body>` paragraph whose sole visible
/// content is a single bare `<m:oMath>` (no `<m:oMathPara>`, no non-empty text,
/// tabs, breaks, drawings, symbols, or fields).
pub(crate) fn is_sole_visible_body_omath(p_el: Node) -> bool {
    if !is_w(p_el, "p") || !p_el.parent().is_some_and(|parent| is_w(parent, "body")) {
        return false;
    }
    let mut omath_count = 0usize;
    for child in p_el.children().filter(|c| c.is_element()) {
        if crate::xml_util::is_m(child, "oMathPara") {
            return false;
        }
        if crate::xml_util::is_m(child, "oMath") {
            omath_count += 1;
            if omath_count > 1 {
                return false;
            }
            continue;
        }
        if is_w(child, "pPr")
            || is_w(child, "bookmarkStart")
            || is_w(child, "bookmarkEnd")
            || is_w(child, "proofErr")
            || is_w(child, "permStart")
            || is_w(child, "permEnd")
            || is_w(child, "commentRangeStart")
            || is_w(child, "commentRangeEnd")
        {
            continue;
        }
        if is_w(child, "r") {
            let has_visible = child.descendants().any(|d| {
                (is_w(d, "t") && !d.text().unwrap_or("").is_empty())
                    || is_w(d, "tab")
                    || is_w(d, "br")
                    || is_w(d, "cr")
                    || is_w(d, "drawing")
                    || is_w(d, "pict")
                    || is_w(d, "object")
                    || is_w(d, "sym")
                    || is_w(d, "fldChar")
                    || is_w(d, "instrText")
            });
            if !has_visible {
                continue;
            }
        }
        return false;
    }
    omath_count == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_symbol_bullet_uses_the_inherited_mark_family() {
        let source = format!(
            r#"<w:abstractNum xmlns:w="{ns}">
                <w:multiLevelType w:val="multilevel"/>
                <w:lvl w:ilvl="0">
                    <w:numFmt w:val="bullet"/>
                    <w:lvlText w:val="&#xF0B7;"/>
                    <w:rPr><w:rFonts w:ascii="Symbol" w:hAnsi="Symbol"/></w:rPr>
                </w:lvl>
                <w:lvl w:ilvl="1"><w:numFmt w:val="decimal"/></w:lvl>
            </w:abstractNum>"#,
            ns = crate::xml_util::W_NS,
        );
        let xml = Document::parse(&source).unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let level = child_w(xml.root_element(), "lvl").unwrap();
        let patch = RPrPatch::from_node(child_w(level, "rPr").unwrap(), &styles.theme);
        for (font, expected) in [("Corbel", "Calibri"), ("Aptos", "Symbol")] {
            let mut mark = styles.base_rpr();
            mark.font = font.into();
            patch.apply(&mut mark);
            assert_eq!(mark.font, expected);
        }
    }

    #[test]
    fn wrapped_rule_leaves_room_for_the_paragraph_mark() {
        let source = format!(
            r#"<w:body xmlns:w="{w}" xmlns:wp="{WP_NS}" xmlns:a="{A_NS}" xmlns:wps="{WPS_NS}">
                <w:p><w:r><w:drawing><wp:anchor>
                    <wp:positionV relativeFrom="paragraph"><wp:posOffset>254000</wp:posOffset></wp:positionV>
                    <wp:extent cx="12700" cy="25400"/>
                    <wp:wrapTopAndBottom distB="12700"/>
                    <a:graphic><a:graphicData><wps:wsp><wps:spPr>
                        <a:xfrm><a:ext cx="1270000" cy="12700"/></a:xfrm>
                        <a:custGeom><a:pathLst><a:path>
                            <a:moveTo><a:pt x="0" y="0"/></a:moveTo>
                            <a:lnTo><a:pt x="1270000" y="0"/></a:lnTo>
                        </a:path></a:pathLst></a:custGeom>
                    </wps:spPr></wps:wsp></a:graphicData></a:graphic>
                </wp:anchor></w:drawing></w:r></w:p>
            </w:body>"#,
            w = crate::xml_util::W_NS,
        );
        let xml = Document::parse(&source).unwrap();
        let paragraph = xml.root_element().first_element_child().unwrap();
        let styles = StyleResolver::new(&HashMap::new());
        let plain = styles.base_ppr();
        let mark = &plain.rpr;
        let (_, pitch) = crate::metrics::compute_typst_leading(
            Some(&mark.font), mark.size_pt, None, None, mark.bold, mark.italic,
        );

        let paragraph = styles.resolve_paragraph(paragraph, None, None);
        assert_eq!(paragraph.line_rule.as_deref(), Some("exact"));
        assert!((paragraph.line_val.unwrap() / 20.0 - (pitch + 23.0)).abs() < 1e-6);
    }

    #[test]
    fn inline_horizontal_rule_leaves_room_for_the_paragraph_mark() {
        let resolver = StyleResolver::new(&HashMap::new());
        for (height, needs_descent) in [(0, true), (6_350, false)] {
            let source = format!(
                r#"<w:body {W_NS_DECL} xmlns:wp="{WP_NS}" xmlns:a="{A_NS}" xmlns:wps="{WPS_NS}">
                    <w:p><w:pPr><w:spacing w:after="120" w:line="168"/></w:pPr>
                        <w:r><w:drawing><wp:inline>
                            <wp:extent cx="1270000" cy="{height}"/>
                            <a:graphic><a:graphicData><wps:wsp><wps:spPr>
                                <a:prstGeom prst="line"/><a:noFill/>
                                <a:ln w="12700"><a:solidFill><a:srgbClr val="000000"/></a:solidFill></a:ln>
                            </wps:spPr></wps:wsp></a:graphicData></a:graphic>
                        </wp:inline></w:drawing></w:r>
                    </w:p>
                </w:body>"#
            );
            let doc = Document::parse(&source).unwrap();
            let paragraph = doc.root_element().first_element_child().unwrap();
            let properties = resolver.resolve_paragraph(paragraph, None, None);
            assert_eq!(properties.space_after_pt > 6.0, needs_descent);
            assert_eq!(properties.line_val, Some(168.0));
        }
    }

    const W_NS_DECL: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;

    #[test]
    fn character_indents_use_the_paragraph_mark_em() {
        let styles = format!(r#"<w:styles {W_NS_DECL}>
            <w:style w:type="paragraph" w:styleId="Body"><w:pPr>
            <w:ind w:firstLine="883" w:firstLineChars="200" w:leftChars="125"/>
            </w:pPr><w:rPr><w:sz w:val="24"/></w:rPr></w:style>
        </w:styles>"#);
        let resolver = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), styles.into_bytes())]));
        let cases = [
            ("", (12.5, 0.0, 20.0, 0.0)),
            (r#"<w:ind w:left="800" w:firstLine="0"/>"#, (12.5, 0.0, 20.0, 0.0)),
            (r#"<w:ind w:left="800" w:leftChars="0" w:firstLine="0" w:firstLineChars="0"/>"#,
                (40.0, 0.0, 0.0, 0.0)),
            (r#"<w:ind w:startChars="-50" w:leftChars="800" w:endChars="125" w:hangingChars="125"/>"#,
                (-5.0, 12.5, 0.0, 12.5)),
            (r#"<w:ind w:rightChars="200" w:firstLineChars="300" w:hangingChars="100"/>"#,
                (12.5, 20.0, 0.0, 10.0)),
        ];
        for (direct, expected) in cases {
            let xml = format!(r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="Body"/>{direct}
                <w:rPr><w:sz w:val="20"/></w:rPr>
                </w:pPr><w:r><w:rPr><w:sz w:val="60"/></w:rPr><w:t>Example</w:t></w:r>
                </w:p>"#);
            let doc = Document::parse(&xml).unwrap();
            let para = resolver.resolve_paragraph(doc.root_element(), None, None);
            assert_eq!((para.ind_left_pt, para.ind_right_pt, para.ind_first_pt, para.ind_hanging_pt), expected);
        }
    }

    #[test]
    fn theme_colors_override_cached_rgb_in_text_shading_and_borders() {
        let theme = parse_theme(&HashMap::new());
        let xml = format!(
            r#"<w:rPr {W_NS_DECL}>
                <w:color w:val="FF0000" w:themeColor="light1" w:themeShade="80"/>
                <w:shd w:val="clear" w:fill="FF0000" w:themeFill="dark1" w:themeFillTint="80"/>
                <w:top w:val="single" w:color="FF0000" w:themeColor="accent1"
                    w:themeTint="00" w:themeShade="00"/>
            </w:rPr>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let root = doc.root_element();
        let props = RPrPatch::from_node(root, &theme);
        assert_eq!(props.color.flatten().as_deref(), Some("#808080"));
        assert_eq!(props.bg.flatten().as_deref(), Some("#7F7F7F"));
        let border = parse_border_node(child_w(root, "top").unwrap(), &theme.colors);
        assert_eq!(border.color, "#FFFFFF");
    }

    #[test]
    fn theme_tint_uses_byte_hsl_and_preserves_identity() {
        let xml = format!(
            r#"<w:tcPr {W_NS_DECL}>
                <w:shd w:themeFill="accent1" w:themeFillTint="33"/>
                <w:shd w:themeFill="accent1" w:themeFillTint="FF"/>
                <w:shd w:themeFill="accent1" w:themeFillShade="00"/>
            </w:tcPr>"#
        );
        let colors = HashMap::from([("accent1".to_owned(), "#4F81BD".to_owned())]);
        let doc = Document::parse(&xml).unwrap();
        let fills: Vec<_> = doc.root_element().children().filter(Node::is_element)
            .map(|n| shading_fill(n, &colors).unwrap()).collect();
        assert_eq!(fills, ["#DBE5F1", "#4F81BD", "#000000"]);
    }

    #[test]
    fn unknown_theme_color_uses_serialized_rgb() {
        let xml = format!(
            r#"<w:rPr {W_NS_DECL}>
                <w:color w:val="112233" w:themeColor="none"/>
                <w:shd w:fill="445566" w:themeFill="unknown"/>
            </w:rPr>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let props = RPrPatch::from_node(doc.root_element(), &parse_theme(&HashMap::new()));
        assert_eq!(props.color.flatten().as_deref(), Some("#112233"));
        assert_eq!(props.bg.flatten().as_deref(), Some("#445566"));
    }

    #[test]
    fn line_unit_paragraph_gaps_follow_style_and_auto_spacing() {
        let styles = format!(r#"<w:styles {W_NS_DECL}>
            <w:style w:type="paragraph" w:styleId="Body"><w:pPr>
            <w:spacing w:beforeLines="50" w:afterLines="25"/>
            </w:pPr></w:style>
        </w:styles>"#);
        let resolver = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), styles.into_bytes())]));
        let xml = format!(r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="Body"/>
            <w:snapToGrid w:val="0"/><w:spacing w:before="300" w:after="240" w:afterAutospacing="1"/>
            </w:pPr></w:p>"#);
        let doc = Document::parse(&xml).unwrap();
        let mut para = resolver.resolve_paragraph(doc.root_element(), None, None);
        assert!(!para.snap_to_grid);
        para.resolve_line_unit_spacing(15.6, true);
        assert_eq!(para.space_before_pt, 7.8);
        assert_eq!(para.space_after_pt, 14.0);
    }

    #[test]
    fn transitional_character_pair_preserves_the_twip_continuation_indent() {
        let resolver = StyleResolver::new(&HashMap::new());
        for (left_attribute, expected_first) in [("leftChars", 15.0), ("startChars", 0.12)] {
            let xml = format!(r#"<w:p {W_NS_DECL}><w:pPr>
                <w:ind w:left="598" w:{left_attribute}="125" w:hanging="298" w:hangingChars="124"/>
                <w:rPr><w:sz w:val="24"/></w:rPr>
                </w:pPr></w:p>"#);
            let doc = Document::parse(&xml).unwrap();
            let para = resolver.resolve_paragraph(doc.root_element(), None, None);
            assert!((para.ind_left_pt - para.ind_hanging_pt - expected_first).abs() < 0.001);
        }
    }

    #[test]
    fn paired_line_unit_gaps_preserve_twips_without_a_section_grid() {
        let resolver = StyleResolver::new(&HashMap::new());
        let xml = format!(r#"<w:p {W_NS_DECL}><w:pPr>
            <w:spacing w:before="120" w:beforeLines="0" w:after="96" w:afterLines="40" w:line="480"/>
            <w:rPr><w:sz w:val="28"/></w:rPr>
            </w:pPr></w:p>"#);
        let doc = Document::parse(&xml).unwrap();
        let mut para = resolver.resolve_paragraph(doc.root_element(), None, None);
        assert_eq!((para.space_before_pt, para.space_after_pt), (6.0, 4.8));
        para.resolve_line_unit_spacing(15.6, true);
        assert!((para.space_after_pt - 6.24).abs() < 0.001);
    }

    #[test]
    fn equivalent_character_first_line_does_not_discard_cached_twips() {
        let resolver = StyleResolver::new(&HashMap::new());
        let cases = [
            (r#"w:firstLineChars="200" w:firstLine="643""#, 32.15),
            (r#"w:firstLineChars="134" w:firstLine="429""#, 21.45),
            (r#"w:firstLineChars="131" w:firstLine="419""#, 20.95),
            (r#"w:firstLineChars="200" w:firstLine="883""#, 32.0),
            (r#"w:firstLineChars="1""#, 0.16),
        ];
        for (indent, expected) in cases {
            let xml = format!(r#"<w:p {W_NS_DECL}><w:pPr>
                <w:ind {indent}/><w:rPr><w:sz w:val="32"/></w:rPr>
                </w:pPr></w:p>"#);
            let doc = Document::parse(&xml).unwrap();
            let para = resolver.resolve_paragraph(doc.root_element(), None, None);
            assert!((para.ind_first_pt - expected).abs() < 0.001);
        }
    }

    #[test]
    fn line_number_suppression_can_be_inherited_and_overridden_directly() {
        let styles = format!(r#"<w:styles {W_NS_DECL}>
            <w:style w:type="paragraph" w:styleId="Base"><w:pPr><w:suppressLineNumbers/></w:pPr></w:style>
            <w:style w:type="paragraph" w:styleId="Child"><w:basedOn w:val="Base"/></w:style>
        </w:styles>"#);
        let resolver = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), styles.into_bytes())]));
        for (direct, expected) in [("", true), (r#"<w:suppressLineNumbers w:val="0"/>"#, false)] {
            let para = format!(r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="Child"/>{direct}</w:pPr></w:p>"#);
            let doc = Document::parse(&para).unwrap();
            assert_eq!(resolver.resolve_paragraph(doc.root_element(), None, None).suppress_line_numbers, expected);
        }
    }

    #[test]
    fn text_frame_keeps_its_inherited_vertical_anchor_when_wrap_is_overridden() {
        let styles = format!(r#"<w:styles {W_NS_DECL}>
            <w:style w:type="paragraph" w:styleId="Framed"><w:pPr>
            <w:framePr w:vAnchor="text" w:wrap="around"/></w:pPr></w:style>
        </w:styles>"#);
        let resolver = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), styles.into_bytes())]));
        for (direct, wraps) in [("", true), (r#"<w:framePr w:wrap="none"/>"#, false)] {
            let para = format!(r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="Framed"/>{direct}</w:pPr></w:p>"#);
            let doc = Document::parse(&para).unwrap();
            let frame = resolver.resolve_paragraph(doc.root_element(), None, None).frame.unwrap();
            assert_eq!(frame.vertical_anchor.as_deref(), Some("text"));
            assert_eq!(frame.wraps_at_text(), wraps);
        }
    }

    #[test]
    fn derived_paragraph_style_inherits_unset_latin_font_slot() {
        let xml = format!(r#"<w:styles {W_NS_DECL}>
            <w:style w:type="paragraph" w:styleId="Parent"><w:rPr>
                <w:rFonts w:ascii="Garamond" w:hAnsi="Garamond"/>
            </w:rPr></w:style>
            <w:style w:type="paragraph" w:styleId="Child"><w:basedOn w:val="Parent"/>
                <w:rPr><w:rFonts w:cs="Arial" w:eastAsia="Calibri"/></w:rPr>
            </w:style></w:styles>"#);
        let parts = HashMap::from([("word/styles.xml".to_owned(), xml.into_bytes())]);
        let resolver = StyleResolver::new(&parts);
        let xml = format!(r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="Child"/></w:pPr></w:p>"#);
        let doc = Document::parse(&xml).unwrap();
        let face = resolver.resolve_paragraph(doc.root_element(), None, None).rpr;
        assert_eq!(face.font, "Garamond");
        assert_eq!(face.complex.font.as_deref(), Some("Arial"));
        assert_eq!(face.east_asia_font.as_deref(), Some("Calibri"));
    }

    #[test]
    fn paragraph_default_prefers_explicit_style_then_normal_id_then_name() {
        for (extra, expected, size) in [
            ("", "Standard", 14.0),
            (r#"<w:style w:styleId="Normal"><w:rPr><w:sz w:val="20"/></w:rPr></w:style>"#, "Normal", 10.0),
            (r#"<w:style w:styleId="Body" w:default="true"><w:rPr><w:sz w:val="22"/></w:rPr></w:style>"#, "Body", 11.0),
        ] {
            let xml = format!(r#"<w:styles {W_NS_DECL}>
                <w:style w:styleId="Character" w:type="character"><w:name w:val="Normal"/></w:style>
                <w:style w:type="paragraph" w:styleId="Standard"><w:name w:val="Normal"/>
                    <w:rPr><w:sz w:val="28"/></w:rPr></w:style>{extra}</w:styles>"#);
            let styles = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), xml.into_bytes())]));
            assert_eq!(styles.default_p_style.as_deref(), Some(expected));
            let p = format!(r#"<w:p {W_NS_DECL}/>"#);
            let doc = Document::parse(&p).unwrap();
            assert_eq!(styles.resolve_paragraph(doc.root_element(), None, None).rpr.size_pt, size);
        }
    }

    #[test]
    fn empty_normal_placeholder_does_not_replace_document_defaults() {
        let xml = format!(r#"<w:styles {W_NS_DECL}>
            <w:docDefaults><w:rPrDefault><w:rPr><w:sz w:val="22"/></w:rPr></w:rPrDefault></w:docDefaults>
            <w:style w:type="paragraph" w:styleId="Normal"><w:name w:val="Normal"/><w:pPr/><w:rPr/></w:style>
            <w:style w:type="paragraph" w:styleId="Text"><w:name w:val="Normal"/>
                <w:rPr><w:sz w:val="28"/></w:rPr></w:style>
        </w:styles>"#);
        let styles = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), xml.into_bytes())]));
        assert!(styles.default_p_style.is_none());
        assert_eq!(styles.normal_font_size_pt(), 11.0);
    }

    #[test]
    fn package_without_doc_defaults_uses_template_below_authored_styles() {
        let mut parts = HashMap::from([("_rels/.rels".to_owned(), b"<Relationships/>".to_vec())]);
        let base = StyleResolver::new(&parts).base_ppr();
        assert_eq!((base.rpr.font.as_str(), base.rpr.size_pt), ("Aptos", 12.0));
        assert_eq!((base.space_after_pt, base.line_val), (8.0, Some(278.0)));
        let xml = format!(r#"<w:styles {W_NS_DECL}>
            <w:style w:type="paragraph" w:styleId="BodyText"><w:pPr><w:spacing w:after="120"/></w:pPr></w:style>
            <w:style w:type="paragraph" w:styleId="FirstParagraph"><w:basedOn w:val="BodyText"/></w:style>
        </w:styles>"#);
        parts.insert("word/styles.xml".to_owned(), xml.into_bytes());
        let styles = StyleResolver::new(&parts);
        assert!(styles.default_p_style.is_none());
        let p = format!(r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="FirstParagraph"/></w:pPr></w:p>"#);
        let doc = Document::parse(&p).unwrap();
        let resolved = styles.resolve_paragraph(doc.root_element(), None, None);
        assert_eq!((resolved.rpr.size_pt, resolved.space_after_pt), (12.0, 6.0));
    }

    #[test]
    fn root_paragraph_style_inherits_doc_defaults_latin_when_only_nonlatin_set() {
        let theme = format!(r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
            <a:majorFont><a:latin typeface="Georgia"/></a:majorFont>
            <a:minorFont><a:latin typeface="Palatino Linotype"/></a:minorFont>
        </a:fontScheme></a:themeElements></a:theme>"#);
        let styles = format!(r#"<w:styles {W_NS_DECL}>
            <w:docDefaults><w:rPrDefault><w:rPr>
                <w:rFonts w:asciiTheme="minorHAnsi" w:hAnsiTheme="minorHAnsi" w:cstheme="minorBidi"/>
            </w:rPr></w:rPrDefault></w:docDefaults>
            <w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:rPr>
                <w:rFonts w:eastAsia="Times New Roman" w:cs="Arial"/>
            </w:rPr></w:style>
            <w:style w:type="paragraph" w:styleId="ThemeEaRoot"><w:rPr>
                <w:rFonts w:eastAsiaTheme="minorEastAsia" w:cs="Arial"/>
            </w:rPr></w:style>
        </w:styles>"#);
        let parts = HashMap::from([
            ("word/theme/theme1.xml".to_owned(), theme.into_bytes()),
            ("word/styles.xml".to_owned(), styles.into_bytes()),
        ]);
        let resolver = StyleResolver::new(&parts);
        for sid in ["Normal", "ThemeEaRoot"] {
            let xml = format!(r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="{sid}"/></w:pPr></w:p>"#);
            let doc = Document::parse(&xml).unwrap();
            let face = resolver.resolve_paragraph(doc.root_element(), None, None).rpr;
            assert_eq!(face.font, "Palatino Linotype");
            assert_eq!(face.complex.font.as_deref(), Some("Arial"));
        }
    }

    #[test]
    fn style_with_cs_only_rfonts_inherits_latin_font() {
        let theme = format!(r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
            <a:majorFont><a:latin typeface="Mangal"/></a:majorFont>
            <a:minorFont><a:latin typeface="Bookman Old Style"/></a:minorFont>
        </a:fontScheme></a:themeElements></a:theme>"#);
        let styles = format!(r#"<w:styles {W_NS_DECL}>
            <w:docDefaults><w:rPrDefault><w:rPr>
                <w:rFonts w:asciiTheme="minorHAnsi" w:hAnsiTheme="minorHAnsi" w:cstheme="minorBidi"/>
            </w:rPr></w:rPrDefault></w:docDefaults>
            <w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:rPr>
                <w:rFonts w:cs="Times New Roman (Body CS)"/>
            </w:rPr></w:style>
            <w:style w:type="paragraph" w:styleId="ItemTitle"><w:basedOn w:val="Normal"/><w:rPr>
                <w:rFonts w:cs="Posterama"/><w:b/>
            </w:rPr></w:style>
        </w:styles>"#);
        let parts = HashMap::from([
            ("word/theme/theme1.xml".to_owned(), theme.into_bytes()),
            ("word/styles.xml".to_owned(), styles.into_bytes()),
        ]);
        let resolver = StyleResolver::new(&parts);
        for (sid, expected_cs) in [("Normal", "Times New Roman (Body CS)"), ("ItemTitle", "Posterama")] {
            let xml = format!(r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="{sid}"/></w:pPr></w:p>"#);
            let doc = Document::parse(&xml).unwrap();
            let face = resolver.resolve_paragraph(doc.root_element(), None, None).rpr;
            assert_eq!(face.font, "Bookman Old Style");
            assert_eq!(face.complex.font.as_deref(), Some(expected_cs));
        }
    }

    #[test]
    fn linked_theme_keeps_aptos_for_latin_when_cs_font_is_explicit() {
        let theme = format!(r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
            <a:majorFont><a:latin typeface="Aptos Display"/></a:majorFont>
            <a:minorFont><a:latin typeface="Aptos"/></a:minorFont>
        </a:fontScheme></a:themeElements></a:theme>"#);
        let rels = format!(r#"<Relationships xmlns="{}">
            <Relationship Id="theme" Type="{}/theme" Target="theme/theme11.xml"/>
        </Relationships>"#, crate::xml_util::PKG_REL_NS, crate::xml_util::R_NS);
        let styles = format!(r#"<w:styles {W_NS_DECL}><w:docDefaults><w:rPrDefault><w:rPr>
            <w:rFonts w:asciiTheme="minorHAnsi" w:cs="Times New Roman"/>
        </w:rPr></w:rPrDefault></w:docDefaults></w:styles>"#);
        let parts = HashMap::from([
            ("word/theme/theme11.xml".to_owned(), theme.into_bytes()),
            ("word/_rels/document.xml.rels".to_owned(), rels.into_bytes()),
            ("word/styles.xml".to_owned(), styles.into_bytes()),
        ]);
        let resolver = StyleResolver::new(&parts);
        assert_eq!(resolver.theme.major_latin, "Aptos Display");
        assert_eq!(resolver.base_rpr().font, "Aptos");
    }

    #[test]
    fn doc_defaults_without_sz_uses_10pt_ooxml_spec() {
        let parts = HashMap::new();
        let resolver = StyleResolver::new(&parts);
        assert!((resolver.base_rpr().size_pt - 10.0).abs() < 1e-6);
    }

    #[test]
    fn complex_script_slot_accepts_non_bidi_theme_families() {
        let theme = Theme {
            has_font_scheme: true,
            major_latin: "Office Heading".to_owned(),
            minor_latin: "Office Body".to_owned(),
            minor_ea_default: Some("East Asian Body".to_owned()),
            ..super::parse_theme(&HashMap::new())
        };
        for (reference, expected) in [
            ("majorHAnsi", "Office Heading"),
            ("minorAscii", "Office Body"),
            ("minorEastAsia", "East Asian Body"),
            ("majorEastAsia", "Cached"),
        ] {
            let xml = format!(
                r#"<w:rPr {W_NS_DECL}><w:rFonts w:cstheme="{reference}" w:cs="Cached"/></w:rPr>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let patch = RPrPatch::from_node(doc.root_element(), &theme);
            assert_eq!(patch.complex.font.as_deref(), Some(expected));
        }
    }

    #[test]
    fn complex_script_theme_applies_to_rtl_and_cs_without_changing_direction() {
        let styles = format!(
            r#"<w:styles {W_NS_DECL}><w:docDefaults><w:rPrDefault><w:rPr>
                <w:rFonts w:ascii="Calibri" w:cs="Arial" w:cstheme="minorBidi"/>
                <w:sz w:val="20"/><w:szCs w:val="32"/><w:bCs/>
                </w:rPr></w:rPrDefault></w:docDefaults></w:styles>"#,
        );
        let drawing = r#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
            <a:themeElements><a:fontScheme><a:majorFont><a:cs typeface="Tahoma"/></a:majorFont>
            <a:minorFont><a:cs typeface=""/><a:font script="Arab" typeface="Arial"/></a:minorFont>
            </a:fontScheme></a:themeElements></a:theme>"#;
        let parts = HashMap::from([
            ("word/styles.xml".to_string(), styles.into_bytes()),
            ("word/theme/theme1.xml".to_string(), drawing.as_bytes().to_vec()),
        ]);
        let resolver = StyleResolver::new(&parts);
        for (props, family, size, rtl, bold) in [
            ("<w:rtl/>", "Times New Roman", 16.0, true, true),
            ("<w:cs/>", "Times New Roman", 16.0, false, true),
            (r#"<w:cs w:val="false"/>"#, "Calibri", 10.0, false, false),
            (r#"<w:rFonts w:cs="Arial"/>"#, "Calibri", 10.0, false, false),
            (r#"<w:rtl/><w:rFonts w:cs="Arial"/>"#, "Arial", 16.0, true, true),
            (r#"<w:cs/><w:rFonts w:cstheme="majorBidi"/>"#, "Tahoma", 16.0, false, true),
            (r#"<w:cs/><w:rFonts w:cs="Arial" w:csTheme="majorBidi"/>"#, "Tahoma", 16.0, false, true),
        ] {
            let xml = format!(r#"<w:r {W_NS_DECL}><w:rPr>{props}</w:rPr></w:r>"#);
            let doc = Document::parse(&xml).unwrap();
            let run = resolver.resolve_run(doc.root_element(), &resolver.base_rpr());
            assert_eq!((run.font.as_str(), run.size_pt, run.rtl, run.bold), (family, size, rtl, bold));
        }
    }

    #[test]
    fn undeclared_missing_complex_face_can_keep_native_ordinary_face() {
        let mut parts = HashMap::new();
        let xml = format!(
            r#"<w:r {W_NS_DECL}><w:rPr><w:rtl/><w:rFonts w:ascii="Liberation Serif"
                w:cs="Unavailable Complex Sans 462875"/><w:szCs w:val="32"/></w:rPr></w:r>"#
        );
        let doc = Document::parse(&xml).unwrap();
        for declared in [false, true] {
            let entry = if declared {
                r#"<w:font w:name="Unavailable Complex Sans 462875"/>"#
            } else {
                ""
            };
            let fonts = format!(r#"<w:fonts {W_NS_DECL}>{entry}</w:fonts>"#);
            parts.insert("word/fontTable.xml".to_owned(), fonts.into_bytes());
            let resolver = StyleResolver::new(&parts);
            let run = resolver.resolve_run(doc.root_element(), &resolver.base_rpr());
            let expected = if !declared
                && (crate::metrics::has_exact_font("Times New Roman")
                    || crate::metrics::has_exact_font("Liberation Serif"))
            {
                "Liberation Serif"
            } else {
                "Unavailable Complex Sans 462875"
            };
            assert_eq!((run.font.as_str(), run.size_pt, run.rtl), (expected, 16.0, true));
        }
    }

    #[test]
    fn undefined_style_lookup_keeps_body_and_running_story_caches_independent() {
        let styles = format!(r#"<w:styles {W_NS_DECL}>
            <w:docDefaults><w:rPrDefault><w:rPr><w:sz w:val="24"/></w:rPr></w:rPrDefault></w:docDefaults>
            <w:style w:type="paragraph" w:default="1" w:styleId="Base">
              <w:rPr><w:sz w:val="22"/></w:rPr></w:style></w:styles>"#);
        let resolver = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), styles.into_bytes())]));
        for (story, expected) in [("body", 11.0), ("hdr", 12.0), ("ftr", 12.0), ("body", 11.0)] {
            let xml = format!(r#"<w:{story} {W_NS_DECL}><w:p><w:pPr><w:pStyle w:val="Absent"/>
                </w:pPr></w:p></w:{story}>"#);
            let doc = roxmltree::Document::parse(&xml).unwrap();
            let properties = resolver.resolve_paragraph(child_w(doc.root_element(), "p").unwrap(), None, None);
            assert_eq!(properties.style_id.as_deref(), Some("Absent"));
            assert_eq!(properties.rpr.size_pt, expected);
        }
    }

    #[test]
    fn conditional_table_formats_and_missing_paragraph_styles_follow_the_cascade() {
        let styles = format!(r#"<w:styles {W_NS_DECL}>
            <w:style w:type="paragraph" w:default="1" w:styleId="Base">
                <w:pPr><w:spacing w:before="80"/></w:pPr></w:style>
            <w:style w:type="table" w:styleId="Grid">
                <w:tblStylePr w:type="firstRow"><w:pPr><w:spacing w:after="100"/></w:pPr></w:tblStylePr>
                <w:tblStylePr w:type="band1Horz"><w:pPr><w:spacing w:after="20"/></w:pPr></w:tblStylePr>
            </w:style></w:styles>"#);
        let resolver = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), styles.into_bytes())]));
        let regions = HashMap::from([("firstRow".into(), true), ("band1Horz".into(), true)]);
        for id in ["Missing", "Grid", "Base"] {
            let xml = format!(r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="{id}"/></w:pPr></w:p>"#);
            let doc = roxmltree::Document::parse(&xml).unwrap();
            let p = resolver.resolve_paragraph(doc.root_element(), Some("Grid"), Some(&regions));
            assert_eq!(p.style_id.as_deref(), Some(id));
            assert_eq!((p.space_before_pt, p.space_after_pt), (4.0, 5.0));
        }
    }

    #[test]
    fn unspecified_underline_inherits_and_explicit_values_override() {
        let xml = format!(
            r#"<w:styles {W_NS_DECL}>
                <w:style w:type="character" w:styleId="Underlined">
                    <w:rPr><w:u w:val="single"/></w:rPr>
                </w:style>
                <w:style w:type="character" w:styleId="InheritedUnderline">
                    <w:basedOn w:val="Underlined"/>
                    <w:rPr><w:u w:color="000000"/></w:rPr>
                </w:style>
            </w:styles>"#
        );
        let styles = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), xml.into_bytes())]));
        let base = styles.base_rpr();
        for (properties, expected) in [
            ("", false),
            ("<w:u/>", false),
            (r#"<w:u w:val="single"/>"#, true),
            (r#"<w:rStyle w:val="InheritedUnderline"/><w:u/>"#, true),
            (r#"<w:rStyle w:val="InheritedUnderline"/><w:u w:val="none"/>"#, false),
        ] {
            let xml = format!(r#"<w:r {W_NS_DECL}><w:rPr>{properties}</w:rPr><w:t>Text</w:t></w:r>"#);
            let doc = Document::parse(&xml).unwrap();
            assert_eq!(styles.resolve_run(doc.root_element(), &base).underline, expected, "{properties}");
        }
    }

    #[test]
    fn style_inheritance_stops_at_a_parent_of_another_type() {
        let xml = format!(r#"<w:styles {W_NS_DECL}>
          <w:style w:type="paragraph" w:styleId="Body">
            <w:rPr><w:sz w:val="36"/><w:b/></w:rPr>
          </w:style>
          <w:style w:type="character" w:styleId="LinkBase">
            <w:basedOn w:val="Body"/>
            <w:rPr><w:color w:val="0000FF"/></w:rPr>
          </w:style>
          <w:style w:type="character" w:styleId="Link">
            <w:basedOn w:val="LinkBase"/>
            <w:rPr><w:u w:val="single"/></w:rPr>
          </w:style>
        </w:styles>"#);
        let styles = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), xml.into_bytes())]));
        let xml = format!(r#"<w:r {W_NS_DECL}><w:rPr><w:rStyle w:val="Link"/></w:rPr><w:t>Link</w:t></w:r>"#);
        let doc = Document::parse(&xml).unwrap();
        let base = styles.base_rpr();
        let run = styles.resolve_run(doc.root_element(), &base);
        assert_eq!(run.size_pt, base.size_pt);
        assert!(!run.bold);
        assert_eq!(run.color.as_deref(), Some("#0000FF"));
        assert!(run.underline);
    }

    #[test]
    fn style_inheritance_based_on_and_contextual_spacing() {
        let styles_xml = format!(
            r#"<w:styles {W_NS_DECL}>
  <w:docDefaults>
    <w:rPrDefault><w:rPr><w:rFonts w:ascii="Times New Roman"/><w:sz w:val="28"/></w:rPr></w:rPrDefault>
  </w:docDefaults>
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:pPr><w:spacing w:after="120" w:line="360" w:lineRule="auto"/></w:pPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="CustomBody">
    <w:basedOn w:val="Normal"/>
    <w:pPr><w:contextualSpacing/></w:pPr>
    <w:rPr><w:b/></w:rPr>
  </w:style>
</w:styles>"#
        );
        let mut parts = HashMap::new();
        parts.insert("word/styles.xml".to_string(), styles_xml.into_bytes());
        let resolver = StyleResolver::new(&parts);

        let p_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="CustomBody"/></w:pPr></w:p>"#
        );
        let doc = Document::parse(&p_xml).unwrap();
        let ppr = resolver.resolve_paragraph(doc.root_element(), None, None);
        assert!((ppr.rpr.size_pt - 14.0).abs() < 1e-6);
        assert!(ppr.rpr.bold);
        assert!(ppr.contextual_spacing);
        assert_eq!(ppr.line_val, Some(360.0));
        assert!((ppr.space_after_pt - 6.0).abs() < 1e-6);
    }

    #[test]
    fn border_and_cell_margins_parsing() {
        let theme = HashMap::new();
        let xml = format!(
            r#"<w:root {W_NS_DECL}>
  <w:tblBorders>
    <w:top w:val="single" w:sz="8" w:color="FF0000"/>
    <w:bottom w:val="double" w:sz="12" w:color="000000"/>
    <w:left w:val="dashed" w:sz="4" w:color="auto"/>
    <w:right w:val="none"/>
  </w:tblBorders>
  <w:tblCellMar>
    <w:top w:w="60" w:type="dxa"/>
    <w:start w:w="108" w:type="dxa"/>
    <w:end w:w="108" w:type="dxa"/>
  </w:tblCellMar>
</w:root>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let root = doc.root_element();
        let borders = extract_borders(child_w(root, "tblBorders"), &theme);
        assert!((borders["top"].pt - 1.0).abs() < 1e-6);
        assert_eq!(borders["top"].color, "#FF0000");
        assert!(borders["bottom"].eff_pt > borders["bottom"].pt);
        assert_eq!(borders["left"].dash.as_deref(), Some("dashed"));
        assert!(borders["right"].none);

        let mar = extract_cell_mar(child_w(root, "tblCellMar"));
        assert!((mar["top"] - 3.0).abs() < 1e-6);
        assert!((mar["left"] - 5.4).abs() < 1e-6);
        assert!((mar["right"] - 5.4).abs() < 1e-6);
    }

    #[test]
    fn table_style_cnf_overrides_apply_to_paragraph() {
        let styles_xml = format!(
            r#"<w:styles {W_NS_DECL}>
  <w:style w:type="table" w:styleId="GridTable1">
    <w:tblStylePr w:type="firstRow">
      <w:rPr><w:b/><w:sz w:val="22"/></w:rPr>
    </w:tblStylePr>
  </w:style>
</w:styles>"#
        );
        let mut parts = HashMap::new();
        parts.insert("word/styles.xml".to_string(), styles_xml.into_bytes());
        let resolver = StyleResolver::new(&parts);

        let p_xml = format!(r#"<w:p {W_NS_DECL}/>"#);
        let doc = Document::parse(&p_xml).unwrap();
        let cnf = HashMap::from([("firstRow".to_string(), true)]);
        let ppr = resolver.resolve_paragraph(doc.root_element(), Some("GridTable1"), Some(&cnf));
        assert!(ppr.rpr.bold);
        assert!((ppr.rpr.size_pt - 11.0).abs() < 1e-6);
    }

    #[test]
    fn latin_slots_cascade_independently_across_paragraph_character_and_run() {
        let xml = format!(r#"<w:styles {W_NS_DECL}>
            <w:style w:type="paragraph" w:styleId="Body"><w:rPr>
                <w:rFonts w:ascii="Base" w:hAnsi="Extended" w:hint="eastAsia"/>
            </w:rPr></w:style>
            <w:style w:type="character" w:styleId="Label"><w:rPr>
                <w:rFonts w:ascii="Label"/>
            </w:rPr></w:style>
        </w:styles>"#);
        let parts = HashMap::from([("word/styles.xml".to_string(), xml.into_bytes())]);
        let resolver = StyleResolver::new(&parts);
        let xml = format!(r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="Body"/></w:pPr>
            <w:r><w:t>One</w:t></w:r>
            <w:r><w:rPr><w:rStyle w:val="Label"/></w:rPr><w:t>Two</w:t></w:r>
            <w:r><w:rPr><w:rStyle w:val="Label"/><w:rFonts w:hAnsi="Direct"/></w:rPr></w:r>
            <w:r><w:rPr><w:rFonts w:ascii="Other" w:hint="default"/></w:rPr></w:r>
        </w:p>"#);
        let doc = Document::parse(&xml).unwrap();
        let paragraph = doc.root_element();
        let base = resolver.resolve_paragraph(paragraph, None, None).rpr;
        let faces: Vec<_> = paragraph.children().filter(|n| is_w(*n, "r"))
            .map(|r| resolver.resolve_run(r, &base)).collect();
        assert!(faces[2].east_asian_symbol_context());
        assert!(!faces[3].east_asian_symbol_context());
        let mut korean = resolver.base_rpr();
        korean.east_asia_language = Some("ko-KR".into());
        assert!(korean.east_asian_symbol_context());
        let reset = paragraph.children().filter(|n| is_w(*n, "r")).last().unwrap();
        assert!(!resolver.resolve_run(reset, &korean).east_asian_symbol_context());
        let pairs: Vec<_> = faces.iter().map(|f| (f.font.as_str(), f.high_ansi_font.as_deref())).collect();
        assert_eq!(pairs, [
            ("Base", Some("Extended")), ("Label", Some("Extended")),
            ("Label", Some("Direct")), ("Other", Some("Extended")),
        ]);
    }

    #[test]
    fn marker_coverage_uses_the_effective_symbol_slot() {
        let mut props = StyleResolver::new(&HashMap::new()).base_rpr();
        props.font = "Primary".into();
        props.high_ansi_font = Some("Extended".into());
        assert_eq!(props.marker_face(), "Extended");
        props.east_asia_hint = Some(true);
        assert_eq!(props.marker_face(), "Primary");
        props.east_asia_hint = None;
        props.high_ansi_font = None;
        assert_eq!(props.marker_face(), "Primary");
    }

    #[test]
    fn resolve_run_merges_rstyle_and_direct_rpr() {
        let styles_xml = format!(
            r#"<w:styles {W_NS_DECL}>
  <w:style w:type="character" w:styleId="StrongItalic">
    <w:rPr><w:i/><w:color w:val="112233"/></w:rPr>
  </w:style>
</w:styles>"#
        );
        let mut parts = HashMap::new();
        parts.insert("word/styles.xml".to_string(), styles_xml.into_bytes());
        let resolver = StyleResolver::new(&parts);

        let r_xml = format!(
            r#"<w:r {W_NS_DECL}><w:rPr><w:rStyle w:val="StrongItalic"/><w:b/></w:rPr><w:t>Hi</w:t></w:r>"#
        );
        let doc = Document::parse(&r_xml).unwrap();
        let rr = resolver.resolve_run(doc.root_element(), &resolver.base_rpr());
        assert!(rr.italic);
        assert!(rr.bold);
        assert_eq!(rr.color.as_deref(), Some("#112233"));
    }

    #[test]
    fn character_style_bold_off_preserves_inherited_weight_until_direct_formatting() {
        let styles = format!(
            r#"<w:styles {W_NS_DECL}>
              <w:style w:type="paragraph" w:styleId="Body">
                <w:rPr><w:b/><w:bCs/></w:rPr>
              </w:style>
              <w:style w:type="character" w:styleId="Strong">
                <w:rPr><w:b/><w:bCs/></w:rPr>
              </w:style>
              <w:style w:type="character" w:styleId="Inherited">
                <w:basedOn w:val="Strong"/>
                <w:rPr><w:color w:val="112233"/></w:rPr>
              </w:style>
              <w:style w:type="character" w:styleId="Neutral">
                <w:basedOn w:val="Strong"/>
                <w:rPr><w:b w:val="0"/><w:bCs w:val="0"/></w:rPr>
              </w:style>
              <w:style w:type="character" w:styleId="Mixed">
                <w:basedOn w:val="Strong"/>
                <w:rPr><w:b w:val="0"/></w:rPr>
              </w:style>
            </w:styles>"#,
        );
        let resolver =
            StyleResolver::new(&HashMap::from([("word/styles.xml".into(), styles.into_bytes())]));
        let paragraph = format!(r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="Body"/></w:pPr></w:p>"#);
        let paragraph = Document::parse(&paragraph).unwrap();
        let bold_paragraph = resolver.resolve_paragraph(paragraph.root_element(), None, None).rpr;
        let regular_paragraph = resolver.base_rpr();

        for (inherited, style, direct, bold, complex_bold) in [
            (&regular_paragraph, "Inherited", "", true, true),
            (&bold_paragraph, "Inherited", "", true, true),
            (&regular_paragraph, "Neutral", "", false, false),
            (&bold_paragraph, "Neutral", "", true, true),
            (&regular_paragraph, "Mixed", "", false, true),
            (&bold_paragraph, "Neutral", r#"<w:b w:val="0"/><w:bCs w:val="0"/>"#, false, false),
            (&regular_paragraph, "Neutral", "<w:b/><w:bCs/>", true, true),
        ] {
            for (script, expected) in [("", bold), ("<w:cs/>", complex_bold)] {
                let xml = format!(
                    r#"<w:r {W_NS_DECL}><w:rPr><w:rStyle w:val="{style}"/>{script}{direct}</w:rPr></w:r>"#,
                );
                let document = Document::parse(&xml).unwrap();
                let run = resolver.resolve_run(document.root_element(), inherited);
                assert_eq!(run.bold, expected, "{style} {script} {direct}");
            }
        }
    }

    #[test]
    fn settings_parses_hyphenation_zone_zero_custom_and_clamped() {
        // По умолчанию ECMA-376 §17.15.1.53: 360 twips (17.85 pt)
        let def = StyleResolver::new(&HashMap::new());
        assert!((def.settings.hyphenation_zone_pt - 17.85).abs() < 0.05);
        assert!(!def.settings.auto_hyphenation);

        // Нулевая зона переноса + autoHyphenation
        let xml_zero = format!(
            r#"<w:settings {W_NS_DECL}><w:autoHyphenation/><w:hyphenationZone w:val="0"/></w:settings>"#
        );
        let mut p1 = HashMap::new();
        p1.insert("word/settings.xml".to_string(), xml_zero.into_bytes());
        let r1 = StyleResolver::new(&p1);
        assert!(r1.settings.auto_hyphenation);
        assert!((r1.settings.hyphenation_zone_pt - 0.0).abs() < 1e-6);

        // Типичная зона 425 twips = 21.25 pt и ограничение экстремального значения <= 144 pt
        let xml_val = format!(
            r#"<w:settings {W_NS_DECL}><w:hyphenationZone w:val="425"/></w:settings>"#
        );
        let mut p2 = HashMap::new();
        p2.insert("word/settings.xml".to_string(), xml_val.into_bytes());
        let r2 = StyleResolver::new(&p2);
        assert!((r2.settings.hyphenation_zone_pt - 21.25).abs() < 1e-6);

        let xml_huge = format!(
            r#"<w:settings {W_NS_DECL}><w:hyphenationZone w:val="99999"/></w:settings>"#
        );
        let mut p3 = HashMap::new();
        p3.insert("word/settings.xml".to_string(), xml_huge.into_bytes());
        let r3 = StyleResolver::new(&p3);
        assert!((r3.settings.hyphenation_zone_pt - 144.0).abs() < 1e-6);
    }

    #[test]
    fn settings_parses_compatibility_mode_and_default_tab_stop() {
        let xml = format!(
            r#"<w:settings {W_NS_DECL}>
  <w:defaultTabStop w:val="708"/>
  <w:compat>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="12"/>
  </w:compat>
</w:settings>"#
        );
        let mut parts = HashMap::new();
        parts.insert("word/settings.xml".to_string(), xml.into_bytes());
        let r = StyleResolver::new(&parts);
        assert_eq!(r.settings.compatibility_mode, 12);
        assert!((r.settings.default_tab_stop_pt - 35.4).abs() < 1e-6);
    }

    #[test]
    fn compatibility_mode_uses_the_office_setting_and_defaults_to_twelve() {
        let office = r#"<w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="14"/>"#;
        let foreign = r#"<w:compatSetting w:name="compatibilityMode" w:uri="urn:vendor:settings" w:val="15"/>"#;
        let legacy = r#"<w:compatSetting w:name="compatibilityMode" w:val="15"/>"#;
        let malformed = r#"<w:compatSetting w:name="compatibilityMode" w:val="-1"/>"#;

        assert_eq!(StyleResolver::new(&HashMap::new()).settings.compatibility_mode, 12);
        for (contents, expected) in [
            (String::new(), 12),
            (format!("<w:compat>{foreign}{malformed}</w:compat>"), 12),
            (format!("<w:compat>{office}{legacy}{foreign}</w:compat>"), 14),
            (format!("<w:compat>{legacy}</w:compat>"), 15),
            (legacy.to_owned(), 12),
        ] {
            let xml = format!("<w:settings {W_NS_DECL}>{contents}</w:settings>");
            let parts = HashMap::from([("word/settings.xml".into(), xml.into_bytes())]);
            assert_eq!(StyleResolver::new(&parts).settings.compatibility_mode, expected);
        }
    }

    #[test]
    fn settings_parses_do_not_use_html_paragraph_autospacing_both_spellings() {
        for tag in ["doNotUseHTMLParagraphAutoSpacing", "dontUseHTMLParagraphAutoSpacing"] {
            let xml = format!(
                r#"<w:settings {W_NS_DECL}><w:compat><w:{tag}/></w:compat></w:settings>"#
            );
            let mut parts = HashMap::new();
            parts.insert("word/settings.xml".to_string(), xml.into_bytes());
            let r = StyleResolver::new(&parts);
            assert!(r.settings.dont_use_html_autospacing, "failed for {tag}");
        }
    }

    #[test]
    fn paragraph_resolves_before_after_autospacing_flags() {
        let r = StyleResolver::new(&HashMap::new());
        let p_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:spacing w:beforeAutospacing="1" w:afterAutospacing="1" w:before="200" w:after="200"/></w:pPr><w:r><w:t>Item</w:t></w:r></w:p>"#
        );
        let doc = Document::parse(&p_xml).unwrap();
        let pp = r.resolve_paragraph(doc.root_element(), None, None);
        assert!(pp.before_auto);
        assert!(pp.after_auto);
    }

    #[test]
    fn inherited_automatic_spacing_takes_precedence_over_explicit_amounts() {
        let styles = format!(r#"<w:styles {W_NS_DECL}>
            <w:docDefaults><w:pPrDefault><w:pPr>
                <w:spacing w:beforeAutospacing="1" w:afterAutospacing="1"/>
            </w:pPr></w:pPrDefault></w:docDefaults>
        </w:styles>"#);
        let resolver = StyleResolver::new(&HashMap::from([("word/styles.xml".into(), styles.into_bytes())]));
        let xml = format!(r#"<w:p {W_NS_DECL}><w:pPr>
            <w:spacing w:before="840" w:after="960" w:beforeLines="200" w:afterLines="300"/>
        </w:pPr></w:p>"#);
        let doc = Document::parse(&xml).unwrap();
        let mut para = resolver.resolve_paragraph(doc.root_element(), None, None);
        para.resolve_line_unit_spacing(16.0, true);
        assert_eq!((para.space_before_pt, para.space_after_pt), (14.0, 14.0));
    }

    #[test]
    fn paragraph_can_disable_inherited_automatic_spacing_independently() {
        let styles = format!(r#"<w:styles {W_NS_DECL}>
            <w:style w:type="paragraph" w:styleId="Body"><w:pPr>
                <w:spacing w:beforeAutospacing="1" w:afterAutospacing="1"/>
            </w:pPr></w:style>
        </w:styles>"#);
        let settings = format!(r#"<w:settings {W_NS_DECL}>
            <w:compat><w:doNotUseHTMLParagraphAutoSpacing/></w:compat>
        </w:settings>"#);
        let resolver = StyleResolver::new(&HashMap::from([
            ("word/styles.xml".into(), styles.into_bytes()),
            ("word/settings.xml".into(), settings.into_bytes()),
        ]));
        let xml = format!(r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="Body"/>
            <w:spacing w:beforeAutospacing="0" w:before="480" w:after="600"/>
        </w:pPr></w:p>"#);
        let doc = Document::parse(&xml).unwrap();
        let para = resolver.resolve_paragraph(doc.root_element(), None, None);
        assert_eq!((para.space_before_pt, para.space_after_pt), (24.0, 5.0));
    }

    #[test]
    fn ascii_theme_takes_precedence_over_cs_font_in_style_rpr() {
        let mut parts = HashMap::new();
        parts.insert(
            "word/theme/theme1.xml".to_string(),
            r#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <a:themeElements>
    <a:fontScheme name="Custom">
      <a:majorFont><a:latin typeface="Trade Gothic Next Cond"/><a:ea typeface=""/><a:cs typeface=""/></a:majorFont>
      <a:minorFont><a:latin typeface="Trade Gothic Next"/><a:ea typeface=""/><a:cs typeface=""/></a:minorFont>
    </a:fontScheme>
  </a:themeElements>
</a:theme>"#
                .as_bytes()
                .to_vec(),
        );
        parts.insert(
            "word/styles.xml".to_string(),
            format!(
                r#"<w:styles {W_NS_DECL}>
  <w:style w:type="paragraph" w:styleId="Title">
    <w:rPr><w:rFonts w:asciiTheme="majorHAnsi" w:hAnsiTheme="majorHAnsi" w:cs="Times New Roman (Headings CS)"/></w:rPr>
  </w:style>
</w:styles>"#
            )
            .into_bytes(),
        );
        let r = StyleResolver::new(&parts);
        let p_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Plan</w:t></w:r></w:p>"#
        );
        let doc = Document::parse(&p_xml).unwrap();
        let pp = r.resolve_paragraph(doc.root_element(), None, None);
        assert_eq!(pp.rpr.font, "Trade Gothic Next Cond");
        assert_eq!(pp.rpr.complex.font.as_deref(), Some("Times New Roman (Headings CS)"));
    }

    #[test]
    fn web_settings_div_margins_apply_cumulatively_via_div_id() {
        let mut parts = HashMap::new();
        parts.insert(
            "word/webSettings.xml".to_string(),
            format!(
                r#"<w:webSettings {W_NS_DECL}>
  <w:divs>
    <w:div w:id="10">
      <w:marLeft w:val="160"/>
      <w:marRight w:val="80"/>
      <w:divsChild>
        <w:div w:id="20">
          <w:marLeft w:val="320"/>
          <w:marRight w:val="0"/>
        </w:div>
      </w:divsChild>
    </w:div>
  </w:divs>
</w:webSettings>"#
            )
            .into_bytes(),
        );
        let r = StyleResolver::new(&parts);
        let p_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:ind w:hanging="480"/><w:divId w:val="20"/></w:pPr><w:r><w:t>Ref</w:t></w:r></w:p>"#
        );
        let doc = Document::parse(&p_xml).unwrap();
        let pp = r.resolve_paragraph(doc.root_element(), None, None);
        assert!((pp.ind_left_pt - 24.0).abs() < 1e-6, "expected 24pt, got {}", pp.ind_left_pt);
        assert!((pp.ind_right_pt - 4.0).abs() < 1e-6, "expected 4pt, got {}", pp.ind_right_pt);
        assert!((pp.ind_hanging_pt - 24.0).abs() < 1e-6);
    }

    #[test]
    fn ppr_rpr_rstyle_applies_character_style_to_paragraph_mark() {
        let styles_xml = format!(
            r#"<w:styles {W_NS_DECL}>
  <w:style w:type="paragraph" w:styleId="TocHead">
    <w:rPr><w:sz w:val="72"/></w:rPr>
  </w:style>
  <w:style w:type="character" w:styleId="LinkChar">
    <w:rPr><w:rFonts w:ascii="Garamond" w:hAnsi="Garamond"/><w:b/><w:sz w:val="26"/></w:rPr>
  </w:style>
</w:styles>"#
        );
        let mut parts = HashMap::new();
        parts.insert("word/styles.xml".to_string(), styles_xml.into_bytes());
        let r = StyleResolver::new(&parts);
        let p_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="TocHead"/><w:rPr><w:rStyle w:val="LinkChar"/></w:rPr></w:pPr></w:p>"#
        );
        let doc = Document::parse(&p_xml).unwrap();
        let pp = r.resolve_paragraph(doc.root_element(), None, None);
        let mark = pp.p_mark_rpr.expect("p_mark_rpr");
        assert!((mark.size_pt - 13.0).abs() < 1e-6, "expected 13pt mark, got {}", mark.size_pt);
        assert_eq!(mark.font, "Garamond");
        assert!(mark.bold);
        assert!((pp.rpr.size_pt - 36.0).abs() < 1e-6, "paragraph base rpr stays 36pt");
    }

    #[test]
    fn both_compression_modes_enable_punctuation() {
        let ns = crate::xml_util::W_NS;
        for (mode, expected) in [
            ("compressPunctuation", true),
            ("compressPunctuationAndJapaneseKana", true),
            ("doNotCompress", false),
        ] {
            let xml = format!(r#"<w:settings xmlns:w="{ns}"><w:characterSpacingControl w:val="{mode}"/></w:settings>"#);
            let parts = HashMap::from([("word/settings.xml".to_string(), xml.into_bytes())]);
            assert_eq!(StyleResolver::new(&parts).settings.compress_cjk_punctuation, expected);
        }
    }

    #[test]
    fn settings_parses_split_pg_break_and_para_mark() {
        let xml = format!(
            r#"<w:settings {W_NS_DECL}><w:compat><w:splitPgBreakAndParaMark/></w:compat></w:settings>"#
        );
        let mut parts = HashMap::new();
        parts.insert("word/settings.xml".to_string(), xml.into_bytes());
        let r = StyleResolver::new(&parts);
        assert!(r.settings.split_pg_break_and_para_mark);
    }

    #[test]
    fn strict_theme_reads_all_font_slots_and_trims_exporter_padding() {
        let theme = r#"<theme xmlns="http://purl.oclc.org/ooxml/drawingml/main">
            <themeElements><fontScheme>
                <majorFont><latin typeface=" Cambria "/><cs typeface=" Amiri "/>
                    <ea typeface="SimSun"/><font script="Jpan" typeface="MS Mincho"/></majorFont>
                <minorFont><latin typeface="Arial "/><cs typeface="  "/><ea typeface=" "/>
                    <font script="jpan" typeface=" Meiryo "/>
                    <font script="Arab" typeface=" Tahoma "/></minorFont>
            </fontScheme></themeElements></theme>"#;
        let settings = format!(r#"<w:settings {W_NS_DECL}>
            <w:themeFontLang w:eastAsia="ja-JP" w:bidi="ar-SA"/></w:settings>"#);
        let mut parts = HashMap::from([
            ("word/theme/theme1.xml".into(), theme.as_bytes().to_vec()),
            ("word/settings.xml".into(), settings.into_bytes()),
        ]);
        let parsed = parse_theme(&parts);
        assert!(parsed.has_font_scheme);
        assert_eq!(parsed.major_latin, "Cambria");
        assert_eq!(parsed.minor_latin, "Arial");
        assert_eq!(parsed.major_complex, "Amiri");
        assert_eq!(parsed.minor_complex, "Tahoma");
        assert_eq!(parsed.resolve_east_asia("majorEastAsia"), Some("MS Mincho"));
        assert_eq!(parsed.resolve_east_asia("minorEastAsia"), Some("Meiryo"));
        parts.remove("word/settings.xml");
        let fallback = parse_theme(&parts);
        assert_eq!(fallback.resolve_east_asia("majorEastAsia"), Some("SimSun"));
        assert_eq!(fallback.resolve_east_asia("minorEastAsia"), None);
    }

    #[test]
    fn theme_resolves_major_east_asia_script_font() {
        let theme_xml = r#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <a:themeElements>
    <a:fontScheme name="Office">
      <a:majorFont>
        <a:latin typeface="Calibri Light"/>
        <a:ea typeface=""/>
        <a:font script="Hans" typeface="DengXian Light"/>
      </a:majorFont>
      <a:minorFont>
        <a:latin typeface="Calibri"/>
        <a:ea typeface=""/>
        <a:font script="Hans" typeface="DengXian"/>
      </a:minorFont>
    </a:fontScheme>
  </a:themeElements>
</a:theme>"#;
        let settings_xml = format!(
            r#"<w:settings {W_NS_DECL}><w:themeFontLang w:val="en-US" w:eastAsia="zh-CN"/></w:settings>"#
        );
        let styles_xml = format!(
            r#"<w:styles {W_NS_DECL}>
  <w:style w:type="paragraph" w:styleId="Heading1">
    <w:rPr><w:rFonts w:asciiTheme="majorHAnsi" w:eastAsiaTheme="majorEastAsia"/></w:rPr>
  </w:style>
</w:styles>"#
        );
        let mut parts = HashMap::new();
        parts.insert("word/theme/theme1.xml".to_string(), theme_xml.as_bytes().to_vec());
        parts.insert("word/settings.xml".to_string(), settings_xml.into_bytes());
        parts.insert("word/styles.xml".to_string(), styles_xml.into_bytes());
        let r = StyleResolver::new(&parts);
        let p_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>标题</w:t></w:r></w:p>"#
        );
        let doc = Document::parse(&p_xml).unwrap();
        let pp = r.resolve_paragraph(doc.root_element(), None, None);
        assert_eq!(pp.rpr.east_asia_font.as_deref(), Some("DengXian Light"));
    }

    #[test]
    fn theme_font_attribute_overrides_direct_latin_font_when_font_scheme_present() {
        let theme_xml = r#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <a:themeElements>
    <a:fontScheme name="Office">
      <a:majorFont><a:latin typeface="Times New Roman"/></a:majorFont>
      <a:minorFont><a:latin typeface="Calibri"/></a:minorFont>
    </a:fontScheme>
  </a:themeElements>
</a:theme>"#;
        let styles_xml = format!(
            r#"<w:styles {W_NS_DECL}>
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:rPr><w:rFonts w:ascii="Aptos" w:asciiTheme="minorAscii" w:hAnsi="Aptos" w:hAnsiTheme="minorHAnsi"/></w:rPr>
  </w:style>
</w:styles>"#
        );
        let mut with_theme = HashMap::new();
        with_theme.insert("word/theme/theme1.xml".to_string(), theme_xml.as_bytes().to_vec());
        with_theme.insert("word/styles.xml".to_string(), styles_xml.as_bytes().to_vec());
        let r_theme = StyleResolver::new(&with_theme);

        let mut without_theme = HashMap::new();
        without_theme.insert("word/styles.xml".to_string(), styles_xml.into_bytes());
        let r_no_theme = StyleResolver::new(&without_theme);

        let p_xml = format!(r#"<w:p {W_NS_DECL}><w:r><w:t>Hello</w:t></w:r></w:p>"#);
        let doc = Document::parse(&p_xml).unwrap();
        assert_eq!(r_theme.resolve_paragraph(doc.root_element(), None, None).rpr.font, "Calibri");
        assert_eq!(r_no_theme.resolve_paragraph(doc.root_element(), None, None).rpr.font, "Aptos");
    }

    #[test]
    fn japanese_character_grid_expands_tracking_in_its_own_section() {
        let settings = format!(r#"<w:settings {W_NS_DECL}>
            <w:themeFontLang w:eastAsia="ja-JP"/>
        </w:settings>"#);
        let resolver = StyleResolver::new(&HashMap::from([
            ("word/settings.xml".to_owned(), settings.into_bytes()),
        ]));
        let xml = format!(r#"<w:document {W_NS_DECL}><w:body>
            <w:p><w:pPr><w:sectPr><w:docGrid w:type="lines" w:linePitch="320"/></w:sectPr></w:pPr>
                <w:r><w:rPr><w:spacing w:val="6"/></w:rPr><w:t>日本語</w:t></w:r>
            </w:p>
            <w:p>
                <w:r><w:rPr><w:spacing w:val="6"/></w:rPr><w:t>日本語</w:t></w:r>
                <w:r><w:rPr><w:spacing w:val="14"/></w:rPr><w:t>日本語</w:t></w:r>
                <w:r><w:rPr><w:spacing w:val="6"/><w:snapToGrid w:val="0"/></w:rPr><w:t>日本語</w:t></w:r>
                <w:r><w:rPr><w:spacing w:val="6"/></w:rPr><w:t>Latin</w:t></w:r>
            </w:p>
            <w:p><w:pPr><w:snapToGrid w:val="0"/></w:pPr>
                <w:r><w:rPr><w:spacing w:val="6"/></w:rPr><w:t>日本語</w:t></w:r>
            </w:p>
            <w:tbl><w:tr><w:tc>
                <w:p><w:r><w:rPr><w:spacing w:val="6"/></w:rPr><w:t>日本語</w:t></w:r></w:p>
                <w:p><w:pPr><w:snapToGrid w:val="0"/></w:pPr>
                    <w:r><w:rPr><w:spacing w:val="6"/></w:rPr><w:t>日本語</w:t></w:r>
                </w:p>
            </w:tc></w:tr></w:tbl>
            <w:sectPr><w:docGrid w:type="linesAndChars" w:linePitch="300" w:charSpace="4096"/></w:sectPr>
        </w:body></w:document>"#);
        let doc = Document::parse(&xml).unwrap();
        let runs = doc.descendants().filter(|node| is_w(*node, "r"));
        let mut count = 0;
        for (run, expected) in runs.zip([0.3, 0.6, 1.4, 0.3, 0.3, 0.3, 0.6, 0.3]) {
            let paragraph = resolver.resolve_paragraph(run.parent().unwrap(), None, None);
            let resolved = resolver.resolve_run(run, &paragraph.rpr);
            assert!((resolved.tracking_pt - expected).abs() < 1e-6);
            count += 1;
        }
        assert_eq!(count, 8);
    }

    #[test]
    fn grid_character_indents_use_normal_docgrid_pitch() {
        let styles_xml = format!(
            r#"<w:styles {W_NS_DECL}>
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:rPr><w:sz w:val="21"/></w:rPr>
  </w:style>
</w:styles>"#
        );
        let mut parts = HashMap::new();
        parts.insert("word/styles.xml".to_string(), styles_xml.into_bytes());
        let r = StyleResolver::new(&parts);
        assert!((r.normal_font_size_pt() - 10.5).abs() < 1e-6);

        let p_xml = format!(
            r#"<w:p {W_NS_DECL}>
  <w:pPr>
    <w:ind w:left="0" w:leftChars="200" w:rightChars="100"/>
    <w:rPr><w:sz w:val="28"/></w:rPr>
  </w:pPr>
  <w:r><w:t>正文</w:t></w:r>
</w:p>"#
        );
        let doc = Document::parse(&p_xml).unwrap();
        let mut pp = r.resolve_paragraph(doc.root_element(), None, None);
        // Before docGrid resolution, leftChars used local font size (14pt * 2 = 28pt).
        assert!((pp.ind_left_pt - 28.0).abs() < 0.05);
        // With Normal 10.5pt + charSpace delta 1.5pt = 12.0pt pitch: 2 * 12 = 24pt, 1 * 12 = 12pt.
        pp.resolve_grid_character_indents(r.normal_font_size_pt() + 1.5);
        assert!((pp.ind_left_pt - 24.0).abs() < 0.05);
        assert!((pp.ind_right_pt - 12.0).abs() < 0.05);
    }

    #[test]
    fn ascii_theme_overrides_explicit_cs_when_font_scheme_loaded() {
        let theme = format!(
            r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
                <a:majorFont><a:latin typeface="Cambria"/></a:majorFont>
                <a:minorFont><a:latin typeface="Calibri"/></a:minorFont>
            </a:fontScheme></a:themeElements></a:theme>"#
        );
        let styles = format!(
            r#"<w:styles {W_NS_DECL}>
                <w:docDefaults><w:rPrDefault><w:rPr>
                    <w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:cs="Times New Roman"/>
                </w:rPr></w:rPrDefault></w:docDefaults>
            </w:styles>"#
        );
        let parts = HashMap::from([
            ("word/theme/theme1.xml".to_owned(), theme.into_bytes()),
            ("word/styles.xml".to_owned(), styles.into_bytes()),
        ]);
        let resolver = StyleResolver::new(&parts);
        let p_xml = format!(
            r#"<w:p {W_NS_DECL}>
                <w:pPr><w:rPr><w:rFonts w:asciiTheme="minorHAnsi" w:hAnsiTheme="minorHAnsi" w:cs="Arial"/></w:rPr></w:pPr>
                <w:r><w:rPr><w:rFonts w:asciiTheme="minorHAnsi" w:hAnsiTheme="minorHAnsi" w:cs="Arial"/></w:rPr><w:t>Bonjour</w:t></w:r>
            </w:p>"#
        );
        let doc = Document::parse(&p_xml).unwrap();
        let pp = resolver.resolve_paragraph(doc.root_element(), None, None);
        let run_node = child_w(doc.root_element(), "r").unwrap();
        let run = resolver.resolve_run(run_node, &pp.rpr);
        assert_eq!(run.font, "Calibri");
        assert_eq!(run.complex.font.as_deref(), Some("Arial"));
    }

    #[test]
    fn style_and_doc_defaults_ascii_theme_override_explicit_cs_when_font_scheme_loaded() {
        let theme = format!(
            r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
                <a:majorFont><a:latin typeface="Segoe UI Light"/></a:majorFont>
                <a:minorFont><a:latin typeface="Century"/></a:minorFont>
            </a:fontScheme></a:themeElements></a:theme>"#
        );
        let styles = format!(
            r#"<w:styles {W_NS_DECL}>
                <w:docDefaults><w:rPrDefault><w:rPr>
                    <w:rFonts w:asciiTheme="minorHAnsi" w:hAnsiTheme="minorHAnsi" w:cs="Times New Roman"/>
                </w:rPr></w:rPrDefault></w:docDefaults>
                <w:style w:type="paragraph" w:styleId="Title">
                    <w:rPr><w:rFonts w:asciiTheme="majorHAnsi" w:hAnsiTheme="majorHAnsi" w:cs="Arial"/></w:rPr>
                </w:style>
                <w:style w:type="paragraph" w:styleId="RtlHeading">
                    <w:pPr><w:bidi/></w:pPr>
                    <w:rPr><w:rFonts w:asciiTheme="majorHAnsi" w:hAnsiTheme="majorHAnsi" w:cs="David"/></w:rPr>
                </w:style>
            </w:styles>"#
        );
        let parts = HashMap::from([
            ("word/theme/theme1.xml".to_owned(), theme.clone().into_bytes()),
            ("word/styles.xml".to_owned(), styles.into_bytes()),
        ]);
        let resolver = StyleResolver::new(&parts);

        let default_xml = format!(r#"<w:p {W_NS_DECL}><w:r><w:t>Body</w:t></w:r></w:p>"#);
        let default_doc = Document::parse(&default_xml).unwrap();
        let default_pp = resolver.resolve_paragraph(default_doc.root_element(), None, None);
        assert_eq!(default_pp.rpr.font, "Century");
        assert_eq!(default_pp.rpr.complex.font.as_deref(), Some("Times New Roman"));

        let title_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Report</w:t></w:r></w:p>"#
        );
        let title_doc = Document::parse(&title_xml).unwrap();
        let title_pp = resolver.resolve_paragraph(title_doc.root_element(), None, None);
        assert_eq!(title_pp.rpr.font, "Segoe UI Light");
        assert_eq!(title_pp.rpr.complex.font.as_deref(), Some("Arial"));

        let rtl_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="RtlHeading"/></w:pPr><w:r><w:t>שלום</w:t></w:r></w:p>"#
        );
        let rtl_doc = Document::parse(&rtl_xml).unwrap();
        let rtl_pp = resolver.resolve_paragraph(rtl_doc.root_element(), None, None);
        assert_eq!(rtl_pp.rpr.font, "Segoe UI Light");
        assert!(rtl_pp.rpr.complex.font.as_deref().is_some_and(|f| f.starts_with("David")));

        // Default Normal style with minor theme + matching explicit eastAsia/cs keeps explicit cs.
        let legacy_styles = format!(
            r#"<w:styles {W_NS_DECL}>
                <w:style w:type="paragraph" w:default="1" w:styleId="1">
                    <w:name w:val="Normal"/>
                    <w:rPr><w:rFonts w:eastAsia="Times New Roman" w:cs="Times New Roman" w:asciiTheme="minorHAnsi" w:hAnsiTheme="minorHAnsi"/></w:rPr>
                </w:style>
            </w:styles>"#
        );
        let legacy_parts = HashMap::from([
            ("word/theme/theme1.xml".to_owned(), theme.into_bytes()),
            ("word/styles.xml".to_owned(), legacy_styles.into_bytes()),
        ]);
        let legacy_resolver = StyleResolver::new(&legacy_parts);
        let legacy_pp = legacy_resolver.resolve_paragraph(default_doc.root_element(), None, None);
        assert_eq!(legacy_pp.rpr.font, "Times New Roman");
    }

    #[test]
    fn numbering_level_cs_only_rfonts_inherits_paragraph_latin_font() {
        let styles = format!(
            r#"<w:styles {W_NS_DECL}>
                <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
                    <w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:cs="Times New Roman"/></w:rPr>
                </w:style>
            </w:styles>"#
        );
        let parts = HashMap::from([("word/styles.xml".to_owned(), styles.into_bytes())]);
        let resolver = StyleResolver::new(&parts);
        let lvl_xml = format!(
            r#"<w:lvl {W_NS_DECL} w:ilvl="0">
                <w:rPr><w:rFonts w:cs="Times New Roman" w:hint="default"/><w:b/></w:rPr>
            </w:lvl>"#
        );
        let doc = Document::parse(&lvl_xml).unwrap();
        let rpr_node = child_w(doc.root_element(), "rPr").unwrap();
        let patch = RPrPatch::from_node(rpr_node, &resolver.theme);
        assert_eq!(patch.font, None);
        assert_eq!(patch.bold, Some(true));
        assert_eq!(patch.complex.font.as_deref(), Some("Times New Roman"));
    }

    #[test]
    fn paragraph_borders_resolve_strict_start_and_end_sides() {
        let resolver = StyleResolver::new(&HashMap::new());
        let p_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:pBdr>
                <w:start w:val="single" w:sz="12" w:space="4" w:color="112233"/>
                <w:end w:val="single" w:sz="8" w:space="2" w:color="445566"/>
            </w:pBdr></w:pPr></w:p>"#
        );
        let doc = Document::parse(&p_xml).unwrap();
        let pp = resolver.resolve_paragraph(doc.root_element(), None, None);
        let left = pp.borders.get("left").expect("strict w:start maps to left");
        let right = pp.borders.get("right").expect("strict w:end maps to right");
        assert_eq!(left.color, "#112233");
        assert!((left.pt - 1.5).abs() < 1e-6);
        assert_eq!(right.color, "#445566");
        assert!((right.pt - 1.0).abs() < 1e-6);
    }

    #[test]
    fn grid_character_indents_support_hanging_chars_and_first_line_left_chars() {
        let resolver = StyleResolver::new(&HashMap::new());
        // Word stores leftChars as the first-line indent (left - hanging) when
        // both hanging and leftChars are present on a character grid.
        let p_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:ind w:left="420" w:leftChars="100" w:hanging="210" w:hangingChars="100"/></w:pPr></w:p>"#
        );
        let doc = Document::parse(&p_xml).unwrap();
        let mut pp = resolver.resolve_paragraph(doc.root_element(), None, None);
        pp.resolve_grid_character_indents(10.5);
        assert!((pp.ind_hanging_pt - 10.5).abs() < 1e-4, "hanging={}", pp.ind_hanging_pt);
        assert!((pp.ind_left_pt - 21.0).abs() < 1e-4, "left={}", pp.ind_left_pt);
    }

    #[test]
    fn clear_shading_with_auto_fill_resets_inherited_paragraph_and_run_shading() {
        let styles = format!(
            r#"<w:styles {W_NS_DECL}>
                <w:style w:type="paragraph" w:styleId="ShadedParent">
                    <w:pPr><w:shd w:val="clear" w:color="auto" w:fill="76923C"/></w:pPr>
                    <w:rPr><w:shd w:val="clear" w:color="auto" w:fill="FFFFCC"/></w:rPr>
                </w:style>
                <w:style w:type="paragraph" w:styleId="ClearedChild">
                    <w:basedOn w:val="ShadedParent"/>
                    <w:pPr><w:shd w:val="clear" w:color="auto" w:fill="auto"/></w:pPr>
                    <w:rPr><w:shd w:val="clear" w:color="auto" w:fill="auto"/></w:rPr>
                </w:style>
                <w:style w:type="paragraph" w:styleId="ColoredChild">
                    <w:basedOn w:val="ShadedParent"/>
                    <w:pPr><w:shd w:val="clear" w:color="auto" w:fill="FFFFCC"/></w:pPr>
                </w:style>
            </w:styles>"#
        );
        let resolver =
            StyleResolver::new(&HashMap::from([("word/styles.xml".into(), styles.into_bytes())]));
        let parent_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="ShadedParent"/></w:pPr><w:r><w:t>A</w:t></w:r></w:p>"#
        );
        let parent_doc = Document::parse(&parent_xml).unwrap();
        let parent = resolver.resolve_paragraph(parent_doc.root_element(), None, None);
        assert_eq!(parent.bg.as_deref(), Some("#76923C"));
        assert_eq!(parent.rpr.bg.as_deref(), Some("#FFFFCC"));

        let child_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="ClearedChild"/></w:pPr><w:r><w:t>B</w:t></w:r></w:p>"#
        );
        let child_doc = Document::parse(&child_xml).unwrap();
        let child = resolver.resolve_paragraph(child_doc.root_element(), None, None);
        assert_eq!(child.bg, None);
        assert_eq!(child.rpr.bg, None);

        let direct_clear_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="ShadedParent"/><w:shd w:val="clear"/></w:pPr><w:r><w:rPr><w:shd w:val="clear" w:fill="auto"/></w:rPr><w:t>C</w:t></w:r></w:p>"#
        );
        let direct_clear_doc = Document::parse(&direct_clear_xml).unwrap();
        let direct_p = resolver.resolve_paragraph(direct_clear_doc.root_element(), None, None);
        assert_eq!(direct_p.bg, None);
        let direct_r = resolver.resolve_run(child_w(direct_clear_doc.root_element(), "r").unwrap(), &parent.rpr);
        assert_eq!(direct_r.bg, None);

        let colored_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="ColoredChild"/></w:pPr></w:p>"#
        );
        let colored_doc = Document::parse(&colored_xml).unwrap();
        let colored = resolver.resolve_paragraph(colored_doc.root_element(), None, None);
        assert_eq!(colored.bg.as_deref(), Some("#FFFFCC"));
    }

    #[test]
    fn document_rels_resolve_nonstandard_styles_settings_and_font_table_parts() {
        let rels = format!(
            r#"<Relationships xmlns="{}">
                <Relationship Id="r1" Type="{}/styles" Target="/word/styles2.xml"/>
                <Relationship Id="r2" Type="{}/settings" Target="/word/settings2.xml"/>
                <Relationship Id="r3" Type="{}/fontTable" Target="/word/fontTable2.xml"/>
                <Relationship Id="r4" Type="{}/webSettings" Target="/word/webSettings2.xml"/>
                <Relationship Id="r5" Type="{}/theme" Target="/word/theme/theme11.xml"/>
            </Relationships>"#,
            crate::xml_util::PKG_REL_NS,
            crate::xml_util::R_NS,
            crate::xml_util::R_NS,
            crate::xml_util::R_NS,
            crate::xml_util::R_NS,
            crate::xml_util::R_NS,
        );
        let styles = format!(
            r#"<w:styles {W_NS_DECL}>
                <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
                    <w:rPr><w:rFonts w:asciiTheme="minorHAnsi"/><w:sz w:val="26"/></w:rPr>
                </w:style>
            </w:styles>"#
        );
        let settings = format!(
            r#"<w:settings {W_NS_DECL}><w:defaultTabStop w:val="500"/><w:evenAndOddHeaders/></w:settings>"#
        );
        let fonts = format!(
            r#"<w:fonts {W_NS_DECL}><w:font w:name="Custom Linked Face"/></w:fonts>"#
        );
        let web = format!(
            r#"<w:webSettings {W_NS_DECL}><w:divs><w:div w:id="7"><w:marLeft w:val="240"/><w:marRight w:val="0"/></w:div></w:divs></w:webSettings>"#
        );
        let theme = format!(
            r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
                <a:majorFont><a:latin typeface="Georgia"/></a:majorFont>
                <a:minorFont><a:latin typeface="Gill Sans MT"/></a:minorFont>
            </a:fontScheme></a:themeElements></a:theme>"#
        );
        let parts = HashMap::from([
            ("word/_rels/document.xml.rels".into(), rels.into_bytes()),
            ("word/styles2.xml".into(), styles.into_bytes()),
            ("word/settings2.xml".into(), settings.into_bytes()),
            ("word/fontTable2.xml".into(), fonts.into_bytes()),
            ("word/webSettings2.xml".into(), web.into_bytes()),
            ("word/theme/theme11.xml".into(), theme.into_bytes()),
        ]);
        let resolver = StyleResolver::new(&parts);
        assert!(resolver.settings.even_and_odd_headers);
        assert!((resolver.settings.default_tab_stop_pt - 25.0).abs() < 1e-6);
        assert_eq!(resolver.theme.minor_latin, "Gill Sans MT");
        assert!(
            resolver
                .theme
                .declared_fonts
                .as_ref()
                .is_some_and(|set| set.contains("custom linked face"))
        );
        let p_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:divId w:val="7"/></w:pPr><w:r><w:t>Hi</w:t></w:r></w:p>"#
        );
        let p_doc = Document::parse(&p_xml).unwrap();
        let pp = resolver.resolve_paragraph(p_doc.root_element(), None, None);
        assert_eq!(pp.rpr.font, "Gill Sans MT");
        assert!((pp.rpr.size_pt - 13.0).abs() < 1e-6);
        assert!((pp.ind_left_pt - 12.0).abs() < 1e-6);
    }

    #[test]
    fn theme_complex_script_resolves_script_font_from_settings_styles_and_body() {
        let theme = format!(
            r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
                <a:majorFont><a:latin typeface="Aptos Display"/><a:cs typeface=""/><a:font script="Arab" typeface="Times New Roman"/><a:font script="Hebr" typeface="David"/></a:majorFont>
                <a:minorFont><a:latin typeface="Aptos"/><a:cs typeface=""/><a:font script="Arab" typeface="Arial"/><a:font script="Hebr" typeface="Arial"/></a:minorFont>
            </a:fontScheme></a:themeElements></a:theme>"#
        );
        let styles_base = format!(
            r#"<w:styles {W_NS_DECL}><w:docDefaults><w:rPrDefault><w:rPr>
                <w:rFonts w:asciiTheme="minorHAnsi" w:cstheme="minorBidi"/>
            </w:rPr></w:rPrDefault></w:docDefaults></w:styles>"#
        );
        let styles_with_bidi = format!(
            r#"<w:styles {W_NS_DECL}><w:docDefaults><w:rPrDefault><w:rPr>
                <w:rFonts w:asciiTheme="minorHAnsi" w:cstheme="minorBidi"/>
                <w:lang w:val="en-US" w:bidi="ar-SA"/>
            </w:rPr></w:rPrDefault></w:docDefaults></w:styles>"#
        );
        let settings_he = format!(
            r#"<w:settings {W_NS_DECL}><w:themeFontLang w:val="en-US" w:bidi="he-IL"/></w:settings>"#
        );
        let doc_arab = format!(r#"<w:document {W_NS_DECL}><w:body><w:p><w:r><w:t>مرحبا</w:t></w:r></w:p></w:body></w:document>"#);

        // 1. settings.xml themeFontLang/@bidi
        let r1 = StyleResolver::new(&HashMap::from([
            ("word/theme/theme1.xml".into(), theme.as_bytes().to_vec()),
            ("word/styles.xml".into(), styles_base.as_bytes().to_vec()),
            ("word/settings.xml".into(), settings_he.into_bytes()),
        ]));
        assert_eq!(r1.theme.major_complex, "David");
        assert_eq!(r1.theme.minor_complex, "Arial");

        // 2. fallback to styles.xml docDefaults/rPr/lang/@bidi
        let r2 = StyleResolver::new(&HashMap::from([
            ("word/theme/theme1.xml".into(), theme.as_bytes().to_vec()),
            ("word/styles.xml".into(), styles_with_bidi.into_bytes()),
        ]));
        assert_eq!(r2.theme.major_complex, "Times New Roman");
        assert_eq!(r2.theme.minor_complex, "Arial");

        // 3. fallback to document.xml Unicode script
        let r3 = StyleResolver::new(&HashMap::from([
            ("word/theme/theme1.xml".into(), theme.into_bytes()),
            ("word/styles.xml".into(), styles_base.into_bytes()),
            ("word/document.xml".into(), doc_arab.into_bytes()),
        ]));
        assert_eq!(r3.theme.minor_complex, "Arial");
        let run_xml = format!(r#"<w:r {W_NS_DECL}><w:rPr><w:rtl/></w:rPr><w:t>مرحبا</w:t></w:r>"#);
        let run_doc = Document::parse(&run_xml).unwrap();
        let run = r3.resolve_run(run_doc.root_element(), &r3.base_rpr());
        assert_eq!(run.font, "Arial");
    }

    #[test]
    fn minor_east_asia_theme_overrides_doc_default_outside_doc_defaults() {
        let theme = format!(
            r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
                <a:majorFont><a:latin typeface="Arial"/><a:ea typeface=""/><a:font script="Jpan" typeface="MS Gothic"/></a:majorFont>
                <a:minorFont><a:latin typeface="Century"/><a:ea typeface=""/><a:font script="Jpan" typeface="MS Mincho"/></a:minorFont>
            </a:fontScheme></a:themeElements></a:theme>"#
        );
        let styles_explicit_dd = format!(
            r#"<w:styles {W_NS_DECL}><w:docDefaults><w:rPrDefault><w:rPr>
                <w:rFonts w:asciiTheme="minorHAnsi" w:eastAsia="MS Gothic"/>
                <w:lang w:val="en-US" w:eastAsia="ja-JP"/>
            </w:rPr></w:rPrDefault></w:docDefaults></w:styles>"#
        );
        let styles_theme_dd = format!(
            r#"<w:styles {W_NS_DECL}><w:docDefaults><w:rPrDefault><w:rPr>
                <w:rFonts w:asciiTheme="minorHAnsi" w:eastAsiaTheme="minorEastAsia"/>
                <w:lang w:val="en-US" w:eastAsia="ja-JP"/>
            </w:rPr></w:rPrDefault></w:docDefaults></w:styles>"#
        );
        let r1 = StyleResolver::new(&HashMap::from([
            ("word/theme/theme1.xml".into(), theme.as_bytes().to_vec()),
            ("word/styles.xml".into(), styles_explicit_dd.into_bytes()),
        ]));
        assert_eq!(r1.base_rpr().east_asia_font.as_deref(), Some("MS Gothic"));
        let run_xml = format!(
            r#"<w:r {W_NS_DECL}><w:rPr><w:rFonts w:asciiTheme="minorEastAsia"
                w:eastAsia="MS Gothic" w:eastAsiaTheme="minorEastAsia"/></w:rPr><w:t>規定</w:t></w:r>"#
        );
        let run_doc = Document::parse(&run_xml).unwrap();
        let resolved_run = r1.resolve_run(run_doc.root_element(), &r1.base_rpr());
        assert_eq!(resolved_run.east_asia_font.as_deref(), Some("MS Mincho"));
        assert_eq!(resolved_run.font, "Century");

        let mark_xml = format!(
            r#"<w:p {W_NS_DECL}><w:pPr><w:rPr>
                <w:rFonts w:ascii="Century" w:asciiTheme="minorEastAsia"
                    w:hAnsiTheme="minorEastAsia" w:eastAsiaTheme="minorEastAsia"/>
            </w:rPr></w:pPr></w:p>"#
        );
        let mark_doc = Document::parse(&mark_xml).unwrap();
        let paragraph = r1.resolve_paragraph(mark_doc.root_element(), None, None);
        assert_eq!(paragraph.p_mark_rpr.unwrap().font, "MS Mincho");

        // Inside docDefaults, minorEastAsia remains unset to preserve fallback semantics.
        let r2 = StyleResolver::new(&HashMap::from([
            ("word/theme/theme1.xml".into(), theme.into_bytes()),
            ("word/styles.xml".into(), styles_theme_dd.into_bytes()),
        ]));
        assert_eq!(r2.base_rpr().east_asia_font, None);
    }

    #[test]
    fn meiryo_ui_paragraph_style_resolves_theme_ms_gothic_when_settings_non_ja() {
        let theme = format!(
            r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
                <a:majorFont><a:latin typeface="Arial"/><a:ea typeface="MS Gothic"/></a:majorFont>
                <a:minorFont><a:latin typeface="Calibri"/><a:ea typeface="MS Mincho"/></a:minorFont>
            </a:fontScheme></a:themeElements></a:theme>"#
        );
        let styles = format!(
            r#"<w:styles {W_NS_DECL}>
                <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
                    <w:name w:val="Normal"/>
                    <w:rPr><w:rFonts w:ascii="Meiryo UI" w:eastAsia="Meiryo UI" w:hAnsi="Meiryo UI"/></w:rPr>
                </w:style>
                <w:style w:type="character" w:styleId="StrongChar">
                    <w:name w:val="StrongChar"/>
                    <w:rPr><w:rFonts w:eastAsia="Meiryo UI"/></w:rPr>
                </w:style>
            </w:styles>"#
        );
        let p_xml = format!(r#"<w:p {W_NS_DECL}><w:r><w:t>概要</w:t></w:r></w:p>"#);
        let p_doc = Document::parse(&p_xml).unwrap();
        let r_non_ja = StyleResolver::new(&HashMap::from([
            ("word/theme/theme1.xml".into(), theme.as_bytes().to_vec()),
            ("word/styles.xml".into(), styles.as_bytes().to_vec()),
        ]));
        let pp = r_non_ja.resolve_paragraph(p_doc.root_element(), None, None);
        assert_eq!(pp.rpr.east_asia_font.as_deref(), Some("MS Gothic"));
        let char_run_xml = format!(
            r#"<w:r {W_NS_DECL}><w:rPr><w:rStyle w:val="StrongChar"/></w:rPr><w:t>見出し</w:t></w:r>"#
        );
        let char_run_doc = Document::parse(&char_run_xml).unwrap();
        let char_run = r_non_ja.resolve_run(char_run_doc.root_element(), &pp.rpr);
        assert_eq!(char_run.east_asia_font.as_deref(), Some("Meiryo UI"));

        // Explicit `ja-JP` themeFontLang in settings preserves `Meiryo UI`.
        let settings_ja = format!(
            r#"<w:settings {W_NS_DECL}><w:themeFontLang w:val="en-US" w:eastAsia="ja-JP"/></w:settings>"#
        );
        let styles_bytes_for_c15 = styles.as_bytes().to_vec();
        let r_ja = StyleResolver::new(&HashMap::from([
            ("word/theme/theme1.xml".into(), theme.into_bytes()),
            ("word/styles.xml".into(), styles.into_bytes()),
            ("word/settings.xml".into(), settings_ja.into_bytes()),
        ]));
        let pp_ja = r_ja.resolve_paragraph(p_doc.root_element(), None, None);
        assert_eq!(pp_ja.rpr.east_asia_font.as_deref(), Some("Meiryo UI"));

        // Under Word 2013+ (`compatibilityMode="15"`) with `ja-JP` themeFontLang and an empty
        // East Asian font scheme (`<a:ea typeface=""/>` with no `Jpan` entry), paragraph styles
        // declaring `Meiryo UI` resolve East Asian runs to `Yu Gothic`.
        let empty_ea_theme = format!(
            r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
                <a:majorFont><a:latin typeface="Century Gothic"/><a:ea typeface=""/><a:cs typeface=""/></a:majorFont>
                <a:minorFont><a:latin typeface="Garamond"/><a:ea typeface=""/><a:cs typeface=""/></a:minorFont>
            </a:fontScheme></a:themeElements></a:theme>"#
        );
        let settings_ja_c15 = format!(
            r#"<w:settings {W_NS_DECL}>
                <w:themeFontLang w:val="en-US" w:eastAsia="ja-JP"/>
                <w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/></w:compat>
            </w:settings>"#
        );
        let r_ja_c15 = StyleResolver::new(&HashMap::from([
            ("word/theme/theme1.xml".into(), empty_ea_theme.into_bytes()),
            ("word/styles.xml".into(), styles_bytes_for_c15),
            ("word/settings.xml".into(), settings_ja_c15.into_bytes()),
        ]));
        let pp_ja_c15 = r_ja_c15.resolve_paragraph(p_doc.root_element(), None, None);
        assert_eq!(pp_ja_c15.rpr.east_asia_font.as_deref(), Some("Yu Gothic"));
    }

    #[test]
    fn font_table_alt_name_resolves_absent_non_embedded_font() {
        let font_table = format!(
            r#"<w:fonts {W_NS_DECL}>
                <w:font w:name="Missing Ornamental Script">
                    <w:altName w:val="Times New Roman"/>
                </w:font>
                <w:font w:name="Embedded Custom Face">
                    <w:altName w:val="Times New Roman"/>
                    <w:embedRegular r:id="rId1" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"/>
                </w:font>
            </w:fonts>"#
        );
        let resolver = StyleResolver::new(&HashMap::from([(
            "word/fontTable.xml".into(),
            font_table.into_bytes(),
        )]));
        assert_eq!(
            resolver.font_alt_names.get("missing ornamental script").map(String::as_str),
            Some("Times New Roman")
        );
        assert!(!resolver.font_alt_names.contains_key("embedded custom face"));
        if crate::metrics::has_exact_font("Times New Roman")
            || crate::metrics::has_exact_font("Liberation Serif")
        {
            assert_eq!(
                resolver.resolve_font_alt("Missing Ornamental Script"),
                Some("Times New Roman")
            );
            let run_xml = format!(
                r#"<w:r {W_NS_DECL}><w:rPr><w:rFonts w:ascii="Missing Ornamental Script" w:hAnsi="Missing Ornamental Script" w:cs="Missing Ornamental Script"/><w:rtl/></w:rPr><w:t>نص</w:t></w:r>"#
            );
            let run_doc = Document::parse(&run_xml).unwrap();
            let resolved = resolver.resolve_run(run_doc.root_element(), &resolver.base_rpr());
            assert_eq!(resolved.font, "Times New Roman");
        }
    }

    #[test]
    fn duplicate_ppr_children_merge_in_document_order() {
        let styles = format!(
            r#"<w:styles {W_NS_DECL}>
                <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
                    <w:name w:val="Normal"/>
                </w:style>
                <w:style w:type="paragraph" w:styleId="CaptionStyle">
                    <w:name w:val="CaptionStyle"/>
                    <w:rPr><w:i/></w:rPr>
                </w:style>
            </w:styles>"#
        );
        let resolver = StyleResolver::new(&HashMap::from([(
            "word/styles.xml".into(),
            styles.into_bytes(),
        )]));
        let p_xml = format!(
            r#"<w:p {W_NS_DECL}>
                <w:pPr><w:jc w:val="center"/></w:pPr>
                <w:pPr><w:jc w:val="start"/><w:spacing w:before="200"/><w:pStyle w:val="CaptionStyle"/></w:pPr>
                <w:r><w:t>Caption</w:t></w:r>
            </w:p>"#
        );
        let p_doc = Document::parse(&p_xml).unwrap();
        let pp = resolver.resolve_paragraph(p_doc.root_element(), None, None);
        assert_eq!(pp.style_id.as_deref(), Some("CaptionStyle"));
        assert_eq!(pp.align, "left");
        assert!((pp.space_before_pt - 10.0).abs() < 1e-6);
        assert!(pp.rpr.italic);
    }

    #[test]
    fn duplicate_children_inside_single_ppr_and_rpr_use_last_wins() {
        let resolver = StyleResolver::new(&HashMap::new());
        let p_xml = format!(
            r#"<w:p {W_NS_DECL}>
                <w:pPr>
                    <w:jc w:val="left"/>
                    <w:jc w:val="center"/>
                    <w:spacing w:before="120" w:after="60"/>
                    <w:spacing w:before="240" w:after="160"/>
                    <w:ind w:left="200"/>
                    <w:ind w:left="400"/>
                </w:pPr>
                <w:r>
                    <w:rPr>
                        <w:rFonts w:ascii="Arial" w:hAnsi="Arial"/>
                        <w:rFonts w:ascii="Georgia" w:hAnsi="Georgia"/>
                        <w:sz w:val="20"/>
                        <w:sz w:val="28"/>
                        <w:b/>
                        <w:b w:val="0"/>
                    </w:rPr>
                    <w:t>Sample</w:t>
                </w:r>
            </w:p>"#
        );
        let doc = Document::parse(&p_xml).unwrap();
        let pp = resolver.resolve_paragraph(doc.root_element(), None, None);
        assert_eq!(pp.align, "center");
        assert!((pp.space_before_pt - 12.0).abs() < 1e-6);
        assert!((pp.space_after_pt - 8.0).abs() < 1e-6);
        assert!((pp.ind_left_pt - 20.0).abs() < 1e-6);

        let r_el = doc.root_element().children().find(|c| is_w(*c, "r")).unwrap();
        let rr = resolver.resolve_run(r_el, &pp.rpr);
        assert_eq!(rr.font, "Georgia");
        assert!((rr.size_pt - 14.0).abs() < 1e-6);
        assert!(!rr.bold);
    }

    #[test]
    fn balance_single_byte_double_byte_width_expands_zh_space_runs() {
        let settings_zh = format!(
            r#"<w:settings {W_NS_DECL}>
                <w:themeFontLang w:val="en-US" w:eastAsia="zh-CN"/>
                <w:compat><w:balanceSingleByteDoubleByteWidth/></w:compat>
            </w:settings>"#
        );
        let styles = format!(
            r#"<w:styles {W_NS_DECL}>
                <w:docDefaults><w:rPrDefault><w:rPr>
                    <w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/>
                    <w:sz w:val="24"/>
                </w:rPr></w:rPrDefault></w:docDefaults>
            </w:styles>"#
        );
        let r_zh = StyleResolver::new(&HashMap::from([
            ("word/settings.xml".into(), settings_zh.into_bytes()),
            ("word/styles.xml".into(), styles.as_bytes().to_vec()),
        ]));
        assert!(r_zh.settings.balance_single_byte_double_byte_width);
        assert!(r_zh.is_balance_east_asia_spaces());

        let short_spaces = " ".repeat(12);
        let long_spaces = " ".repeat(40);
        let p_xml = format!(
            r#"<w:p {W_NS_DECL}>
                <w:r><w:t>x</w:t></w:r>
                <w:r><w:t xml:space="preserve">{short_spaces}</w:t></w:r>
                <w:r><w:t xml:space="preserve">{long_spaces}</w:t></w:r>
            </w:p>"#
        );
        let doc = Document::parse(&p_xml).unwrap();
        let pp = r_zh.resolve_paragraph(doc.root_element(), None, None);
        let runs: Vec<Node> = doc.root_element().children().filter(|c| is_w(*c, "r")).collect();

        // Short/medium pure-space run uses positive tracking (`#h(...)`, zero glyphs).
        let short_rpr = r_zh.resolve_run(runs[1], &pp.rpr);
        assert!((short_rpr.tracking_pt - 3.0).abs() < 0.05);
        assert_eq!(short_rpr.text_scale_pct, 100);

        // Very long (>34 spaces) pure-space run scales width so line wrapping still works.
        let long_rpr = r_zh.resolve_run(runs[2], &pp.rpr);
        assert!(long_rpr.tracking_pt.abs() < 0.01);
        assert_eq!(long_rpr.text_scale_pct, 200);

        // Without `<w:balanceSingleByteDoubleByteWidth/>`, neither tracking nor scale changes.
        let r_plain = StyleResolver::new(&HashMap::from([
            ("word/styles.xml".into(), styles.into_bytes()),
        ]));
        let pp_plain = r_plain.resolve_paragraph(doc.root_element(), None, None);
        let short_plain = r_plain.resolve_run(runs[1], &pp_plain.rpr);
        assert!(short_plain.tracking_pt.abs() < 0.01);
        assert_eq!(short_plain.text_scale_pct, 100);
    }

    #[test]
    fn numbering_suppression_preserves_non_list_and_direct_indentation() {
        let styles = format!(r#"<w:styles {W_NS_DECL}>
            <w:style w:type="paragraph" w:styleId="Base">
              <w:pPr><w:ind w:left="120"/></w:pPr>
            </w:style>
            <w:style w:type="paragraph" w:styleId="List">
              <w:basedOn w:val="Base"/>
              <w:pPr><w:numPr><w:numId w:val="1"/></w:numPr>
                <w:ind w:left="0" w:firstLine="0"/></w:pPr>
            </w:style>
            <w:style w:type="paragraph" w:styleId="Derived">
              <w:basedOn w:val="List"/>
              <w:pPr><w:ind w:left="720" w:right="80" w:hanging="120"/>
                <w:spacing w:after="100"/></w:pPr>
            </w:style>
        </w:styles>"#);
        let resolver = StyleResolver::new(&HashMap::from([
            ("word/styles.xml".into(), styles.into_bytes()),
        ]));
        let resolve = |style: &str, direct: &str| {
            let xml = format!(
                r#"<w:p {W_NS_DECL}><w:pPr><w:pStyle w:val="{style}"/>{direct}</w:pPr></w:p>"#,
            );
            let doc = Document::parse(&xml).unwrap();
            resolver.resolve_paragraph(doc.root_element(), None, None)
        };
        let cancel = r#"<w:numPr><w:numId w:val="0"/></w:numPr>"#;
        let with_level = format!(r#"{cancel}<w:numPr><w:ilvl w:val="0"/></w:numPr>"#);
        let plain = resolve("Derived", &with_level);
        assert_eq!(plain.num_id, Some(0));
        assert_eq!(plain.ind_left_pt, 0.0);
        assert_eq!(plain.ind_hanging_pt, 0.0);
        assert_eq!(plain.ind_right_pt, 4.0);
        assert_eq!(plain.space_after_pt, 5.0);

        let numbered = resolve("Derived", "");
        assert_eq!(numbered.num_id, Some(1));
        assert_eq!(numbered.ind_left_pt, 36.0);
        assert_eq!(numbered.ind_hanging_pt, 6.0);
        assert_eq!(resolve("Base", cancel).ind_left_pt, 6.0);
        let direct = format!(r#"{cancel}<w:ind w:left="240" w:hanging="60"/>"#);
        let plain = resolve("Derived", &direct);
        assert_eq!(plain.ind_left_pt, 12.0);
        assert_eq!(plain.ind_hanging_pt, 3.0);
    }

    #[test]
    fn sole_visible_body_omath_promotes_alignment_and_skips_lists() {
        let resolver = StyleResolver::new(&HashMap::new());
        let doc_xml = format!(
            r#"<w:body {W_NS_DECL} xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
                <w:p>
                    <w:pPr><w:jc w:val="both"/><w:ind w:firstLine="720"/></w:pPr>
                    <m:oMath><m:r><m:t>x=1</m:t></m:r></m:oMath>
                    <w:r><w:rPr/></w:r>
                </w:p>
                <w:p>
                    <w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>
                    <m:oMath><m:r><m:t>y=2</m:t></m:r></m:oMath>
                </w:p>
                <w:p>
                    <w:pPr><w:jc w:val="left"/></w:pPr>
                    <m:oMath><m:r><m:t>z=3</m:t></m:r></m:oMath>
                </w:p>
            </w:body>"#
        );
        let doc = Document::parse(&doc_xml).unwrap();
        let paras: Vec<Node> = doc.root_element().children().filter(|c| is_w(*c, "p")).collect();

        let p0 = resolver.resolve_paragraph(paras[0], None, None);
        assert_eq!(p0.align, "center");
        assert_eq!(p0.ind_first_pt, 0.0);

        let p1 = resolver.resolve_paragraph(paras[1], None, None);
        assert_eq!(p1.align, "left");

        let p2 = resolver.resolve_paragraph(paras[2], None, None);
        assert_eq!(p2.align, "left");
    }

    #[test]
    fn table_style_based_on_applies_whole_table_before_conditional_tbl_style_pr() {
        let styles = format!(
            r#"<w:styles {W_NS_DECL}>
                <w:style w:type="table" w:styleId="BaseTbl">
                    <w:pPr><w:jc w:val="left"/></w:pPr>
                    <w:rPr><w:color w:val="111111"/></w:rPr>
                    <w:tblStylePr w:type="firstRow">
                        <w:pPr><w:jc w:val="center"/></w:pPr>
                        <w:rPr><w:b/><w:color w:val="AA0000"/></w:rPr>
                    </w:tblStylePr>
                    <w:tblStylePr w:type="nwCell">
                        <w:rPr><w:color w:val="00AA00"/></w:rPr>
                    </w:tblStylePr>
                </w:style>
                <w:style w:type="table" w:styleId="ChildTbl">
                    <w:basedOn w:val="BaseTbl"/>
                    <w:pPr><w:jc w:val="right"/></w:pPr>
                    <w:rPr><w:color w:val="222222"/></w:rPr>
                    <w:tblStylePr w:type="band1Horz">
                        <w:rPr><w:color w:val="0000AA"/></w:rPr>
                    </w:tblStylePr>
                </w:style>
            </w:styles>"#
        );
        let resolver = StyleResolver::new(&HashMap::from([(
            "word/styles.xml".into(),
            styles.into_bytes(),
        )]));
        let p_xml = format!(r#"<w:p {W_NS_DECL}><w:r><w:t>H</w:t></w:r></w:p>"#);
        let doc = Document::parse(&p_xml).unwrap();
        let p = doc.root_element();

        // Inherited conditional firstRow must override child wholeTable alignment/color.
        let hdr_ctx = HashMap::from([
            ("firstRow".to_string(), true),
            ("band1Horz".to_string(), true),
        ]);
        let hdr = resolver.resolve_paragraph(p, Some("ChildTbl"), Some(&hdr_ctx));
        assert_eq!(hdr.align, "center");
        assert!(hdr.rpr.bold);
        assert_eq!(hdr.rpr.color.as_deref(), Some("#AA0000"));

        // Corner cell (nwCell) takes priority over firstRow (MS-OI29500 §2.1.246).
        let corner_ctx = HashMap::from([
            ("firstRow".to_string(), true),
            ("nwCell".to_string(), true),
        ]);
        let corner = resolver.resolve_paragraph(p, Some("ChildTbl"), Some(&corner_ctx));
        assert_eq!(corner.align, "center");
        assert_eq!(corner.rpr.color.as_deref(), Some("#00AA00"));

        // Plain body cell gets child wholeTable over base wholeTable.
        let body = resolver.resolve_paragraph(p, Some("ChildTbl"), None);
        assert_eq!(body.align, "right");
        assert!(!body.rpr.bold);
        assert_eq!(body.rpr.color.as_deref(), Some("#222222"));
    }

    #[test]
    fn quoted_css_font_stack_without_font_table_falls_back_to_cambria() {
        let p_xml = format!(
            r#"<w:p {W_NS_DECL}><w:r><w:rPr><w:rFonts w:ascii="&quot;Open Sans&quot;, sans-serif" w:hAnsi="&quot;Open Sans&quot;, sans-serif"/></w:rPr><w:t>Hello</w:t></w:r></w:p>"#
        );
        let doc = Document::parse(&p_xml).unwrap();
        let run = doc.root_element().first_element_child().unwrap();

        let no_ft = StyleResolver::new(&HashMap::new());
        assert_eq!(no_ft.resolve_run(run, &no_ft.base_rpr()).font, "Cambria");

        let with_ft = StyleResolver::new(&HashMap::from([(
            "word/fontTable.xml".into(),
            format!(r#"<w:fonts {W_NS_DECL}><w:font w:name="Arial"/></w:fonts>"#).into_bytes(),
        )]));
        assert_eq!(
            with_ft.resolve_run(run, &with_ft.base_rpr()).font,
            "\"Open Sans\", sans-serif"
        );
    }

    #[test]
    fn clr_scheme_mapping_and_sys_clr_fallback_resolve_theme_colors() {
        let theme_xml = r#"<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
          <a:themeElements>
            <a:clrScheme name="Custom">
              <a:dk1><a:sysClr val="windowText"/></a:dk1>
              <a:lt1><a:sysClr val="window"/></a:lt1>
              <a:dk2><a:srgbClr val="112233"/></a:dk2>
              <a:lt2><a:srgbClr val="EAEAEA"/></a:lt2>
              <a:accent1><a:srgbClr val="AA0000"/></a:accent1>
              <a:accent2><a:srgbClr val="00AA00"/></a:accent2>
              <a:accent3><a:srgbClr val="0000AA"/></a:accent3>
              <a:accent4><a:srgbClr val="AAAA00"/></a:accent4>
              <a:accent5><a:srgbClr val="00AAAA"/></a:accent5>
              <a:accent6><a:srgbClr val="AA00AA"/></a:accent6>
              <a:hlink><a:srgbClr val="123456"/></a:hlink>
              <a:folHlink><a:srgbClr val="654321"/></a:folHlink>
            </a:clrScheme>
          </a:themeElements>
        </a:theme>"#;
        let settings_xml = format!(
            r#"<w:settings {W_NS_DECL}>
              <w:clrSchemeMapping w:bg1="dark1" w:t1="light1" w:bg2="light2" w:t2="dark2" w:accent1="accent3" w:accent2="accent1" w:hyperlink="followedHyperlink" w:followedHyperlink="hyperlink"/>
            </w:settings>"#
        );
        let parts = HashMap::from([
            ("word/theme/theme1.xml".to_string(), theme_xml.as_bytes().to_vec()),
            ("word/settings.xml".to_string(), settings_xml.into_bytes()),
        ]);
        let theme = parse_theme(&parts);
        assert_eq!(theme.colors.get("dk1").map(String::as_str), Some("#000000"));
        assert_eq!(theme.colors.get("lt1").map(String::as_str), Some("#FFFFFF"));
        assert_eq!(theme.colors.get("background1").map(String::as_str), Some("#000000"));
        assert_eq!(theme.colors.get("text1").map(String::as_str), Some("#FFFFFF"));
        assert_eq!(theme.colors.get("accent1").map(String::as_str), Some("#0000AA"));
        assert_eq!(theme.colors.get("accent2").map(String::as_str), Some("#AA0000"));
        assert_eq!(theme.colors.get("hlink").map(String::as_str), Some("#654321"));
        assert_eq!(theme.colors.get("folHlink").map(String::as_str), Some("#123456"));
    }
}
