//! Per-document native faces for Word's optional complex-script families.
use crate::metrics::{CHINESE_CLOUD_FAMILIES, contains_cjk_utf8};
use crate::embedded_fonts::EmbeddedFont;
use crate::xml_util::{A_NS, attr_w, child_ns, child_w, desc_ns, is_ns, is_w};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use ttf_parser::{Face, Permissions, name_id};

const ARABIC: &[&str] = &[
    "Simplified Arabic",
    "Traditional Arabic",
    "Arabic Typesetting",
    "Sakkal Majalla",
    "Urdu Typesetting",
];
const HEBREW: &[&str] = &["David", "FrankRuehl", "Miriam", "Narkisim"];
const FAMILY_NEEDLES: &[&[u8]] = &[
    b"simplified arabic",
    b"traditional arabic",
    b"arabic typesetting",
    b"sakkal majalla",
    b"urdu typesetting",
    b"david",
    b"frankruehl",
    b"miriam",
    b"narkisim",
];

/// CJK CloudFonts families that Windows Word downloads on demand into
/// `Microsoft\FontCache\4\CloudFonts\<Family>` and whose metrics improve native
/// Windows Word parity without regressing `docGrid` or legacy baselines.
const CJK_CLOUD_FAMILIES: &[(&str, &[&str])] = &[
    ("Meiryo", &["meiryo", "\u{30e1}\u{30a4}\u{30ea}\u{30aa}"]),
    ("Meiryo UI", &["meiryo ui", "\u{30e1}\u{30a4}\u{30ea}\u{30aa} ui"]),
    ("KaiTi", &["kaiti", "simkai", "\u{6977}\u{4f53}", "\u{6977}\u{9ad4}"]),
    ("FangSong", &["fangsong", "simfang", "\u{4eff}\u{5b8b}"]),
    (
        "PMingLiU",
        &[
            "pmingliu",
            "mingliu",
            "\u{65b0}\u{7d30}\u{660e}\u{9ad4}",
            "\u{65b0}\u{7ec6}\u{660e}\u{4f53}",
            "\u{7d30}\u{660e}\u{9ad4}",
            "\u{7ec6}\u{660e}\u{4f53}",
        ],
    ),
    (
        "MS Mincho",
        &[
            "ms mincho",
            "ms-mincho",
            "\u{ff2d}\u{ff33} \u{660e}\u{671d}",
            "\u{ff2d}\u{ff33}\u{660e}\u{671d}",
            "ms \u{660e}\u{671d}",
        ],
    ),
    (
        "DengXian",
        &[
            "dengxian",
            "\u{7b49}\u{7ebf}",
            "\u{7b49}\u{7dda}",
            "dengxian light",
            "\u{7b49}\u{7ebf} light",
            "\u{7b49}\u{7dda} light",
        ],
    ),
    ("SimHei", &["simhei", "\u{9ed1}\u{4f53}", "\u{9ed1}\u{9ad4}"]),
    (
        "MS PMincho",
        &[
            "ms pmincho",
            "ms-pmincho",
            "\u{ff2d}\u{ff33} \u{ff30}\u{660e}\u{671d}",
            "\u{ff2d}\u{ff33}\u{ff30}\u{660e}\u{671d}",
            "ms p\u{660e}\u{671d}",
        ],
    ),
    ("Yu Mincho", &["yu mincho", "\u{6e38}\u{660e}\u{671d}"]),
    (
        "HGMaruGothicMPRO",
        &[
            "hgmarugothicmpro",
            "HG\u{4e38}\u{ff7a}\u{ff9e}\u{ff7c}\u{ff6f}\u{ff78}M-PRO",
        ],
    ),
    (
        "HGPGothicE",
        &[
            "hgpgothice",
            "hgp\u{5275}\u{82f1}\u{89d2}\u{ff7a}\u{ff9e}\u{ff7c}\u{ff6f}\u{ff78}ub",
            "hgp\u{ff7a}\u{ff9e}\u{ff7c}\u{ff6f}\u{ff78}e",
        ],
    ),
    ("HGPMinchoE", &["hgpminchoe", "hgp\u{660e}\u{671d}e"]),
    ("Klee One", &["klee one", "\u{30af}\u{30ec}\u{30fc} one"]),
];

/// Indic and Southeast Asian CloudFonts loaded on demand when the matching Unicode script
/// appears in document story text.
const RARE_SCRIPT_CLOUD_FAMILIES: &[(&str, u32, u32, &[u8])] = &[
    ("Aparajita", 0x0900, 0x097F, b"aparajita"),
    ("Kokila", 0x0900, 0x097F, b"kokila"),
    ("Vrinda", 0x0980, 0x09FF, b"vrinda"),
    ("Raavi", 0x0A00, 0x0A7F, b"raavi"),
    ("Shruti", 0x0A80, 0x0AFF, b"shruti"),
    ("Latha", 0x0B80, 0x0BFF, b"latha"),
    ("Vijaya", 0x0B80, 0x0BFF, b"vijaya"),
    ("Gautami", 0x0C00, 0x0C7F, b"gautami"),
    ("Tunga", 0x0C80, 0x0CFF, b"tunga"),
    ("Kartika", 0x0D00, 0x0D7F, b"kartika"),
    ("Browallia New", 0x0E00, 0x0E7F, b"browallia"),
    ("DokChampa", 0x0E80, 0x0EFF, b"dokchampa"),
    ("Lao UI", 0x0E80, 0x0EFF, b"lao ui"),
];

fn is_theme_part(path: &str) -> bool {
    path.starts_with("word/theme/") && path.ends_with(".xml")
}

fn is_style_or_numbering(path: &str) -> bool {
    path.strip_prefix("word/").is_some_and(|part| {
        part == "styles.xml"
            || part == "numbering.xml"
            || ((part.starts_with("styles") || part.starts_with("numbering"))
                && part.ends_with(".xml"))
    })
}

fn match_cjk_cloud_family(raw: &str) -> Option<&'static str> {
    let low = raw.trim().to_lowercase();
    for &(canon, aliases) in CJK_CLOUD_FAMILIES.iter().chain(CHINESE_CLOUD_FAMILIES) {
        if aliases.iter().any(|&a| a.to_lowercase() == low) {
            return Some(canon);
        }
    }
    None
}

fn cjk_theme_cloud_family(parts: &HashMap<String, Vec<u8>>) -> Option<&'static str> {
    let settings = roxmltree::Document::parse(
        std::str::from_utf8(parts.get("word/settings.xml")?).ok()?,
    )
    .ok()?;
    let lang = child_w(settings.root_element(), "themeFontLang")
        .and_then(|n| attr_w(n, "eastAsia"))?;
    let script = crate::styles::Theme::ea_script_for_lang(lang)?;
    if !matches!(script, "Jpan" | "Hans" | "Hant") {
        return None;
    }
    let styles = roxmltree::Document::parse(
        std::str::from_utf8(parts.get("word/styles.xml")?).ok()?,
    )
    .ok()?;
    let defaults = child_w(styles.root_element(), "docDefaults")?;
    let rpr = child_w(child_w(defaults, "rPrDefault")?, "rPr")?;
    let fonts = child_w(rpr, "rFonts")?;
    let group_name = match attr_w(fonts, "eastAsiaTheme")? {
        "majorEastAsia" => "majorFont",
        "minorEastAsia" => "minorFont",
        _ => return None,
    };
    let theme_bytes = crate::styles::theme_part(parts)?;
    let theme = roxmltree::Document::parse(std::str::from_utf8(theme_bytes).ok()?).ok()?;
    let scheme = desc_ns(theme.root_element(), A_NS, "fontScheme")?;
    let group = child_ns(scheme, A_NS, group_name)?;
    let face = child_ns(group, A_NS, "ea")
        .and_then(|n| n.attribute("typeface"))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            group
                .children()
                .filter(|n| is_ns(*n, A_NS, "font") && n.attribute("script") == Some(script))
                .filter_map(|n| n.attribute("typeface"))
                .find(|s| !s.is_empty())
        })?;
    let canon = match_cjk_cloud_family(face)?;
    let matches_script = match script {
        "Jpan" => matches!(canon, "Yu Mincho" | "MS Mincho" | "MS PMincho"),
        "Hans" => matches!(canon, "DengXian" | "SimHei" | "KaiTi" | "FangSong"),
        "Hant" => canon == "PMingLiU",
        _ => false,
    };
    if !matches_script {
        return None;
    }
    if canon == "DengXian" && has_narrow_lines_doc_grid(parts) {
        return None;
    }
    Some(canon)
}

fn has_narrow_lines_doc_grid(parts: &HashMap<String, Vec<u8>>) -> bool {
    let Some(bytes) = parts.get("word/document.xml") else {
        return false;
    };
    if !bytes.windows(7).any(|w| w == b"docGrid") {
        return false;
    }
    let Ok(xml) = std::str::from_utf8(bytes) else {
        return false;
    };
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return false;
    };
    doc.descendants().any(|node| {
        node.is_element()
            && is_w(node, "docGrid")
            && attr_w(node, "type").is_some_and(|t| t.eq_ignore_ascii_case("lines"))
            && attr_w(node, "linePitch")
                .and_then(|v| v.trim().parse::<u32>().ok())
                .is_some_and(|pitch| pitch > 0 && pitch <= 325)
    })
}

fn has_japanese_theme_lang(parts: &HashMap<String, Vec<u8>>) -> bool {
    parts
        .get("word/settings.xml")
        .and_then(|b| std::str::from_utf8(b).ok())
        .and_then(|s| roxmltree::Document::parse(s).ok())
        .and_then(|doc| child_w(doc.root_element(), "themeFontLang").and_then(|n| attr_w(n, "eastAsia")).map(str::to_string))
        .is_some_and(|lang| lang.trim().split(['-', '_']).next().is_some_and(|p| p.eq_ignore_ascii_case("ja")))
}

fn cjk_cloud_candidates_in_bytes(parts: &HashMap<String, Vec<u8>>) -> BTreeSet<&'static str> {
    let ja_lang = has_japanese_theme_lang(parts);
    let mut found = BTreeSet::new();
    for (path, data) in parts {
        if !story(path) && !is_style_or_numbering(path) {
            continue;
        }
        for &(canon, aliases) in CJK_CLOUD_FAMILIES.iter().chain(CHINESE_CLOUD_FAMILIES) {
            if canon == "Yu Mincho" && !ja_lang && !story(path) {
                continue;
            }
            if found.contains(canon) {
                continue;
            }
            let hit = aliases.iter().any(|alias| {
                if alias.is_ascii() {
                    contains_ascii_ci(data, alias.as_bytes())
                } else {
                    let needle = alias.as_bytes();
                    data.windows(needle.len()).any(|w| w == needle)
                }
            });
            if hit {
                found.insert(canon);
            }
        }
    }
    if found.is_empty() {
        return found;
    }
    let has_cjk_story = parts
        .iter()
        .any(|(path, data)| story(path) && (contains_cjk_utf8(data) || contains_ascii_ci(data, b"&#")));
    if !has_cjk_story {
        found.clear();
    }
    found
}

static LOCAL_ROOT_CACHE: OnceLock<Option<PathBuf>> = OnceLock::new();
static CLOUD_FACES_CACHE: OnceLock<RwLock<HashMap<&'static str, Vec<EmbeddedFont>>>> =
    OnceLock::new();
static CLOUD_DIRS_CACHE: OnceLock<HashMap<String, (String, PathBuf)>> = OnceLock::new();
static LATIN_CLOUD_CACHE: OnceLock<RwLock<HashMap<String, Vec<EmbeddedFont>>>> = OnceLock::new();

fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let n = needle_lower.len();
    if n == 0 || haystack.len() < n {
        return false;
    }
    let first_lo = needle_lower[0];
    let first_hi = first_lo.to_ascii_uppercase();
    let limit = haystack.len() - n;
    let mut i = 0;
    while i <= limit {
        let b = haystack[i];
        if (b == first_lo || b == first_hi)
            && haystack[i..i + n].eq_ignore_ascii_case(needle_lower)
        {
            return true;
        }
        i += 1;
    }
    false
}

fn contains_devanagari_utf8(data: &[u8]) -> bool {
    // UTF-8 encoding of U+0900..=U+097F starts with 0xE0 followed by 0xA4 or 0xA5.
    data.windows(2)
        .any(|w| w[0] == 0xE0 && (w[1] == 0xA4 || w[1] == 0xA5))
}

fn may_reference_optional_family(parts: &HashMap<String, Vec<u8>>) -> bool {
    parts.iter().any(|(path, data)| {
        (story(path) || matches!(path.as_str(), "word/styles.xml" | "word/numbering.xml"))
            && FAMILY_NEEDLES
                .iter()
                .any(|needle| contains_ascii_ci(data, needle))
    })
}

fn optional_complex_theme_faces(parts: &HashMap<String, Vec<u8>>) -> [Option<String>; 2] {
    let theme = crate::styles::theme_part(parts)
        .filter(|data| FAMILY_NEEDLES.iter().any(|needle| contains_ascii_ci(data, needle)))
        .and_then(|data| std::str::from_utf8(data).ok())
        .and_then(|xml| roxmltree::Document::parse(xml).ok());
    theme.as_ref().map_or([None, None], |doc| {
        super::complex_theme::complex_theme_faces(parts, doc)
    })
}

fn story(path: &str) -> bool {
    path.strip_prefix("word/").is_some_and(|part| {
        matches!(part, "document.xml" | "footnotes.xml" | "endnotes.xml")
            || ((part.starts_with("header") || part.starts_with("footer"))
                && part.ends_with(".xml"))
    })
}

fn requested_families(parts: &HashMap<String, Vec<u8>>) -> BTreeSet<&'static str> {
    let mut requested = BTreeSet::new();
    let has_deva_bytes = parts.iter().any(|(path, data)| {
        story(path)
            && (contains_devanagari_utf8(data)
                || contains_ascii_ci(data, b"&#x09")
                || contains_ascii_ci(data, b"&#23")
                || contains_ascii_ci(data, b"&#24"))
    });
    if has_deva_bytes {
        let has_devanagari = parts.iter().any(|(path, contents)| {
            story(path)
                && std::str::from_utf8(contents)
                    .ok()
                    .and_then(|xml| roxmltree::Document::parse(xml).ok())
                    .is_some_and(|doc| {
                        doc.descendants().any(|n| {
                            (is_w(n, "t") || is_w(n, "delText"))
                                && n.text()
                                    .unwrap_or_default()
                                    .chars()
                                    .any(|c| ('\u{0900}'..='\u{097F}').contains(&c))
                        })
                    })
        });
        if has_devanagari {
            requested.insert("Mangal");
        }
    }
    // Check Indic / Thai / Lao CloudFonts on demand when both the family needle (or matching
    // script range in 0x0900..=0x0EFF) appears in the package.
    let has_indic_sea_bytes = parts.iter().any(|(path, data)| {
        story(path)
            && data
                .windows(2)
                .any(|w| w[0] == 0xE0 && (0xA4..=0xBB).contains(&w[1]))
    });
    if has_indic_sea_bytes {
        let mut story_chars_mask: Vec<u32> = Vec::new();
        for (path, contents) in parts {
            if !story(path) {
                continue;
            }
            if let Ok(xml) = std::str::from_utf8(contents) {
                for ch in xml.chars() {
                    let cp = ch as u32;
                    if (0x0900..=0x0EFF).contains(&cp) {
                        let block = cp & !0x7F;
                        if !story_chars_mask.contains(&block) {
                            story_chars_mask.push(block);
                        }
                    }
                }
            }
        }
        for &(family, lo, hi, needle) in RARE_SCRIPT_CLOUD_FAMILIES {
            let block = lo & !0x7F;
            let _ = hi;
            if !story_chars_mask.contains(&block) {
                continue;
            }
            let mentioned = parts.iter().any(|(path, data)| {
                (story(path) || is_style_or_numbering(path) || is_theme_part(path))
                    && contains_ascii_ci(data, needle)
            });
            if mentioned {
                requested.insert(family);
            }
        }
    }
    let cjk_candidates = cjk_cloud_candidates_in_bytes(parts);
    let theme_cjk = cjk_theme_cloud_family(parts);
    if !cjk_candidates.is_empty() || theme_cjk.is_some() {
        let mut has_cjk = false;
        let mut cjk_faces = BTreeSet::new();
        if let Some(canon) = theme_cjk {
            cjk_faces.insert(canon);
        }
        for (path, contents) in parts {
            let is_story = story(path);
            if !is_story && !is_style_or_numbering(path) {
                continue;
            }
            let Some(doc) = std::str::from_utf8(contents)
                .ok()
                .and_then(|xml| roxmltree::Document::parse(xml).ok())
            else {
                continue;
            };
            for n in doc.descendants().filter(|n| n.is_element()) {
                if !cjk_candidates.is_empty() && is_w(n, "rFonts") {
                    for slot in ["ascii", "hAnsi", "eastAsia", "cs"] {
                        if let Some(canon) = attr_w(n, slot).and_then(match_cjk_cloud_family) {
                            cjk_faces.insert(canon);
                        }
                    }
                } else if is_story && !has_cjk && (is_w(n, "t") || is_w(n, "delText")) {
                    has_cjk = n.text().unwrap_or_default().chars().any(|c| {
                        matches!(
                            c as u32,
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
                    });
                }
            }
        }
        if has_cjk {
            requested.extend(cjk_faces);
        }
    }
    let theme_faces = optional_complex_theme_faces(parts);
    if theme_faces.iter().all(Option::is_none) && !may_reference_optional_family(parts) {
        return requested;
    }
    let may_have_script = parts.iter().any(|(path, data)| {
        story(path)
            && std::str::from_utf8(data).is_ok_and(|xml| {
                xml.contains("&#")
                    || xml.chars().any(
                        |c| matches!(c as u32, 0x0590..=0x08ff | 0xfb1d..=0xfdff | 0xfe70..=0xfefc),
                    )
            })
    });
    if !may_have_script {
        return requested;
    }
    let mut arabic = false;
    let mut hebrew = false;
    let mut rtl_requested = BTreeSet::new();
    for (path, contents) in parts {
        let is_story = story(path);
        if !is_story && !matches!(path.as_str(), "word/styles.xml" | "word/numbering.xml") {
            continue;
        }
        let Some(doc) = std::str::from_utf8(contents)
            .ok()
            .and_then(|xml| roxmltree::Document::parse(xml).ok())
        else {
            continue;
        };
        for n in doc.descendants().filter(|n| n.is_element()) {
            if is_w(n, "rFonts") {
                let cs = match attr_w(n, "cstheme").or_else(|| attr_w(n, "csTheme")) {
                    Some("majorBidi") => theme_faces[0].as_deref(),
                    Some("minorBidi") => theme_faces[1].as_deref(),
                    _ => None,
                }
                .or_else(|| attr_w(n, "cs"));
                for family in [cs, attr_w(n, "ascii"), attr_w(n, "hAnsi")].into_iter().flatten() {
                    if let Some(name) = ARABIC
                        .iter()
                        .chain(HEBREW)
                        .find(|name| name.eq_ignore_ascii_case(family.trim()))
                    {
                        // Urdu Typesetting (Nastaliq) has tall vertical metrics and is
                        // frequently left as a stale `w:cs` attribute on Latin/space runs;
                        // only load it when it sits on a style definition or on a run whose
                        // own text contains Arabic/Urdu script characters.
                        if *name == "Urdu Typesetting" && is_story {
                            let run_has_arabic = n
                                .ancestors()
                                .find(|a| is_w(*a, "r"))
                                .is_some_and(|run| {
                                    run.descendants().any(|t| {
                                        (is_w(t, "t") || is_w(t, "delText"))
                                            && t.text().unwrap_or_default().chars().any(|c| {
                                                matches!(
                                                    c as u32,
                                                    0x0600..=0x06ff
                                                        | 0x0750..=0x077f
                                                        | 0x0870..=0x08ff
                                                        | 0xfb50..=0xfdff
                                                        | 0xfe70..=0xfefc
                                                )
                                            })
                                    })
                                });
                            if !run_has_arabic {
                                continue;
                            }
                        }
                        rtl_requested.insert(*name);
                    }
                }
            } else if is_story && (!arabic || !hebrew) && (is_w(n, "t") || is_w(n, "delText")) {
                for c in n.text().unwrap_or_default().chars() {
                    arabic |= matches!(c as u32, 0x0600..=0x06ff | 0x0750..=0x077f | 0x0870..=0x08ff | 0xfb50..=0xfdff | 0xfe70..=0xfefc);
                    hebrew |= matches!(c as u32, 0x0590..=0x05ff | 0xfb1d..=0xfb4f);
                }
            }
        }
    }
    rtl_requested
        .retain(|name| (arabic && ARABIC.contains(name)) || (hebrew && HEBREW.contains(name)));
    requested.extend(rtl_requested);
    requested
}

fn local_root() -> Option<&'static Path> {
    LOCAL_ROOT_CACHE
        .get_or_init(|| {
            let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
            let profile =
                std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join(r"AppData\Local"));
            local
                .into_iter()
                .chain(profile)
                .map(|p| p.join(r"Microsoft\FontCache\4\CloudFonts"))
                .find(|p| p.is_dir())
        })
        .as_deref()
}

fn load_cached_cloud_faces(root: &Path, family: &'static str) -> Vec<EmbeddedFont> {
    let cache = CLOUD_FACES_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(g) = cache.read() {
        if let Some(hit) = g.get(family) {
            return hit.clone();
        }
    }
    let faces = if let Ok(entries) = std::fs::read_dir(root.join(family)) {
        let mut paths: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf")
                })
            })
            .collect();
        paths.sort();
        let mut candidates: Vec<((u32, u32, u32), usize, PathBuf, EmbeddedFont)> = paths
            .into_iter()
            .filter_map(|p| {
                let (ver, font) = read_face_with_version(&p, family)?;
                let len = font.data.len();
                Some((ver, len, p, font))
            })
            .collect();
        // Prefer the newest cached CloudFonts revision (e.g. Traditional Arabic 6.85 over 6.84,
        // DengXian 1.21 over 1.17), except Simplified Arabic where Office 365 revision 6.99
        // widened contextual calt/rclt advances relative to the baseline 6.97/6.96 metrics.
        candidates.sort_by(|a, b| {
            let order = if family.eq_ignore_ascii_case("Simplified Arabic") {
                let a_compat = a.0 <= (6, 97, u32::MAX);
                let b_compat = b.0 <= (6, 97, u32::MAX);
                b_compat.cmp(&a_compat).then_with(|| b.0.cmp(&a.0))
            } else {
                b.0.cmp(&a.0)
            };
            order
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        let mut styles = BTreeSet::new();
        let collected: Vec<_> = candidates
            .into_iter()
            .map(|(_, _, _, f)| f)
            .filter(|f| styles.insert((f.bold, f.italic)))
            .collect();
        if styles.contains(&(false, false)) {
            collected
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    if let Ok(mut g) = cache.write() {
        g.insert(family, faces.clone());
    }
    faces
}

fn parse_font_version(face: &Face<'_>) -> (u32, u32, u32) {
    let mut best = (0u32, 0u32, 0u32);
    for rec in face.names() {
        if rec.name_id != name_id::VERSION {
            continue;
        }
        let Some(raw) = rec.to_string() else {
            continue;
        };
        let mut nums = [0u32; 3];
        let mut count = 0usize;
        for token in raw.split(|c: char| !c.is_ascii_digit()) {
            if token.is_empty() {
                continue;
            }
            if let Ok(v) = token.parse::<u32>() {
                nums[count] = v;
                count += 1;
                if count == 3 {
                    break;
                }
            }
        }
        let ver = (nums[0], nums[1], nums[2]);
        if ver > best {
            best = ver;
        }
    }
    best
}

fn read_face_with_version(path: &Path, family: &str) -> Option<((u32, u32, u32), EmbeddedFont)> {
    let data = std::fs::read(path).ok()?;
    let face = Face::parse(&data, 0).ok()?;
    if !matches!(
        face.permissions(),
        Some(Permissions::Installable | Permissions::Editable | Permissions::PreviewAndPrint)
    ) || !face.is_subsetting_allowed()
        || !face.is_outline_embedding_allowed()
    {
        return None;
    }
    let matches_name = face
        .names()
        .into_iter()
        .filter(|n| matches!(n.name_id, name_id::FAMILY | name_id::TYPOGRAPHIC_FAMILY))
        .filter_map(|n| n.to_string())
        .any(|s| s.eq_ignore_ascii_case(family));
    if !matches_name {
        return None;
    }
    // Reject Light/Thin/Medium/SemiBold/ExtraBold faces (e.g. `DengXian Light`,
    // weight 300, whose typographic family is still `DengXian`) from taking the
    // Regular (400) slot when sorted alphabetically ahead of the Regular face.
    let weight = face.weight().to_number();
    if !face.is_bold() && !(350..=550).contains(&weight) {
        return None;
    }
    if face.is_bold() && !(650..=750).contains(&weight) {
        return None;
    }
    let version = parse_font_version(&face);
    let font = EmbeddedFont {
        declared_family: family.to_owned(),
        actual_family: family.to_owned(),
        bold: face.is_bold(),
        italic: face.is_italic(),
        supports_cyrillic: face.glyph_index('\u{0430}').is_some()
            && face.glyph_index('\u{042f}').is_some(),
        from_cloud: true,
        data,
    };
    Some((version, font))
}

fn is_non_latin_cloud_dir(low: &str) -> bool {
    low.starts_with("aptos")
        || matches!(
            low,
            "ttc"
                | "aharoni"
                | "aparajita"
                | "arabic typesetting"
                | "batang"
                | "browallia new"
                | "david"
                | "dengxian"
                | "dfkai-sb"
                | "dokchampa"
                | "dotum"
                | "fangsong"
                | "frankruehl"
                | "gautami"
                | "gulim"
                | "gungsuh"
                | "hgmarugothicmpro"
                | "hgpgothice"
                | "hgpminchoe"
                | "kaiti"
                | "kartika"
                | "klee one"
                | "kokila"
                | "lao ui"
                | "latha"
                | "mangal"
                | "meiryo"
                | "meiryo ui"
                | "mingliu"
                | "miriam"
                | "ms mincho"
                | "ms pmincho"
                | "narkisim"
                | "pmingliu"
                | "raavi"
                | "rod"
                | "sakkal majalla"
                | "shruti"
                | "simhei"
                | "simplified arabic"
                | "simplified arabic fixed"
                | "stkaiti"
                | "stzhongsong"
                | "tenorite display"
                | "traditional arabic"
                | "tunga"
                | "urdu typesetting"
                | "vijaya"
                | "vrinda"
                | "yu mincho"
        )
}

fn cloud_latin_dirs(root: &Path) -> &'static HashMap<String, (String, PathBuf)> {
    CLOUD_DIRS_CACHE.get_or_init(|| {
        let mut map = HashMap::new();
        let Ok(entries) = std::fs::read_dir(root) else {
            return map;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let low = name.trim().to_ascii_lowercase();
            if low.is_empty() || is_non_latin_cloud_dir(&low) {
                continue;
            }
            map.insert(low, (name.trim().to_owned(), path));
        }
        map
    })
}

fn match_latin_cloud_dir(
    requested: &str,
    dirs: &HashMap<String, (String, PathBuf)>,
) -> Option<(String, PathBuf, Option<String>)> {
    let low = requested.trim().to_ascii_lowercase();
    if let Some((dir_name, dir_path)) = dirs.get(&low) {
        return Some((dir_name.clone(), dir_path.clone(), None));
    }
    const SUFFIXES: &[&str] = &[
        " light",
        " semilight",
        " extralight",
        " demi",
        " semibold",
        " medium",
        " thin",
        " condensed",
        " cond",
    ];
    for suffix in SUFFIXES {
        if let Some(prefix) = low.strip_suffix(suffix) {
            if let Some((dir_name, dir_path)) = dirs.get(prefix.trim()) {
                return Some((dir_name.clone(), dir_path.clone(), Some(low)));
            }
        }
    }
    None
}

fn read_latin_cloud_face(
    path: &Path,
    declared_family: &str,
    subfamily_low: Option<&str>,
) -> Option<(u16, EmbeddedFont)> {
    let data = std::fs::read(path).ok()?;
    let face = Face::parse(&data, 0).ok()?;
    if !matches!(
        face.permissions(),
        Some(Permissions::Installable | Permissions::Editable | Permissions::PreviewAndPrint)
    ) || !face.is_subsetting_allowed()
        || !face.is_outline_embedding_allowed()
    {
        return None;
    }
    if face.glyph_index('A').is_none() || face.glyph_index('a').is_none() {
        return None;
    }
    let east_asian = ['\u{4e00}', '\u{4eba}']
        .iter()
        .all(|&ch| face.glyph_index(ch).is_some());
    if east_asian {
        return None;
    }
    if let Some(sub_low) = subfamily_low {
        let id1_match = face
            .names()
            .into_iter()
            .filter(|n| n.name_id == name_id::FAMILY)
            .filter_map(|n| n.to_string())
            .find(|s| s.trim().eq_ignore_ascii_case(sub_low))?;
        let actual = id1_match.trim().to_owned();
        return Some((
            0u16,
            EmbeddedFont {
                declared_family: declared_family.to_owned(),
                actual_family: actual,
                bold: face.is_bold(),
                italic: face.is_italic(),
                supports_cyrillic: face.glyph_index('\u{0430}').is_some()
                    && face.glyph_index('\u{042f}').is_some(),
                from_cloud: true,
                data,
            },
        ));
    }
    let matches_name = face
        .names()
        .into_iter()
        .filter(|n| matches!(n.name_id, name_id::FAMILY | name_id::TYPOGRAPHIC_FAMILY))
        .filter_map(|n| n.to_string())
        .any(|s| s.trim().eq_ignore_ascii_case(declared_family));
    if !matches_name {
        return None;
    }
    let weight = face.weight().to_number();
    if !face.is_bold() && !(350..=550).contains(&weight) {
        return None;
    }
    if face.is_bold() && !(650..=750).contains(&weight) {
        return None;
    }
    let target_weight: u16 = if face.is_bold() { 700 } else { 400 };
    let id1_exact = face
        .names()
        .into_iter()
        .filter(|n| n.name_id == name_id::FAMILY)
        .filter_map(|n| n.to_string())
        .any(|s| s.trim().eq_ignore_ascii_case(declared_family));
    // Prefer exact Regular (400) / Bold (700) faces and matching Name ID 1 over
    // intermediate weight subfamilies (e.g. Medium 500) regardless of cache filename order.
    let rank = weight.abs_diff(target_weight) + if id1_exact { 0 } else { 1000 };
    Some((
        rank,
        EmbeddedFont {
            declared_family: declared_family.to_owned(),
            actual_family: declared_family.to_owned(),
            bold: face.is_bold(),
            italic: face.is_italic(),
            supports_cyrillic: face.glyph_index('\u{0430}').is_some()
                && face.glyph_index('\u{042f}').is_some(),
            from_cloud: true,
            data,
        },
    ))
}

fn load_cached_latin_cloud_faces(
    cache_key: &str,
    dir_path: &Path,
    declared_family: &str,
    subfamily_low: Option<&str>,
) -> Vec<EmbeddedFont> {
    let cache = LATIN_CLOUD_CACHE.get_or_init(|| RwLock::new(HashMap::new()));
    if let Ok(g) = cache.read() {
        if let Some(hit) = g.get(cache_key) {
            return hit.clone();
        }
    }
    let faces = if let Ok(entries) = std::fs::read_dir(dir_path) {
        let mut paths: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("ttf") || ext.eq_ignore_ascii_case("otf")
                })
            })
            .collect();
        paths.sort();
        let mut ranked: Vec<_> = paths
            .iter()
            .filter_map(|p| read_latin_cloud_face(p, declared_family, subfamily_low))
            .collect();
        ranked.sort_by_key(|(rank, _)| *rank);
        let mut styles = BTreeSet::new();
        let collected: Vec<_> = ranked
            .into_iter()
            .map(|(_, f)| f)
            .filter(|f| styles.insert((f.bold, f.italic)))
            .collect();
        // Retain all cached faces whenever a valid Regular `(false, false)` face exists;
        // single-face vs multi-face policy is applied per document in `add()`.
        if styles.contains(&(false, false)) {
            collected
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };
    if let Ok(mut g) = cache.write() {
        g.insert(cache_key.to_owned(), faces.clone());
    }
    faces
}

fn requested_latin_cloud_families(
    parts: &HashMap<String, Vec<u8>>,
    dirs: &HashMap<String, (String, PathBuf)>,
) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if dirs.is_empty() {
        return out;
    }
    let font_alts = crate::embedded_fonts::font_table_explicit_alternates(parts);
    for (path, contents) in parts {
        let is_theme = is_theme_part(path);
        if !story(path) && !is_style_or_numbering(path) && !is_theme {
            continue;
        }
        let Some(doc) = std::str::from_utf8(contents)
            .ok()
            .and_then(|xml| roxmltree::Document::parse(xml).ok())
        else {
            continue;
        };
        for n in doc.descendants().filter(|n| n.is_element()) {
            if is_theme {
                if n.tag_name().name() == "latin" {
                    if let Some(tf) = n.attribute("typeface").map(str::trim).filter(|s| !s.is_empty()) {
                        if match_latin_cloud_dir(tf, dirs).is_some() {
                            out.insert(tf.to_owned());
                        }
                    }
                }
            } else if is_w(n, "rFonts") {
                for slot in ["ascii", "hAnsi"] {
                    if let Some(tf) = attr_w(n, slot).map(str::trim).filter(|s| !s.is_empty()) {
                        if match_latin_cloud_dir(tf, dirs).is_some() {
                            out.insert(tf.to_owned());
                        } else if let Some(alt) = font_alts.get(&tf.to_lowercase())
                            && match_latin_cloud_dir(alt, dirs).is_some()
                        {
                            out.insert(alt.clone());
                        }
                    }
                }
            }
        }
    }
    out
}

fn font_table_not_truetype_families(parts: &HashMap<String, Vec<u8>>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Some(ft_raw) = crate::styles::document_rel_part(parts, "/fontTable", "word/fontTable.xml")
    else {
        return out;
    };
    if !contains_ascii_ci(ft_raw, b"nottruetype") {
        return out;
    }
    let Some(doc) = std::str::from_utf8(ft_raw)
        .ok()
        .and_then(|xml| roxmltree::Document::parse(xml).ok())
    else {
        return out;
    };
    for font in doc.descendants().filter(|n| is_w(*n, "font")) {
        if font.children().any(|c| is_w(c, "notTrueType")) {
            if let Some(name) = attr_w(font, "name").map(str::trim).filter(|s| !s.is_empty()) {
                out.insert(name.to_ascii_lowercase());
            }
        }
    }
    out
}

/// The renderer accepts supplemental faces per document. Keep document fonts
/// and the native system font book ahead of optional locally cached faces.
pub(crate) fn add(parts: &HashMap<String, Vec<u8>>, fonts: &mut Vec<EmbeddedFont>) {
    if cfg!(windows) && !crate::metrics::is_pure_rust() {
        if let Some(root) = local_root() {
            for family in requested_families(parts) {
                if crate::metrics::has_exact_font(family)
                    || fonts
                        .iter()
                        .any(|f| f.declared_family.eq_ignore_ascii_case(family))
                {
                    continue;
                }
                let faces = load_cached_cloud_faces(root, family);
                if !faces.is_empty() {
                    fonts.extend(faces);
                }
            }
            let dirs = cloud_latin_dirs(root);
            let not_tt = font_table_not_truetype_families(parts);
            for requested in requested_latin_cloud_families(parts, dirs) {
                if crate::metrics::has_exact_font(&requested)
                    || fonts
                        .iter()
                        .any(|f| f.declared_family.eq_ignore_ascii_case(&requested))
                {
                    continue;
                }
                if let Some((dir_name, dir_path, sub_low)) = match_latin_cloud_dir(&requested, dirs) {
                    let cache_key = sub_low
                        .as_deref()
                        .unwrap_or(&dir_name)
                        .to_ascii_lowercase();
                    let declared = if sub_low.is_some() {
                        requested.as_str()
                    } else {
                        dir_name.as_str()
                    };
                    let faces = load_cached_latin_cloud_faces(
                        &cache_key,
                        &dir_path,
                        declared,
                        sub_low.as_deref(),
                    );
                    let min_faces = if sub_low.is_some()
                        || !not_tt.contains(&requested.to_ascii_lowercase())
                    {
                        1
                    } else {
                        2
                    };
                    if faces.len() >= min_faces {
                        fonts.extend(faces);
                    }
                }
            }
            maybe_add_alt_notdef_fallback(parts, fonts);
        }
    }
    crate::metrics::stage_doc_font_alternates(parts, fonts);
}

fn contains_arabic_pres_a_utf8(data: &[u8]) -> bool {
    // U+FD50..=U+FDFB in UTF-8: 0xEF 0xB5 0x90..0xBF, 0xEF 0xB6 0x80..0xBF, 0xEF 0xB7 0x80..0xBB.
    data.windows(3).any(|w| {
        w[0] == 0xEF
            && ((w[1] == 0xB5 && w[2] >= 0x90)
                || w[1] == 0xB6
                || (w[1] == 0xB7 && w[2] <= 0xBB))
    })
}

/// When a document declares a missing non-embedded font with an explicit `<w:altName/>`
/// pointing to an installed system face (e.g. `Times New Roman`), MS Word renders codepoints
/// absent from that target face as `.notdef` rather than falling back to unrelated third-party
/// calligraphic fonts installed in `C:\Windows\Fonts`. Synthesize a tiny exact-metric `.notdef`
/// TrueType face for any Arabic Presentation Forms-A codepoints (`U+FD50..=U+FDFB`) missing from
/// the target face so Typst stays faithful to MS Word's line metrics and widths.
fn maybe_add_alt_notdef_fallback(parts: &HashMap<String, Vec<u8>>, fonts: &mut Vec<EmbeddedFont>) {
    let has_pres_a = parts.iter().any(|(path, data)| {
        story(path) && (contains_arabic_pres_a_utf8(data) || contains_ascii_ci(data, b"&#xfd"))
    });
    if !has_pres_a {
        return;
    }
    let Some(ft_raw) = crate::styles::document_rel_part(parts, "/fontTable", "word/fontTable.xml")
    else {
        return;
    };
    if !contains_ascii_ci(ft_raw, b"altname") {
        return;
    }
    let Some(ft_doc) = std::str::from_utf8(ft_raw)
        .ok()
        .and_then(|xml| roxmltree::Document::parse(xml).ok())
    else {
        return;
    };

    let mut targets: BTreeSet<String> = BTreeSet::new();
    for font in ft_doc.root_element().children().filter(|n| is_w(*n, "font")) {
        let Some(declared) = attr_w(font, "name").map(str::trim).filter(|s| !s.is_empty()) else {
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
        let Some(alt) = font
            .children()
            .find(|c| is_w(*c, "altName"))
            .and_then(|n| attr_w(n, "val"))
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(declared))
        else {
            continue;
        };
        let declared_low = declared.to_lowercase();
        if !crate::metrics::is_safe_font_table_alt(&declared_low, alt)
            || !crate::metrics::has_exact_font(alt)
        {
            continue;
        }
        targets.insert(alt.to_owned());
    }
    if targets.is_empty() {
        return;
    }

    let mut pres_a_chars: BTreeSet<u16> = BTreeSet::new();
    for (path, data) in parts {
        if !story(path) {
            continue;
        }
        let Some(doc) = std::str::from_utf8(data)
            .ok()
            .and_then(|xml| roxmltree::Document::parse(xml).ok())
        else {
            continue;
        };
        for node in doc.descendants().filter(|n| is_w(*n, "t") || is_w(*n, "delText")) {
            if let Some(txt) = node.text() {
                for ch in txt.chars() {
                    let cp = ch as u32;
                    if (0xFD50..=0xFDFB).contains(&cp) {
                        pres_a_chars.insert(cp as u16);
                    }
                }
            }
        }
    }
    if pres_a_chars.is_empty() {
        return;
    }

    for (idx, target) in targets.into_iter().enumerate() {
        let missing: Vec<u16> = pres_a_chars
            .iter()
            .copied()
            .filter(|&cp| {
                char::from_u32(u32::from(cp))
                    .is_some_and(|ch| !crate::metrics::font_has_glyph(&target, ch))
            })
            .collect();
        if missing.is_empty() {
            continue;
        }
        let Some(m) = crate::metrics::installed_notdef_metrics(&target) else {
            continue;
        };
        let actual_family = if idx == 0 {
            "OxWordAltNotdef".to_owned()
        } else {
            format!("OxWordAltNotdef{idx}")
        };
        let declared_family = format!(
            "{}{}",
            crate::metrics::ALT_NOTDEF_DECLARED_PREFIX,
            target.to_ascii_lowercase()
        );
        if fonts
            .iter()
            .any(|f| f.declared_family.eq_ignore_ascii_case(&declared_family))
        {
            continue;
        }
        let data = build_notdef_ttf(&actual_family, &m, &missing);
        fonts.push(EmbeddedFont {
            declared_family,
            actual_family,
            bold: false,
            italic: false,
            supports_cyrillic: false,
            from_cloud: true,
            data,
        });
    }
}

fn build_notdef_ttf(
    family: &str,
    m: &crate::metrics::InstalledNotdefMetrics,
    codepoints: &[u16],
) -> Vec<u8> {
    fn push_u16(b: &mut Vec<u8>, v: u16) {
        b.extend_from_slice(&v.to_be_bytes());
    }
    fn push_i16(b: &mut Vec<u8>, v: i16) {
        b.extend_from_slice(&v.to_be_bytes());
    }
    fn push_u32(b: &mut Vec<u8>, v: u32) {
        b.extend_from_slice(&v.to_be_bytes());
    }
    fn checksum(data: &[u8]) -> u32 {
        let mut sum = 0u32;
        let mut i = 0;
        while i < data.len() {
            let b0 = data[i];
            let b1 = if i + 1 < data.len() { data[i + 1] } else { 0 };
            let b2 = if i + 2 < data.len() { data[i + 2] } else { 0 };
            let b3 = if i + 3 < data.len() { data[i + 3] } else { 0 };
            sum = sum.wrapping_add(u32::from_be_bytes([b0, b1, b2, b3]));
            i += 4;
        }
        sum
    }

    // 1. glyf: 2 identical hollow-rectangle `.notdef` glyphs (gid 0 and gid 1)
    let x0 = m.x_min;
    let y0 = m.y_min;
    let x1 = m.x_max.max(x0 + 64);
    let y1 = m.y_max.max(y0 + 64);
    let thick = ((x1 as i32 - x0 as i32) / 32).clamp(16, 48) as i16;
    let ix0 = x0 + thick;
    let iy0 = y0 + thick;
    let ix1 = (x1 - thick).max(ix0 + 8);
    let iy1 = (y1 - thick).max(iy0 + 8);
    let pts: [(i16, i16); 8] = [
        (x0, y0),
        (x0, y1),
        (x1, y1),
        (x1, y0),
        (ix0, iy0),
        (ix1, iy0),
        (ix1, iy1),
        (ix0, iy1),
    ];
    let mut one_glyph = Vec::with_capacity(56);
    push_i16(&mut one_glyph, 2); // numberOfContours
    push_i16(&mut one_glyph, x0);
    push_i16(&mut one_glyph, y0);
    push_i16(&mut one_glyph, x1);
    push_i16(&mut one_glyph, y1);
    push_u16(&mut one_glyph, 3); // endPtsOfContours[0]
    push_u16(&mut one_glyph, 7); // endPtsOfContours[1]
    push_u16(&mut one_glyph, 0); // instructionLength
    one_glyph.extend_from_slice(&[0x01u8; 8]); // flags: ON_CURVE, 16-bit dx/dy
    let mut prev_x = 0i16;
    for &(px, _) in &pts {
        push_i16(&mut one_glyph, px.wrapping_sub(prev_x));
        prev_x = px;
    }
    let mut prev_y = 0i16;
    for &(_, py) in &pts {
        push_i16(&mut one_glyph, py.wrapping_sub(prev_y));
        prev_y = py;
    }
    let g_len = one_glyph.len();
    let mut glyf = Vec::with_capacity(g_len * 2);
    glyf.extend_from_slice(&one_glyph);
    glyf.extend_from_slice(&one_glyph);

    // 2. loca (short format: offsets / 2)
    let mut loca = Vec::with_capacity(6);
    push_u16(&mut loca, 0);
    push_u16(&mut loca, (g_len / 2) as u16);
    push_u16(&mut loca, g_len as u16);

    // 3. cmap (format 4, mapping each codepoint to GlyphId(1))
    let mut cps: Vec<u16> = codepoints.to_vec();
    cps.sort_unstable();
    cps.dedup();
    let seg_count = (cps.len() + 1) as u16;
    let seg_count_x2 = seg_count * 2;
    let max_pow2 = 1u16 << (15 - seg_count.leading_zeros() as u16);
    let search_range = max_pow2 * 2;
    let entry_selector = max_pow2.trailing_zeros() as u16;
    let range_shift = seg_count_x2 - search_range;
    let sub_len = 16u16 + seg_count * 8;
    let mut cmap_sub = Vec::with_capacity(sub_len as usize);
    push_u16(&mut cmap_sub, 4); // format
    push_u16(&mut cmap_sub, sub_len);
    push_u16(&mut cmap_sub, 0); // language
    push_u16(&mut cmap_sub, seg_count_x2);
    push_u16(&mut cmap_sub, search_range);
    push_u16(&mut cmap_sub, entry_selector);
    push_u16(&mut cmap_sub, range_shift);
    for &cp in &cps {
        push_u16(&mut cmap_sub, cp);
    }
    push_u16(&mut cmap_sub, 0xFFFF);
    push_u16(&mut cmap_sub, 0); // reservedPad
    for &cp in &cps {
        push_u16(&mut cmap_sub, cp);
    }
    push_u16(&mut cmap_sub, 0xFFFF);
    for &cp in &cps {
        let delta = 1u16.wrapping_sub(cp) as i16;
        push_i16(&mut cmap_sub, delta);
    }
    push_i16(&mut cmap_sub, 1); // 0xFFFF + 1 -> gid 0
    for _ in 0..seg_count {
        push_u16(&mut cmap_sub, 0); // idRangeOffset
    }
    let mut cmap = Vec::with_capacity(20 + cmap_sub.len());
    push_u16(&mut cmap, 0); // version
    push_u16(&mut cmap, 2); // numTables: Unicode BMP + Windows BMP
    push_u16(&mut cmap, 0);
    push_u16(&mut cmap, 3);
    push_u32(&mut cmap, 20);
    push_u16(&mut cmap, 3);
    push_u16(&mut cmap, 1);
    push_u32(&mut cmap, 20);
    cmap.extend_from_slice(&cmap_sub);

    // 4. head (54 bytes)
    let mut head = Vec::with_capacity(54);
    push_u32(&mut head, 0x0001_0000); // version
    push_u32(&mut head, 0x0001_0000); // fontRevision
    push_u32(&mut head, 0); // checksumAdjustment (filled later)
    push_u32(&mut head, 0x5F0F_3CF5); // magicNumber
    push_u16(&mut head, 0x000B); // flags
    push_u16(&mut head, m.upem);
    head.extend_from_slice(&[0u8; 16]); // created + modified
    push_i16(&mut head, x0);
    push_i16(&mut head, y0);
    push_i16(&mut head, x1);
    push_i16(&mut head, y1);
    push_u16(&mut head, 0); // macStyle
    push_u16(&mut head, 8); // lowestRecPPEM
    push_i16(&mut head, 2); // fontDirectionHint
    push_i16(&mut head, 0); // indexToLocFormat (short)
    push_i16(&mut head, 0); // glyphDataFormat

    // 5. hhea (36 bytes)
    let mut hhea = Vec::with_capacity(36);
    push_u32(&mut hhea, 0x0001_0000);
    push_i16(&mut hhea, m.hhea_asc);
    push_i16(&mut hhea, m.hhea_desc);
    push_i16(&mut hhea, m.hhea_gap);
    push_u16(&mut hhea, m.adv_w);
    push_i16(&mut hhea, x0); // minLeftSideBearing
    push_i16(&mut hhea, (m.adv_w as i32 - x1 as i32).clamp(-32768, 32767) as i16);
    push_i16(&mut hhea, x1); // xMaxExtent
    push_i16(&mut hhea, 1); // caretSlopeRise
    push_i16(&mut hhea, 0); // caretSlopeRun
    push_i16(&mut hhea, 0); // caretOffset
    hhea.extend_from_slice(&[0u8; 8]); // reserved
    push_i16(&mut hhea, 0); // metricDataFormat
    push_u16(&mut hhea, 2); // numberOfHMetrics

    // 6. hmtx (2 glyphs * 4 bytes)
    let mut hmtx = Vec::with_capacity(8);
    push_u16(&mut hmtx, m.adv_w);
    push_i16(&mut hmtx, x0);
    push_u16(&mut hmtx, m.adv_w);
    push_i16(&mut hmtx, x0);

    // 7. maxp (version 1.0, 32 bytes)
    let mut maxp = Vec::with_capacity(32);
    push_u32(&mut maxp, 0x0001_0000);
    push_u16(&mut maxp, 2); // numGlyphs
    push_u16(&mut maxp, 8); // maxPoints
    push_u16(&mut maxp, 2); // maxContours
    maxp.extend_from_slice(&[0u8; 22]);

    // 8. OS/2 (version 4, 96 bytes)
    let mut os2 = Vec::with_capacity(96);
    push_u16(&mut os2, 4); // version
    push_i16(&mut os2, m.adv_w as i16); // xAvgCharWidth
    push_u16(&mut os2, 400); // usWeightClass
    push_u16(&mut os2, 5); // usWidthClass
    push_u16(&mut os2, 0); // fsType = Installable
    os2.extend_from_slice(&[0u8; 22]); // subscript/superscript/strikeout/sFamilyClass
    os2.extend_from_slice(&[0u8; 10]); // panose
    os2.extend_from_slice(&[0u8; 16]); // ulUnicodeRange1..4
    os2.extend_from_slice(b"OXDC"); // achVendID
    push_u16(&mut os2, m.fs_selection);
    push_u16(&mut os2, cps.first().copied().unwrap_or(0x0020));
    push_u16(&mut os2, cps.last().copied().unwrap_or(0x0020));
    push_i16(&mut os2, m.typo_asc);
    push_i16(&mut os2, m.typo_desc);
    push_i16(&mut os2, m.typo_gap);
    push_u16(&mut os2, m.win_asc);
    push_u16(&mut os2, m.win_desc);
    push_u32(&mut os2, 1); // ulCodePageRange1
    push_u32(&mut os2, 0); // ulCodePageRange2
    push_i16(&mut os2, (m.upem / 2) as i16); // sxHeight
    push_i16(&mut os2, (m.upem * 7 / 10) as i16); // sCapHeight
    push_u16(&mut os2, 0); // usDefaultChar
    push_u16(&mut os2, 0x0020); // usBreakChar
    push_u16(&mut os2, 1); // usMaxContext

    // 9. name (Windows UTF-16BE: family, subfamily, full, psname)
    let records_src: [(u16, &str); 4] = [
        (1, family),
        (2, "Regular"),
        (4, family),
        (6, family),
    ];
    let mut str_blob = Vec::new();
    let mut name_recs = Vec::new();
    for (nid, text) in records_src {
        let off = str_blob.len() as u16;
        for u in text.encode_utf16() {
            push_u16(&mut str_blob, u);
        }
        let len = str_blob.len() as u16 - off;
        name_recs.push((nid, len, off));
    }
    let header_len = 6u16 + (name_recs.len() as u16) * 12;
    let mut name_tbl = Vec::with_capacity(header_len as usize + str_blob.len());
    push_u16(&mut name_tbl, 0); // format
    push_u16(&mut name_tbl, name_recs.len() as u16);
    push_u16(&mut name_tbl, header_len);
    for (nid, len, off) in name_recs {
        push_u16(&mut name_tbl, 3); // Windows
        push_u16(&mut name_tbl, 1); // Unicode BMP
        push_u16(&mut name_tbl, 0x0409); // en-US
        push_u16(&mut name_tbl, nid);
        push_u16(&mut name_tbl, len);
        push_u16(&mut name_tbl, off);
    }
    name_tbl.extend_from_slice(&str_blob);

    // 10. post (version 3.0, 32 bytes)
    let mut post = Vec::with_capacity(32);
    push_u32(&mut post, 0x0003_0000);
    post.extend_from_slice(&[0u8; 28]);

    // Assemble SFNT tables sorted by tag
    let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"OS/2", os2),
        (*b"cmap", cmap),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
        (*b"name", name_tbl),
        (*b"post", post),
    ];
    tables.sort_by_key(|(tag, _)| *tag);

    let num_tables = tables.len() as u16;
    let max_p2 = 1u16 << (15 - num_tables.leading_zeros() as u16);
    let mut out = Vec::new();
    push_u32(&mut out, 0x0001_0000);
    push_u16(&mut out, num_tables);
    push_u16(&mut out, max_p2 * 16);
    push_u16(&mut out, max_p2.trailing_zeros() as u16);
    push_u16(&mut out, num_tables * 16 - max_p2 * 16);

    let mut offset = 12usize + tables.len() * 16;
    let mut head_offset = 0usize;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        push_u32(&mut out, checksum(data));
        push_u32(&mut out, offset as u32);
        push_u32(&mut out, data.len() as u32);
        if tag == b"head" {
            head_offset = offset;
        }
        offset += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    let adj = 0xB1B0_AFBAu32.wrapping_sub(checksum(&out));
    out[head_offset + 8..head_offset + 12].copy_from_slice(&adj.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_the_complex_face_referenced_by_a_theme_slot() {
        use crate::xml_util::W_NS;

        let mut parts = HashMap::from([(
            "word/theme/theme1.xml".into(),
            format!(
                r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
                    <a:majorFont><a:cs typeface="Miriam"/></a:majorFont>
                    <a:minorFont><a:cs typeface=""/><a:font script="Hebr" typeface="David"/></a:minorFont>
                </a:fontScheme></a:themeElements></a:theme>"#
            ).into_bytes(),
        )]);
        for (attributes, text, expected) in [
            (r#"w:cs="Narkisim""#, "שלום", vec!["Narkisim"]),
            (r#"w:csTheme="minorBidi""#, "שלום", vec!["David"]),
            (r#"w:cs="Narkisim" w:cstheme="majorBidi""#, "שלום", vec!["Miriam"]),
            (r#"w:csTheme="minorBidi""#, "Latin", vec![]),
        ] {
            parts.insert(
                "word/document.xml".into(),
                format!(
                    r#"<w:document xmlns:w="{W_NS}"><w:body><w:p><w:r>
                        <w:rPr><w:rFonts {attributes}/></w:rPr><w:t>{text}</w:t>
                    </w:r></w:p></w:body></w:document>"#
                ).into_bytes(),
            );
            assert_eq!(requested_families(&parts).into_iter().collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn selects_requested_faces_only_for_scripts_present_in_story_text() {
        const NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        let mut p = HashMap::new();
        p.insert("word/styles.xml".into(),format!(r#"<w:styles xmlns:w="{NS}"><w:rFonts w:cs="Simplified Arabic"/><w:rFonts w:cs="David"/></w:styles>"#).into_bytes());
        for (text, expected) in [
            ("Latin", vec![]),
            ("\u{05d0}", vec!["David"]),
            ("\u{0628}", vec!["Simplified Arabic"]),
            ("\u{0915}", vec!["Mangal"]),
        ] {
            p.insert(
                "word/header1.xml".into(),
                format!(r#"<w:hdr xmlns:w="{NS}"><w:t>{text}</w:t></w:hdr>"#).into_bytes(),
            );
            assert_eq!(
                requested_families(&p).into_iter().collect::<Vec<_>>(),
                expected
            );
        }
        p.insert(
            "word/styles.xml".into(),
            format!(
                r#"<w:styles xmlns:w="{NS}"><w:rFonts w:eastAsia="メイリオ"/><w:rFonts w:eastAsia="楷体"/></w:styles>"#
            )
            .into_bytes(),
        );
        p.insert(
            "word/header1.xml".into(),
            format!(r#"<w:hdr xmlns:w="{NS}"><w:t>Latin only</w:t></w:hdr>"#).into_bytes(),
        );
        assert!(requested_families(&p).is_empty());
        p.insert(
            "word/header1.xml".into(),
            format!(r#"<w:hdr xmlns:w="{NS}"><w:t>日本語テスト</w:t></w:hdr>"#).into_bytes(),
        );
        assert_eq!(
            requested_families(&p).into_iter().collect::<Vec<_>>(),
            vec!["KaiTi", "Meiryo"]
        );

        // Urdu Typesetting on a Latin/space run in a document with Arabic elsewhere must not
        // load Urdu Typesetting, whereas an actual Arabic/Urdu run requesting it does load it.
        let mut u = HashMap::new();
        u.insert(
            "word/document.xml".into(),
            format!(
                r#"<w:document xmlns:w="{NS}"><w:body>
                  <w:p><w:r><w:rPr><w:rFonts w:cs="Urdu Typesetting"/></w:rPr><w:t> </w:t></w:r>
                  <w:r><w:rPr><w:rFonts w:cs="Traditional Arabic"/></w:rPr><w:t>عربي</w:t></w:r></w:p>
                </w:body></w:document>"#
            )
            .into_bytes(),
        );
        assert_eq!(
            requested_families(&u).into_iter().collect::<Vec<_>>(),
            vec!["Traditional Arabic"]
        );
        u.insert(
            "word/document.xml".into(),
            format!(
                r#"<w:document xmlns:w="{NS}"><w:body>
                  <w:p><w:r><w:rPr><w:rFonts w:cs="Urdu Typesetting"/></w:rPr><w:t>اردو</w:t></w:r></w:p>
                </w:body></w:document>"#
            )
            .into_bytes(),
        );
        assert_eq!(
            requested_families(&u).into_iter().collect::<Vec<_>>(),
            vec!["Urdu Typesetting"]
        );
    }

    #[test]
    fn cjk_cloud_selects_fullwidth_ms_mincho_dengxian_and_simhei_only_with_cjk_text() {
        const NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        let mut p = HashMap::new();
        p.insert(
            "word/styles.xml".into(),
            format!(
                r#"<w:styles xmlns:w="{NS}">
                    <w:rFonts w:eastAsia="ＭＳ 明朝"/>
                    <w:rFonts w:eastAsia="等线"/>
                    <w:rFonts w:eastAsia="黑体"/>
                </w:styles>"#
            )
            .into_bytes(),
        );
        p.insert(
            "word/document.xml".into(),
            format!(r#"<w:document xmlns:w="{NS}"><w:body><w:p><w:r><w:t>ASCII only</w:t></w:r></w:p></w:body></w:document>"#)
                .into_bytes(),
        );
        assert!(requested_families(&p).is_empty());

        p.insert(
            "word/document.xml".into(),
            format!(r#"<w:document xmlns:w="{NS}"><w:body><w:p><w:r><w:t>日本語と中文</w:t></w:r></w:p></w:body></w:document>"#)
                .into_bytes(),
        );
        assert_eq!(
            requested_families(&p).into_iter().collect::<Vec<_>>(),
            vec!["DengXian", "MS Mincho", "SimHei"]
        );
    }

    #[test]
    fn latin_cloud_matches_base_and_weight_subfamilies_from_styles_and_theme() {
        const NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        const A_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
        let dirs = HashMap::from([
            (
                "ubuntu".to_string(),
                ("Ubuntu".to_string(), PathBuf::from("Ubuntu")),
            ),
            (
                "avenir next lt pro".to_string(),
                ("Avenir Next LT Pro".to_string(), PathBuf::from("Avenir Next LT Pro")),
            ),
        ]);
        assert!(match_latin_cloud_dir("Ubuntu", &dirs).is_some());
        assert_eq!(
            match_latin_cloud_dir("Avenir Next LT Pro Demi", &dirs)
                .map(|(d, _, sub)| (d, sub)),
            Some((
                "Avenir Next LT Pro".to_string(),
                Some("avenir next lt pro demi".to_string())
            ))
        );
        assert!(match_latin_cloud_dir("Avenir Next LT Pro ExtraBold", &dirs).is_none());
        assert!(is_non_latin_cloud_dir("tenorite display"));
        assert!(is_non_latin_cloud_dir("ms mincho"));
        assert!(!is_non_latin_cloud_dir("ubuntu"));

        let mut parts = HashMap::new();
        parts.insert(
            "word/theme/theme1.xml".into(),
            format!(r#"<a:theme xmlns:a="{A_NS}"><a:latin typeface="Ubuntu"/></a:theme>"#)
                .into_bytes(),
        );
        parts.insert(
            "word/styles.xml".into(),
            format!(
                r#"<w:styles xmlns:w="{NS}"><w:rFonts w:ascii="Avenir Next LT Pro Light" w:hAnsi="UnknownFace"/></w:styles>"#
            )
            .into_bytes(),
        );
        let req = requested_latin_cloud_families(&parts, &dirs);
        assert!(req.contains("Ubuntu"));
        assert!(req.contains("Avenir Next LT Pro Light"));
        assert!(!req.contains("UnknownFace"));
    }

    #[test]
    fn build_notdef_ttf_produces_valid_sfnt_for_missing_codepoints() {
        let metrics = crate::metrics::InstalledNotdefMetrics {
            upem: 2048,
            hhea_asc: 1825,
            hhea_desc: -443,
            hhea_gap: 87,
            typo_asc: 1491,
            typo_desc: -431,
            typo_gap: 307,
            win_asc: 1825,
            win_desc: 443,
            fs_selection: 0x00C0,
            adv_w: 1593,
            x_min: 200,
            y_min: 0,
            x_max: 1393,
            y_max: 1400,
        };
        let bytes = build_notdef_ttf("OxWordAltNotdef", &metrics, &[0xFD5E, 0xFD5F]);
        let face = Face::parse(&bytes, 0).expect("synthesized SFNT must parse");
        assert_eq!(face.units_per_em(), 2048);
        assert_eq!(face.glyph_index('\u{FD5E}'), Some(ttf_parser::GlyphId(1)));
        assert_eq!(face.glyph_index('\u{FD5F}'), Some(ttf_parser::GlyphId(1)));
        assert_eq!(face.glyph_index('A'), None);
        assert_eq!(face.glyph_hor_advance(ttf_parser::GlyphId(1)), Some(1593));
        assert_eq!(face.ascender(), metrics.typo_asc);
        let copied = crate::metrics::notdef_face_metrics(&face);
        assert_eq!(copied.hhea_asc, metrics.hhea_asc);
        assert_eq!(copied.hhea_desc, metrics.hhea_desc);
        assert_eq!(copied.hhea_gap, metrics.hhea_gap);
        assert_eq!(copied.typo_asc, metrics.typo_asc);
        assert_eq!(copied.typo_desc, metrics.typo_desc);
        assert_eq!(copied.typo_gap, metrics.typo_gap);
    }

    #[test]
    fn chinese_cloud_families_resolve_from_localized_rfonts() {
        const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        let contents = format!(
            r#"<w:document xmlns:w="{W_NS}"><w:body><w:p>
                <w:r><w:rPr><w:rFonts w:eastAsia="华文中宋"/></w:rPr><w:t>中文</w:t></w:r>
                <w:r><w:rPr><w:rFonts w:eastAsia="華文中宋"/></w:rPr><w:t>中文</w:t></w:r>
            </w:p></w:body></w:document>"#
        );
        let parts = HashMap::from([("word/document.xml".to_owned(), contents.into_bytes())]);
        assert_eq!(
            requested_families(&parts).into_iter().collect::<Vec<_>>(),
            vec!["STZhongsong"]
        );
    }

    #[test]
    fn japanese_cloud_families_resolve_from_rfonts_and_ja_theme() {
        const W_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        const D_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";

        let mut parts = HashMap::new();
        parts.insert(
            "word/settings.xml".into(),
            format!(
                r#"<w:settings xmlns:w="{W_NS}"><w:themeFontLang w:val="en-US" w:eastAsia="ja-JP"/></w:settings>"#
            )
            .into_bytes(),
        );
        parts.insert(
            "word/styles.xml".into(),
            format!(
                r#"<w:styles xmlns:w="{W_NS}">
                    <w:docDefaults><w:rPrDefault><w:rPr>
                        <w:rFonts w:eastAsiaTheme="minorEastAsia"/>
                    </w:rPr></w:rPrDefault></w:docDefaults>
                </w:styles>"#
            )
            .into_bytes(),
        );
        parts.insert(
            "word/theme/theme1.xml".into(),
            format!(
                r#"<a:theme xmlns:a="{D_NS}"><a:themeElements><a:fontScheme>
                    <a:minorFont><a:ea typeface=""/><a:font script="Jpan" typeface="游明朝"/></a:minorFont>
                </a:fontScheme></a:themeElements></a:theme>"#
            )
            .into_bytes(),
        );
        // Without CJK text in stories, no cloud family should be requested.
        parts.insert(
            "word/document.xml".into(),
            format!(
                r#"<w:document xmlns:w="{W_NS}"><w:body><w:p><w:r><w:t>Latin only</w:t></w:r></w:p></w:body></w:document>"#
            )
            .into_bytes(),
        );
        assert!(requested_families(&parts).is_empty());

        // With Japanese text in stories, theme Yu Mincho and direct HGMaruGothicMPRO / MS PMincho load.
        parts.insert(
            "word/document.xml".into(),
            format!(
                r#"<w:document xmlns:w="{W_NS}"><w:body><w:p>
                    <w:r><w:rPr><w:rFonts w:eastAsia="HG丸ｺﾞｼｯｸM-PRO"/></w:rPr><w:t>日本語テスト</w:t></w:r>
                    <w:r><w:rPr><w:rFonts w:eastAsia="ＭＳ Ｐ明朝"/></w:rPr><w:t>明朝</w:t></w:r>
                </w:p></w:body></w:document>"#
            )
            .into_bytes(),
        );
        assert_eq!(
            requested_families(&parts).into_iter().collect::<Vec<_>>(),
            vec!["HGMaruGothicMPRO", "MS PMincho", "Yu Mincho"]
        );

        // Non-Japanese themeFontLang must not trigger Japanese theme Yu Mincho.
        parts.insert(
            "word/settings.xml".into(),
            format!(
                r#"<w:settings xmlns:w="{W_NS}"><w:themeFontLang w:val="en-US" w:eastAsia="zh-CN"/></w:settings>"#
            )
            .into_bytes(),
        );
        assert_eq!(
            requested_families(&parts).into_iter().collect::<Vec<_>>(),
            vec!["HGMaruGothicMPRO", "MS PMincho"]
        );
    }

    #[test]
    fn explicit_story_yu_mincho_and_extended_cjk_cloud_families_resolve_without_ja_theme() {
        use crate::xml_util::W_NS;
        let mut parts = HashMap::new();
        parts.insert(
            "word/document.xml".into(),
            format!(
                r#"<w:document xmlns:w="{W_NS}"><w:body><w:p>
                    <w:r><w:rPr><w:rFonts w:eastAsia="Yu Mincho"/></w:rPr><w:t>日本語</w:t></w:r>
                    <w:r><w:rPr><w:rFonts w:eastAsia="STKaiti"/></w:rPr><w:t>楷体</w:t></w:r>
                    <w:r><w:rPr><w:rFonts w:eastAsia="HGPGothicE"/></w:rPr><w:t>見出し</w:t></w:r>
                    <w:r><w:rPr><w:rFonts w:eastAsia="Klee One"/></w:rPr><w:t>手書き</w:t></w:r>
                </w:p></w:body></w:document>"#
            )
            .into_bytes(),
        );
        let req: Vec<_> = requested_families(&parts).into_iter().collect();
        assert_eq!(req, vec!["HGPGothicE", "Klee One", "STKaiti", "Yu Mincho"]);
    }

    #[test]
    fn font_table_not_truetype_collects_only_flagged_families() {
        use crate::xml_util::W_NS;
        let mut parts = HashMap::new();
        parts.insert(
            "word/fontTable.xml".into(),
            format!(
                r#"<w:fonts xmlns:w="{W_NS}">
                    <w:font w:name="Legacy Display"><w:notTrueType/></w:font>
                    <w:font w:name="Script Regular"><w:charset w:val="00"/></w:font>
                </w:fonts>"#
            )
            .into_bytes(),
        );
        let flagged = font_table_not_truetype_families(&parts);
        assert!(flagged.contains("legacy display"));
        assert!(!flagged.contains("script regular"));
    }
}
