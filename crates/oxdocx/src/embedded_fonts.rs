//! Извлечение и деобфускация встроенных шрифтов OOXML (ECMA-376 Part 1 §17.8.1).
use crate::xml_util::{rels_path_for, resolve_zip_target};
use crate::xml_util::{attr_ns, attr_w, is_ns, is_w, PKG_REL_NS, R_NS, STRICT_BASE, STRICT_W_NS};
use roxmltree::{Document, Node};
use std::collections::HashMap;
use ttf_parser::{name_id, Face, Permissions, Tag};

const FONT_TABLE: &str = "word/fontTable.xml";
const STRICT_R_NS: &str = "http://purl.oclc.org/ooxml/officeDocument/relationships";

fn is_w_or_strict(node: Node, local: &str) -> bool {
    is_w(node, local) || is_ns(node, STRICT_W_NS, local)
}

fn attr_w_or_strict<'a>(node: Node<'a, '_>, local: &str) -> Option<&'a str> {
    // The public extractor also accepts parts before namespace normalization.
    attr_w(node, local)
        .or_else(|| attr_ns(node, STRICT_W_NS, local))
        .or_else(|| {
            let bare = node.attribute(local)?;
            (node.tag_name().namespace() == Some(STRICT_W_NS)
                && node.default_namespace() == Some(STRICT_W_NS))
            .then_some(bare)
        })
}

fn attr_r_id<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    attr_ns(node, R_NS, "id").or_else(|| attr_ns(node, STRICT_R_NS, "id"))
}

fn is_font_table_rel_type(uri: &str) -> bool {
    uri.strip_prefix(R_NS) == Some("/fontTable")
        || uri.strip_prefix(STRICT_BASE) == Some("officeDocument/relationships/fontTable")
}

// Raw parts passed to the public extractor may not have been normalized.
// Preserve exact ZIP names and never pick a random case collision from a HashMap.
fn package_key<'a>(parts: &'a HashMap<String, Vec<u8>>, path: &str) -> Option<&'a str> {
    if let Some((key, _)) = parts.get_key_value(path) {
        return Some(key);
    }
    let mut matches = parts.keys().filter(|name| name.eq_ignore_ascii_case(path));
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn target_key<'a>(parts: &'a HashMap<String, Vec<u8>>, path: &str) -> Option<&'a str> {
    package_key(parts, path).or_else(|| {
        let decoded = crate::strict_ooxml::decode_part_path(path)?;
        package_key(parts, &decoded)
    })
}

fn font_table_path(parts: &HashMap<String, Vec<u8>>) -> String {
    let resolved = package_key(parts, "word/_rels/document.xml.rels")
        .and_then(|path| parts.get(path))
        .and_then(|raw| std::str::from_utf8(raw).ok())
        .and_then(|xml| Document::parse(xml).ok())
        .and_then(|doc| {
            doc.root_element().children().find_map(|rel| {
                if !is_ns(rel, PKG_REL_NS, "Relationship")
                    || !rel.attribute("Type").is_some_and(is_font_table_rel_type)
                    || rel.attribute("TargetMode").is_some_and(|mode| mode.eq_ignore_ascii_case("external"))
                {
                    return None;
                }
                let target = rel.attribute("Target").filter(|value| !value.is_empty())?;
                let path = resolve_zip_target("word/document.xml", target);
                target_key(parts, &path)
            })
        });
    resolved.or_else(|| package_key(parts, FONT_TABLE)).unwrap_or(FONT_TABLE).to_owned()
}

pub(crate) fn font_table_theme_serif_alternates(
    parts: &HashMap<String, Vec<u8>>,
) -> HashMap<String, String> {
    let Some(theme_raw) = crate::styles::theme_part(parts) else {
        return HashMap::new();
    };
    let Ok(theme_xml) = std::str::from_utf8(theme_raw) else {
        return HashMap::new();
    };
    let Ok(theme_doc) = Document::parse(theme_xml) else {
        return HashMap::new();
    };
    let has_cambria_theme = theme_doc.descendants().any(|n| {
        n.is_element()
            && n.tag_name().name() == "latin"
            && n.attribute("typeface")
                .is_some_and(|tf| tf.trim().eq_ignore_ascii_case("Cambria"))
    });
    if !has_cambria_theme {
        return HashMap::new();
    }
    let table = font_table_path(parts);
    let Some(doc) = parts
        .get(&table)
        .and_then(|raw| std::str::from_utf8(raw).ok())
        .and_then(|xml| Document::parse(xml).ok())
    else {
        return HashMap::new();
    };
    doc.root_element()
        .children()
        .filter(|font| is_w_or_strict(*font, "font"))
        .filter_map(|font| {
            let declared = attr_w_or_strict(font, "name")?.trim();
            if declared.is_empty() {
                return None;
            }
            // Only apply when the font omits `<w:altName>`.
            if font.children().any(|c| is_w_or_strict(c, "altName")) {
                return None;
            }
            let is_roman = font
                .children()
                .find(|c| is_w_or_strict(*c, "family"))
                .and_then(|f| attr_w_or_strict(f, "val"))
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("roman"));
            if !is_roman {
                return None;
            }
            // HTML-exported CSS font stacks (e.g. `"Open Sans", sans-serif`) cannot match
            // any OS font literally; when declared as `roman` without `<w:altName>` under a
            // Cambria theme, Word falls back to Cambria instead of generic Arial/TNR.
            if declared.contains(',') {
                return Some((declared.to_lowercase(), "Cambria".to_owned()));
            }
            // Require strictly Latin-1 `csb0 == 0x1` and pure Latin `usb0` (bits 0..=1 only)
            // so Arabic/Thai/Devanagari/CJK or broad pan-Unicode faces are excluded.
            let sig = font.children().find(|c| is_w_or_strict(*c, "sig"))?;
            let csb0 = attr_w_or_strict(sig, "csb0")
                .and_then(|hex| u32::from_str_radix(hex.trim(), 16).ok())
                .unwrap_or(0);
            let usb0 = attr_w_or_strict(sig, "usb0")
                .and_then(|hex| u32::from_str_radix(hex.trim(), 16).ok())
                .unwrap_or(0);
            if csb0 != 0x0000_0001 || (usb0 & !0x0000_0003) != 0 {
                return None;
            }
            // Require PANOSE Latin Text (02) with serif style (02..=09, excluding sans 0B / any 00).
            let panose = font
                .children()
                .find(|c| is_w_or_strict(*c, "panose1"))
                .and_then(|p| attr_w_or_strict(p, "val"))
                .map(str::trim)?;
            let serif_style = u8::from_str_radix(panose.strip_prefix("02")?.get(..2)?, 16).ok()?;
            if !(0x02..=0x09).contains(&serif_style) {
                return None;
            }
            Some((declared.to_lowercase(), "Cambria".to_owned()))
        })
        .collect()
}

pub(crate) fn font_table_explicit_alternates(parts: &HashMap<String, Vec<u8>>) -> HashMap<String, String> {
    let table = font_table_path(parts);
    let Some(doc) = parts.get(&table)
        .and_then(|raw| std::str::from_utf8(raw).ok())
        .and_then(|xml| Document::parse(xml).ok())
    else {
        return HashMap::new();
    };
    doc.root_element()
        .children()
        .filter(|font| is_w_or_strict(*font, "font"))
        .filter_map(|font| {
            let declared = attr_w_or_strict(font, "name")?.trim();
            if declared.is_empty() {
                return None;
            }
            let alternate = font
                .children()
                .find(|child| is_w_or_strict(*child, "altName"))
                .and_then(|name| attr_w_or_strict(name, "val"))
                .map(str::trim)
                .filter(|alt| !alt.is_empty() && !declared.eq_ignore_ascii_case(alt))?;
            Some((declared.to_lowercase(), alternate.to_owned()))
        })
        .collect()
}

pub(crate) fn font_table_alternates(parts: &HashMap<String, Vec<u8>>) -> HashMap<String, String> {
    let table = font_table_path(parts);
    let Some(doc) = parts.get(&table)
        .and_then(|raw| std::str::from_utf8(raw).ok())
        .and_then(|xml| Document::parse(xml).ok())
    else {
        return HashMap::new();
    };
    doc.root_element().children().filter(|font| is_w_or_strict(*font, "font")).filter_map(|font| {
        let declared = attr_w_or_strict(font, "name")?.trim();
        if declared.is_empty() {
            return None;
        }
        let property = |tag, attr| {
            font.children()
                .find(|child| is_w_or_strict(*child, tag))
                .and_then(|child| attr_w_or_strict(child, attr))
        };
        if let Some(alternate) = property("altName", "val")
            .map(str::trim)
            .filter(|alt| !alt.is_empty() && !declared.eq_ignore_ascii_case(alt))
        {
            return Some((declared.to_lowercase(), alternate.to_owned()));
        }
        // ECMA-376 §17.8.3.16 (`w:sig/@w:csb0`) + §17.8.3.9 (`w:family`):
        // When an absent Arabic/Urdu font omits `<w:altName>`, specifies non-serif
        // family (`auto`/`swiss`/absent), and advertises Windows-1256 Arabic (`0x40`)
        // without European/Hebrew/CJK codepages (`0x000F_003E`), Word maps it to Arial.
        let family_kind = property("family", "val")
            .map(str::trim)
            .unwrap_or("auto");
        let non_serif = family_kind.eq_ignore_ascii_case("auto")
            || family_kind.eq_ignore_ascii_case("swiss");
        let csb0 = property("sig", "csb0")
            .and_then(|hex| u32::from_str_radix(hex.trim(), 16).ok())
            .unwrap_or(0);
        if non_serif && (csb0 & 0x0000_0040) != 0 && (csb0 & 0x000F_003E) == 0 {
            return Some((declared.to_lowercase(), "Arial".to_owned()));
        }
        None
    }).collect()
}

fn font_part_path<'a>(
    parts: &'a HashMap<String, Vec<u8>>,
    table: &str,
    target: &str,
) -> Option<&'a str> {
    let clean = target.trim().replace('\\', "/");
    let relative = resolve_zip_target(table, &clean);
    // Some exporters write package paths without a leading slash.
    target_key(parts, &relative).or_else(|| {
        clean.get(..5).filter(|prefix| prefix.eq_ignore_ascii_case("word/"))?;
        target_key(parts, &clean)
    })
}

fn font_relationship<'a>(rel: Node<'a, '_>) -> Option<(&'a str, &'a str)> {
    let target = crate::strict_ooxml::internal_relationship_target(rel)?.value();
    // Older exports omit Type. An explicit type must identify a font part.
    if let Some(uri) = rel.attribute("Type") {
        let kind = uri.strip_prefix(R_NS).or_else(|| uri.strip_prefix(STRICT_R_NS))?;
        if kind != "/font" {
            return None;
        }
    }
    let id = rel.attribute("Id")?;
    (!id.is_empty() && !target.is_empty()).then_some((id, target))
}

#[derive(Debug, Clone)]
pub struct EmbeddedFont {
    /// Document family name used for case-insensitive lookup in the font table.
    pub declared_family: String,
    /// Фактическое имя семейства из OpenType `name`-таблицы (может быть сабсетом `___WRD_EMBED_SUB_*`).
    pub actual_family: String,
    pub bold: bool,
    pub italic: bool,
    pub supports_cyrillic: bool,
    pub(crate) from_cloud: bool,
    pub data: Vec<u8>,
}

/// Декодирует 16-байтный GUID из атрибута `w:fontKey="{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}"`.
pub fn parse_font_key_guid(raw: &str) -> Option<[u8; 16]> {
    let raw = raw.trim();
    let guid = match raw.strip_prefix('{') {
        Some(inner) => inner.strip_suffix('}')?,
        None => raw,
    };
    let mut digits = guid.bytes();
    let dashed = match guid.len() {
        32 => false,
        36 => true,
        _ => return None,
    };
    let mut out = [0u8; 16];
    for (i, byte) in out.iter_mut().enumerate() {
        if dashed && matches!(i, 4 | 6 | 8 | 10) && digits.next()? != b'-' {
            return None;
        }
        let hi = char::from(digits.next()?).to_digit(16)?;
        let lo = char::from(digits.next()?).to_digit(16)?;
        *byte = ((hi << 4) | lo) as u8;
    }
    Some(out)
}

/// Деобфусцирует встроенный шрифт `.odttf` по стандарту ECMA-376 Part 1 §17.8.1:
/// первые 32 байта потока XOR-ятся с 16-байтным GUID `w:fontKey`, записанным в обратном порядке байт.
pub fn deobfuscate_odttf(raw: &[u8], font_key: &str) -> Option<Vec<u8>> {
    if raw.len() < 32 {
        return None;
    }
    let mut key = parse_font_key_guid(font_key)?;
    key.reverse();
    let mut out = raw.to_vec();
    for i in 0..32 {
        out[i] ^= key[i % 16];
    }
    Some(out)
}

/// The Open renderer also receives fonts from DOCX parts, outside the configured directories.
/// Require an identifiable open face with embeddable outlines for every member of a collection.
pub(crate) fn open_document_font_allowed(data: &[u8]) -> bool {
    let face_count = ttf_parser::fonts_in_collection(data).unwrap_or(1);
    face_count > 0 && (0..face_count).all(|index| {
        let Ok(face) = Face::parse(data, index) else {
            return false;
        };
        // The four-byte OpenType OS/2 achVendID starts at offset 58.
        let vendor = face.raw_face().table(Tag::from_bytes(b"OS/2"))
            .and_then(|table| table.get(58..62));
        if vendor.is_some_and(|id| id.eq_ignore_ascii_case(b"MSFT") || id.eq_ignore_ascii_case(b"MS  "))
            || !matches!(face.permissions(),
                Some(Permissions::Installable | Permissions::Editable | Permissions::PreviewAndPrint))
            || !face.is_outline_embedding_allowed()
            || !face.is_subsetting_allowed()
        {
            return false;
        }
        open_font_identity(face.names().into_iter()
            .filter_map(|name| Some((name.name_id, name.to_string()?))))
    })
}

fn open_font_identity(names: impl IntoIterator<Item = (u16, String)>) -> bool {
    let mut identified = false;
    let mut open_license = false;
    for (id, value) in names {
        let value = value.trim().to_ascii_lowercase();
        match id {
            name_id::FAMILY | name_id::TYPOGRAPHIC_FAMILY | name_id::POST_SCRIPT_NAME => {
                identified |= !value.is_empty();
            }
            name_id::COPYRIGHT_NOTICE | name_id::TRADEMARK | name_id::MANUFACTURER
                | name_id::DESIGNER | name_id::VENDOR_URL | name_id::DESIGNER_URL
                if value.contains("microsoft") || value.contains("windows core fonts") =>
            {
                return false;
            }
            name_id::LICENSE => {
                if value.contains("microsoft supplied font") {
                    return false;
                }
                open_license |= value.contains("sil open font license")
                    || value.contains("apache license, version 2.0")
                    || has_gpl_font_embedding_exception(&value);
            }
            name_id::LICENSE_URL => {
                let url = value.split_once("://").filter(|(scheme, _)| matches!(*scheme, "http" | "https"));
                open_license |= url.is_some_and(|(_, url)| matches!(url.trim_end_matches('/'),
                    "openfontlicense.org" | "scripts.sil.org/ofl" | "www.apache.org/licenses/license-2.0"));
            }
            _ => {}
        }
    }
    identified && open_license
}

fn has_gpl_font_embedding_exception(license: &str) -> bool {
    // Match the grant and the embedding exception within the same license record.
    let text = license.split_whitespace().collect::<Vec<_>>().join(" ");
    text.contains("under the terms of the gnu general public license")
        && text.contains("as a special exception")
        && text.contains("embed this font or unaltered portions of this font into the document")
        && text.contains("does not by itself cause the resulting document to be covered by the gnu general public license")
}

fn read_ttf_family_name(face: &Face<'_>, declared_family: &str) -> Option<String> {
    let mut typo_unicode: Option<String> = None;
    let mut legacy_unicode: Option<String> = None;
    let mut fallback: Option<String> = None;
    for name in face.names() {
        let nid = name.name_id;
        if nid != name_id::TYPOGRAPHIC_FAMILY && nid != name_id::FAMILY {
            continue;
        }
        let Some(s) = name.to_string() else {
            continue;
        };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Preserve weight-qualified legacy family names (e.g. "Inter SemiBold",
        // "IBM Plex Sans Light") when the document explicitly declared them.
        if nid == name_id::FAMILY && trimmed.to_lowercase() == declared_family.to_lowercase() {
            return Some(trimmed.to_string());
        }
        if nid == name_id::TYPOGRAPHIC_FAMILY && name.is_unicode() && typo_unicode.is_none() {
            typo_unicode = Some(trimmed.to_string());
        } else if nid == name_id::FAMILY && name.is_unicode() && legacy_unicode.is_none() {
            legacy_unicode = Some(trimmed.to_string());
        } else if fallback.is_none() {
            fallback = Some(trimmed.to_string());
        }
    }
    typo_unicode.or(legacy_unicode).or(fallback)
}

/// Split CJK family aliases from the legacy weight-specific alias (such as
/// "Inter SemiBold"). Localized names must remain addressable at each weight.
pub(crate) fn embedded_family_aliases(
    data: &[u8],
    index: u32,
    typst_family: &str,
) -> (Option<String>, Vec<String>) {
    let Ok(face) = Face::parse(data, index) else {
        return (None, Vec::new());
    };
    let mut unicode_legacy = None;
    let mut fallback_legacy = None;
    let mut localized = Vec::new();
    let mut seen_localized = std::collections::HashSet::new();
    let typst_key = typst_family.to_lowercase();
    for name in face.names() {
        if !matches!(name.name_id, name_id::FAMILY | name_id::TYPOGRAPHIC_FAMILY) {
            continue;
        }
        let Some(s) = name.to_string() else {
            continue;
        };
        let trimmed = s.trim();
        let key = trimmed.to_lowercase();
        if key.is_empty() || key == typst_key {
            continue;
        }
        if trimmed.chars().any(crate::metrics::world_cjk_character) {
            if seen_localized.insert(key) {
                localized.push(trimmed.to_owned());
            }
        } else if name.name_id == name_id::FAMILY {
            let slot = if name.is_unicode() {
                &mut unicode_legacy
            } else {
                &mut fallback_legacy
            };
            if slot.is_none() {
                *slot = Some(trimmed.to_owned());
            }
        }
    }
    (unicode_legacy.or(fallback_legacy), localized)
}

fn sfnt_checksum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut chunks = data.chunks_exact(4);
    for chunk in &mut chunks {
        sum = sum.wrapping_add(u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut pad = [0u8; 4];
        pad[..rem.len()].copy_from_slice(rem);
        sum = sum.wrapping_add(u32::from_be_bytes(pad));
    }
    sum
}

/// Some OOXML embedded TTF subsets omit `nameID=1` (Family) and `nameID=16` (Typographic Family),
/// keeping only `nameID=4` (Full Name) and `nameID=6` (PostScript Name). Typst's `FontInfo::new`
/// requires a non-empty family record, so synthesize a standard Windows Unicode `nameID=1` record
/// from `<w:font w:name="...">` when both family IDs are absent.
fn inject_missing_family_name(sfnt: &[u8], family: &str, bold: bool, italic: bool) -> Option<Vec<u8>> {
    if sfnt.len() < 12 || family.is_empty() {
        return None;
    }
    let sfnt_ver = &sfnt[0..4];
    if sfnt_ver != b"\x00\x01\x00\x00" && sfnt_ver != b"OTTO" && sfnt_ver != b"true" {
        return None;
    }
    let num_tables = u16::from_be_bytes([sfnt[4], sfnt[5]]) as usize;
    let dir_end = 12usize.checked_add(num_tables.checked_mul(16)?)?;
    if dir_end > sfnt.len() {
        return None;
    }
    let mut name_idx = None;
    let mut head_off_len = None;
    for i in 0..num_tables {
        let rec = 12 + i * 16;
        let tag = &sfnt[rec..rec + 4];
        let off = u32::from_be_bytes([sfnt[rec + 8], sfnt[rec + 9], sfnt[rec + 10], sfnt[rec + 11]]) as usize;
        let len = u32::from_be_bytes([sfnt[rec + 12], sfnt[rec + 13], sfnt[rec + 14], sfnt[rec + 15]]) as usize;
        if off.checked_add(len)? > sfnt.len() {
            return None;
        }
        if tag == b"name" {
            name_idx = Some((i, off, len));
        } else if tag == b"head" {
            head_off_len = Some((off, len));
        }
    }
    let (name_tbl_idx, name_off, name_len) = name_idx?;
    let name_bytes = &sfnt[name_off..name_off + name_len];
    if name_bytes.len() < 6 {
        return None;
    }
    let count = u16::from_be_bytes([name_bytes[2], name_bytes[3]]) as usize;
    let storage_off = u16::from_be_bytes([name_bytes[4], name_bytes[5]]) as usize;
    if 6 + count * 12 > name_bytes.len() || storage_off > name_bytes.len() {
        return None;
    }

    let mut records: Vec<(u16, u16, u16, u16, Vec<u8>)> = Vec::with_capacity(count + 2);
    let mut has_subfamily = false;
    for i in 0..count {
        let r = 6 + i * 12;
        let pid = u16::from_be_bytes([name_bytes[r], name_bytes[r + 1]]);
        let eid = u16::from_be_bytes([name_bytes[r + 2], name_bytes[r + 3]]);
        let lid = u16::from_be_bytes([name_bytes[r + 4], name_bytes[r + 5]]);
        let nid = u16::from_be_bytes([name_bytes[r + 6], name_bytes[r + 7]]);
        let rlen = u16::from_be_bytes([name_bytes[r + 8], name_bytes[r + 9]]) as usize;
        let roff = u16::from_be_bytes([name_bytes[r + 10], name_bytes[r + 11]]) as usize;
        let s_start = storage_off.checked_add(roff)?;
        let s_end = s_start.checked_add(rlen)?;
        if s_end > name_bytes.len() {
            return None;
        }
        if nid == name_id::SUBFAMILY && rlen > 0 {
            has_subfamily = true;
        }
        if nid == name_id::FAMILY && pid == 3 && eid == 1 && lid == 0x0409 {
            continue;
        }
        records.push((pid, eid, lid, nid, name_bytes[s_start..s_end].to_vec()));
    }

    let encode_utf16be = |s: &str| -> Vec<u8> {
        let mut buf = Vec::with_capacity(s.len() * 2);
        for u in s.encode_utf16() {
            buf.extend_from_slice(&u.to_be_bytes());
        }
        buf
    };
    records.push((3, 1, 0x0409, name_id::FAMILY, encode_utf16be(family)));
    if !has_subfamily {
        let sub = match (bold, italic) {
            (true, true) => "Bold Italic",
            (true, false) => "Bold",
            (false, true) => "Italic",
            (false, false) => "Regular",
        };
        records.push((3, 1, 0x0409, name_id::SUBFAMILY, encode_utf16be(sub)));
    }
    records.sort_by_key(|r| (r.0, r.1, r.2, r.3));

    let new_storage_off = 6usize.checked_add(records.len().checked_mul(12)?)?;
    let mut new_name = Vec::with_capacity(new_storage_off + 256);
    new_name.extend_from_slice(&0u16.to_be_bytes()); // format 0
    new_name.extend_from_slice(&(u16::try_from(records.len()).ok()?).to_be_bytes());
    new_name.extend_from_slice(&(u16::try_from(new_storage_off).ok()?).to_be_bytes());
    let mut str_buf = Vec::new();
    for (pid, eid, lid, nid, val) in &records {
        let off = u16::try_from(str_buf.len()).ok()?;
        let len = u16::try_from(val.len()).ok()?;
        new_name.extend_from_slice(&pid.to_be_bytes());
        new_name.extend_from_slice(&eid.to_be_bytes());
        new_name.extend_from_slice(&lid.to_be_bytes());
        new_name.extend_from_slice(&nid.to_be_bytes());
        new_name.extend_from_slice(&len.to_be_bytes());
        new_name.extend_from_slice(&off.to_be_bytes());
        str_buf.extend_from_slice(val);
    }
    new_name.extend_from_slice(&str_buf);

    let new_name_len = new_name.len();
    let new_name_csum = sfnt_checksum(&new_name);
    let mut out = sfnt.to_vec();
    while out.len() % 4 != 0 {
        out.push(0);
    }
    let new_name_off = u32::try_from(out.len()).ok()?;
    out.extend_from_slice(&new_name);
    while out.len() % 4 != 0 {
        out.push(0);
    }

    let rec = 12 + name_tbl_idx * 16;
    out[rec + 4..rec + 8].copy_from_slice(&new_name_csum.to_be_bytes());
    out[rec + 8..rec + 12].copy_from_slice(&new_name_off.to_be_bytes());
    out[rec + 12..rec + 16].copy_from_slice(&(u32::try_from(new_name_len).ok()?).to_be_bytes());

    if let Some((head_off, head_len)) = head_off_len {
        if head_len >= 12 && head_off + 12 <= out.len() {
            out[head_off + 8..head_off + 12].copy_from_slice(&0u32.to_be_bytes());
            let total_csum = sfnt_checksum(&out);
            let adj = 0xB1B0_AFBAu32.wrapping_sub(total_csum);
            out[head_off + 8..head_off + 12].copy_from_slice(&adj.to_be_bytes());
        }
    }
    Face::parse(&out, 0).ok()?;
    Some(out)
}

/// Извлекает все валидные встроенные шрифты из архива `.docx`.
/// Быстро возвращает пустой `Vec`, если в документе нет `word/fontTable.xml` или ссылок `embed*`.
pub fn extract_embedded_fonts(parts: &HashMap<String, Vec<u8>>) -> Vec<EmbeddedFont> {
    let table = font_table_path(parts);
    let Some(ft_raw) = parts.get(&table) else {
        return Vec::new();
    };
    let Ok(ft_txt) = std::str::from_utf8(ft_raw) else {
        return Vec::new();
    };
    if !ft_txt.contains("embed") {
        return Vec::new();
    }
    let Some(relationships) = package_key(parts, &rels_path_for(&table))
        .and_then(|key| std::str::from_utf8(&parts[key]).ok())
        .and_then(|xml| Document::parse(xml).ok())
    else {
        return Vec::new();
    };
    let rels: HashMap<_, _> = relationships.root_element().children()
        .filter_map(font_relationship)
        .collect();
    if rels.is_empty() {
        return Vec::new();
    }
    let Ok(doc) = Document::parse(ft_txt) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for font_node in doc.root_element().children().filter(|n| is_w_or_strict(*n, "font")) {
        let Some(declared_family) = attr_w_or_strict(font_node, "name").map(str::trim) else {
            continue;
        };
        if declared_family.is_empty() {
            continue;
        }
        // The resolver compares Unicode lowercase family names. Preserve ASCII display
        // casing while making localized names usable by its ASCII-lowercased index.
        let folded_family = declared_family.to_lowercase();
        let lookup_family = if declared_family.eq_ignore_ascii_case(&folded_family) {
            declared_family
        } else {
            &folded_family
        };
        for (tag, bold, italic) in [
            ("embedRegular", false, false),
            ("embedBold", true, false),
            ("embedItalic", false, true),
            ("embedBoldItalic", true, true),
        ] {
            let Some(enode) = font_node.children().find(|n| is_w_or_strict(*n, tag)) else {
                continue;
            };
            let Some(rid) = attr_r_id(enode) else {
                continue;
            };
            let Some(target) = rels.get(rid) else {
                continue;
            };
            let Some(zip_path) = font_part_path(parts, &table, target) else {
                continue;
            };
            let raw = &parts[zip_path];
            let decoded = if Face::parse(raw, 0).is_ok() {
                raw.clone()
            } else if let Some(decoded) = attr_w_or_strict(enode, "fontKey")
                .and_then(|key| deobfuscate_odttf(raw, key))
            {
                decoded
            } else {
                continue;
            };
            let Ok(face) = Face::parse(&decoded, 0) else {
                continue;
            };
            if face.units_per_em() == 0 {
                continue;
            }
            let (decoded, actual_family, supports_cyrillic) =
                if let Some(name) = read_ttf_family_name(&face, declared_family) {
                    let cyr = face.glyph_index('а').is_some() && face.glyph_index('Я').is_some();
                    (decoded, name, cyr)
                } else {
                    let cyr = face.glyph_index('а').is_some() && face.glyph_index('Я').is_some();
                    let patched = inject_missing_family_name(&decoded, declared_family, bold, italic)
                        .unwrap_or(decoded);
                    (patched, declared_family.to_owned(), cyr)
                };
            out.push(EmbeddedFont {
                declared_family: lookup_family.to_owned(),
                actual_family,
                bold,
                italic,
                supports_cyrillic,
                from_cloud: false,
                data: decoded,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_guid_and_deobfuscate_roundtrip_ecmaspec() {
        let guid = "{488E5654-3F4C-4698-8F0F-80C2F3E4E63A}";
        let parsed = parse_font_key_guid(guid).expect("valid GUID");
        assert_eq!(parsed[0], 0x48);
        assert_eq!(parsed[15], 0x3A);

        // Валидный заголовок TrueType: 0x00 0x01 0x00 0x00 + 32 байта полезной нагрузки
        let mut plain = vec![0x00u8, 0x01, 0x00, 0x00];
        for b in 4u8..64 {
            plain.push(b);
        }
        // Обфусцируем по ECMA-376 §17.8.1 (XOR с реверсированным GUID для байт 0..32)
        let mut rev = parsed;
        rev.reverse();
        let mut obf = plain.clone();
        for i in 0..32 {
            obf[i] ^= rev[i % 16];
        }
        assert_ne!(&obf[..4], &[0x00, 0x01, 0x00, 0x00]);
        let restored = deobfuscate_odttf(&obf, guid).expect("deobfuscate ok");
        assert_eq!(restored, plain);
    }

    #[test]
    fn open_embeds_require_a_named_face_and_an_open_license() {
        let allowed = |records: &[(u16, &str)]| {
            open_font_identity(records.iter().map(|(id, text)| (*id, (*text).into())))
        };
        let face = (name_id::POST_SCRIPT_NAME, "OpenFace-Regular");
        let ofl = (name_id::LICENSE_URL, "http://scripts.sil.org/OFL");
        assert!(allowed(&[face, ofl]));
        assert!(allowed(&[face, (name_id::LICENSE, "SIL Open Font License, Version 1.1")]));
        assert!(!allowed(&[face]));
        assert!(!allowed(&[ofl]));
        assert!(!allowed(&[face, ofl, (name_id::MANUFACTURER, "Microsoft Corporation")]));
        assert!(!allowed(&[face, (name_id::LICENSE_URL, "https://example.com/openfontlicense.org")]));
        assert!(!open_document_font_allowed(&[0; 32]));
    }

    #[test]
    fn open_embeds_accept_gpl_font_embedding_exception() {
        let license = "This font is free software; you can redistribute it and/or modify it
            under the terms of the GNU General Public License.
            As a special exception, if you create a document which uses this font, and
            embed this font or unaltered portions of this font into the document,
            this font does not by itself cause the resulting document to be covered
            by the GNU General Public License.";
        let allowed = |text: &str| {
            open_font_identity([
                (name_id::FAMILY, "Example Sans".into()),
                (name_id::LICENSE, text.into()),
            ])
        };
        assert!(allowed(license));
        assert!(!allowed(license.split("As a special exception").next().unwrap()));
        assert!(!allowed(license.split_once("As a special exception").unwrap().1));
        assert!(!allowed(&format!("Microsoft supplied font. {license}")));
    }

    #[test]
    fn odttf_key_uses_reversed_guid_bytes_twice() {
        let raw = *b"0123456789abcdef0123456789abcdefTAIL";
        let decoded = deobfuscate_odttf(&raw, "{00112233-4455-6677-8899-AABBCCDDEEFF}").unwrap();
        assert_eq!(
            &decoded[..16],
            &[0xcf, 0xdf, 0xef, 0xff, 0x8f, 0x9f, 0xaf, 0xbf,
              0x4f, 0x5f, 0x34, 0x26, 0x50, 0x46, 0x74, 0x66]
        );
        assert_eq!(&decoded[16..32], &decoded[..16]);
        assert_eq!(&decoded[32..], b"TAIL");
    }

    #[test]
    fn font_keys_accept_guid_spellings_but_not_arbitrary_punctuation() {
        let guid = "00112233-4455-6677-8899-aAbBcCdDeEfF";
        let expected = parse_font_key_guid(guid).unwrap();
        assert_eq!(parse_font_key_guid(&format!(" {{{guid}}} ")), Some(expected));
        assert_eq!(parse_font_key_guid(&guid.replace('-', "")), Some(expected));
        for bad in [format!("!{guid}"), format!("{{{guid}"), guid.replace('-', "_"),
                    guid.replacen("3-4", "-34", 1), guid.replace('3', "中")] {
            assert_eq!(parse_font_key_guid(&bad), None);
        }
    }

    #[test]
    fn deobfuscate_rejects_short_buffer_or_bad_guid() {
        assert!(deobfuscate_odttf(&[0u8; 16], "{488E5654-3F4C-4698-8F0F-80C2F3E4E63A}").is_none());
        assert!(deobfuscate_odttf(&[0u8; 64], "not-a-guid").is_none());
    }

    #[test]
    fn extract_embedded_fonts_returns_empty_when_no_font_table() {
        let parts = HashMap::new();
        assert!(extract_embedded_fonts(&parts).is_empty());
    }

    #[test]
    fn resolve_font_zip_target_normalizes_relative_and_absolute_paths() {
        let mut parts = HashMap::from([
            ("word/fonts/font1.odttf".to_owned(), Vec::new()),
            ("word/fonts/font2.odttf".to_owned(), Vec::new()),
            ("word/fonts/font3.ttf".to_owned(), Vec::new()),
            ("custom/f.otf".to_owned(), Vec::new()),
        ]);
        let path = |target| font_part_path(&parts, FONT_TABLE, target);
        assert_eq!(path("fonts/font1.odttf"), Some("word/fonts/font1.odttf"));
        assert_eq!(path("/word/fonts/font2.odttf"), Some("word/fonts/font2.odttf"));
        assert_eq!(path("word\\fonts\\font3.ttf"), Some("word/fonts/font3.ttf"));
        assert_eq!(path("../custom/f.otf"), Some("custom/f.otf"));
        assert_eq!(path("fonts/font1.odttf#face"), Some("word/fonts/font1.odttf"));

        parts.insert("assets/fonts/test.ttf".to_owned(), Vec::new());
        parts.insert("word/layout/fonts.xml".to_owned(), format!(
            r#"<w:fonts xmlns:w="{}"><w:font w:name="Custom family">
                <w:altName w:val="Alternate family"/>
            </w:font></w:fonts>"#, crate::xml_util::W_NS,
        ).into_bytes());
        parts.insert("word/_rels/document.xml.rels".to_owned(), format!(
            r#"<Relationships xmlns="{PKG_REL_NS}">
                <Relationship Id="external" Type="{R_NS}/fontTable" Target="layout/external.xml" TargetMode="External"/>
                <Relationship Id="table" Type="{R_NS}/fontTable" Target="layout/fonts.xml"/>
            </Relationships>"#
        ).into_bytes());
        assert_eq!(font_table_path(&parts), "word/layout/fonts.xml");
        assert_eq!(
            font_table_alternates(&parts),
            HashMap::from([("custom family".to_owned(), "Alternate family".to_owned())]),
        );
        // Arabic/Urdu font without altName + non-serif family + Arabic csb0 (0x40) -> Arial;
        // explicit altName, roman family, or pan-European csb0 are left untouched.
        parts.insert("word/layout/fonts.xml".to_owned(), format!(
            r#"<w:fonts xmlns:w="{}">
                <w:font w:name="Jameel Noori Nastaleeq"><w:family w:val="auto"/><w:sig w:csb0="00000041"/></w:font>
                <w:font w:name="Nastaleeq With Alt"><w:altName w:val="Times New Roman"/><w:family w:val="auto"/><w:sig w:csb0="00000041"/></w:font>
                <w:font w:name="Arabic Roman"><w:family w:val="roman"/><w:sig w:csb0="00000041"/></w:font>
                <w:font w:name="PanEuro Sans"><w:family w:val="swiss"/><w:sig w:csb0="000001FF"/></w:font>
            </w:fonts>"#, crate::xml_util::W_NS,
        ).into_bytes());
        assert_eq!(
            font_table_alternates(&parts),
            HashMap::from([
                ("jameel noori nastaleeq".to_owned(), "Arial".to_owned()),
                ("nastaleeq with alt".to_owned(), "Times New Roman".to_owned()),
            ]),
        );
        assert_eq!(font_part_path(&parts, &font_table_path(&parts), "../../assets/./fonts/test.ttf"),
            Some("assets/fonts/test.ttf"));
    }

    #[test]
    fn extract_embedded_fonts_skips_corrupt_odttf_payload_cleanly() {
        let mut parts = HashMap::new();
        parts.insert(
            "word/fontTable.xml".to_string(),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
         xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:font w:name="FakeFont">
    <w:embedRegular r:id="rId1" w:fontKey="{488E5654-3F4C-4698-8F0F-80C2F3E4E63A}"/>
  </w:font>
</w:fonts>"#
                .as_bytes()
                .to_vec(),
        );
        parts.insert(
            "word/_rels/fontTable.xml.rels".to_string(),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Target="fonts/font1.odttf"/>
</Relationships>"#
                .as_bytes()
                .to_vec(),
        );
        parts.insert("word/fonts/font1.odttf".to_string(), vec![0xAB; 64]);
        assert!(extract_embedded_fonts(&parts).is_empty());
    }

    #[test]
    fn inject_missing_family_name_synthesizes_valid_name_record_without_bypassing_license() {
        // Minimal valid SFNT with `head` (54B), `hhea` (36B), `maxp` (6B), and `name` (no nameID=1).
        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magicNumber
        head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm

        let mut hhea = vec![0u8; 36];
        hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
        hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
        hhea[34..36].copy_from_slice(&1u16.to_be_bytes()); // numberOfHMetrics

        let mut maxp = vec![0u8; 6];
        maxp[0..4].copy_from_slice(&0x0000_5000u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&1u16.to_be_bytes()); // numGlyphs

        let ps = b"SampleSans";
        let mut name = Vec::new();
        name.extend_from_slice(&0u16.to_be_bytes()); // format 0
        name.extend_from_slice(&1u16.to_be_bytes()); // count 1
        name.extend_from_slice(&18u16.to_be_bytes()); // storageOffset = 6 + 12
        for v in [1u16, 0, 0, name_id::POST_SCRIPT_NAME, ps.len() as u16, 0] {
            name.extend_from_slice(&v.to_be_bytes());
        }
        name.extend_from_slice(ps);

        let tables: [(&[u8; 4], &[u8]); 4] = [
            (b"head", &head),
            (b"hhea", &hhea),
            (b"maxp", &maxp),
            (b"name", &name),
        ];
        let mut sfnt = Vec::new();
        sfnt.extend_from_slice(b"\x00\x01\x00\x00");
        sfnt.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        sfnt.extend_from_slice(&64u16.to_be_bytes());
        sfnt.extend_from_slice(&2u16.to_be_bytes());
        sfnt.extend_from_slice(&0u16.to_be_bytes());
        let mut off = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            sfnt.extend_from_slice(*tag);
            sfnt.extend_from_slice(&sfnt_checksum(data).to_be_bytes());
            sfnt.extend_from_slice(&(off as u32).to_be_bytes());
            sfnt.extend_from_slice(&(data.len() as u32).to_be_bytes());
            off += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            sfnt.extend_from_slice(data);
            while sfnt.len() % 4 != 0 {
                sfnt.push(0);
            }
        }

        let before = Face::parse(&sfnt, 0).expect("valid minimal sfnt");
        assert!(read_ttf_family_name(&before, "Sample Sans").is_none());

        let patched = inject_missing_family_name(&sfnt, "Sample Sans", false, false)
            .expect("patched sfnt must parse");
        let after = Face::parse(&patched, 0).expect("patched face");
        assert_eq!(
            read_ttf_family_name(&after, "Sample Sans").as_deref(),
            Some("Sample Sans")
        );
        // Synthesizing nameID=1 must NEVER bypass the open-license gate.
        assert!(!open_document_font_allowed(&patched));
    }

    fn extract_strict_font_table_fixture(declared_family: &str) -> Vec<EmbeddedFont> {
        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
        head[18..20].copy_from_slice(&1000u16.to_be_bytes());
        let mut hhea = vec![0u8; 36];
        hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
        hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
        hhea[34..36].copy_from_slice(&1u16.to_be_bytes());
        let mut maxp = vec![0u8; 6];
        maxp[0..4].copy_from_slice(&0x0000_5000u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&1u16.to_be_bytes());
        let fam_utf16: Vec<u8> = "Custom Sans".encode_utf16().flat_map(u16::to_be_bytes).collect();
        let mut name = Vec::new();
        name.extend_from_slice(&0u16.to_be_bytes());
        name.extend_from_slice(&1u16.to_be_bytes());
        name.extend_from_slice(&18u16.to_be_bytes());
        for v in [3u16, 1, 0x0409, name_id::FAMILY, fam_utf16.len() as u16, 0] {
            name.extend_from_slice(&v.to_be_bytes());
        }
        name.extend_from_slice(&fam_utf16);
        let tables: [(&[u8; 4], &[u8]); 4] = [
            (b"head", &head),
            (b"hhea", &hhea),
            (b"maxp", &maxp),
            (b"name", &name),
        ];
        let mut plain_sfnt = Vec::new();
        plain_sfnt.extend_from_slice(b"\x00\x01\x00\x00");
        plain_sfnt.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        plain_sfnt.extend_from_slice(&64u16.to_be_bytes());
        plain_sfnt.extend_from_slice(&2u16.to_be_bytes());
        plain_sfnt.extend_from_slice(&0u16.to_be_bytes());
        let mut off = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            plain_sfnt.extend_from_slice(*tag);
            plain_sfnt.extend_from_slice(&sfnt_checksum(data).to_be_bytes());
            plain_sfnt.extend_from_slice(&(off as u32).to_be_bytes());
            plain_sfnt.extend_from_slice(&(data.len() as u32).to_be_bytes());
            off += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            plain_sfnt.extend_from_slice(data);
            while plain_sfnt.len() % 4 != 0 {
                plain_sfnt.push(0);
            }
        }

        let guid = "{488E5654-3F4C-4698-8F0F-80C2F3E4E63A}";
        let mut key = parse_font_key_guid(guid).unwrap();
        key.reverse();
        let mut obf = plain_sfnt.clone();
        for i in 0..32 {
            obf[i] ^= key[i % 16];
        }

        let mut parts = HashMap::new();
        parts.insert(
            "word/_rels/document.xml.rels".to_string(),
            format!(
                r#"<Relationships xmlns="{PKG_REL_NS}">
                  <Relationship Id="rFt" Type="{STRICT_BASE}officeDocument/relationships/fontTable" Target="customFonts.xml"/>
                </Relationships>"#
            )
            .into_bytes(),
        );
        parts.insert(
            "word/customFonts.xml".to_string(),
            format!(
                r#"<w:fonts xmlns:w="{STRICT_W_NS}" xmlns:r="{STRICT_R_NS}">
                  <w:font w:name="{declared_family}">
                    <w:embedRegular r:id="rId1" w:fontKey="{guid}"/>
                    <w:embedBold r:id="rId2"/>
                  </w:font>
                </w:fonts>"#
            )
            .into_bytes(),
        );
        parts.insert(
            "word/_rels/customFonts.xml.rels".to_string(),
            format!(
                r#"<Relationships xmlns="{PKG_REL_NS}">
                  <Relationship Id="rId1" Target="fonts/CustomFace.odttf"/>
                  <Relationship Id="rId2" Target="word/fonts/CustomBold.ttf"/>
                </Relationships>"#
            )
            .into_bytes(),
        );
        // Deliberately store ZIP entry with different case to verify case-insensitive lookup.
        parts.insert("word/fonts/customface.odttf".to_string(), obf);
        parts.insert("word/fonts/custombold.ttf".to_string(), plain_sfnt);

        extract_embedded_fonts(&parts)
    }

    #[test]
    fn localized_cjk_family_is_distinct_from_legacy_weight_alias() {
        let extracted = extract_strict_font_table_fixture("Custom Sans");
        let raw = &extracted[0].data;
        let localized = inject_missing_family_name(raw, "サンプルゴシック", true, false).unwrap();
        assert_eq!(
            embedded_family_aliases(&localized, 0, "Sample Sans"),
            (None, vec!["サンプルゴシック".to_owned()]),
        );
        assert_eq!(
            embedded_family_aliases(raw, 0, "Sample Sans"),
            (Some("Custom Sans".to_owned()), Vec::new()),
        );
    }

    #[test]
    fn extract_embedded_fonts_handles_strict_ooxml_odttf_and_case_insensitive_paths() {
        let extracted = extract_strict_font_table_fixture("Custom Sans");
        assert_eq!(extracted.len(), 2);
        assert_eq!(extracted[0].declared_family, "Custom Sans");
        assert_eq!(extracted[0].actual_family, "Custom Sans");
        assert!(!extracted[0].bold && !extracted[0].italic);
        assert!(extracted[1].bold && !extracted[1].italic);
        assert!(!extracted[0].from_cloud && !extracted[1].from_cloud);
    }

    #[test]
    fn font_relationships_use_typed_internal_parts_and_unambiguous_names() {
        let sample = extract_strict_font_table_fixture("Custom Sans");
        let table = format!(r#"<w:fonts xmlns:w="{STRICT_W_NS}" xmlns:r="{STRICT_R_NS}">
            <w:font w:name="Custom Sans">
                <w:embedRegular r:id="a" w:subsetted="true"/>
                <w:embedItalic r:id="b"/>
                <w:embedBold r:id="c"/>
                <w:embedBoldItalic r:id="d"/>
            </w:font></w:fonts>"#);
        let rels = format!(r#"<Relationships xmlns="{PKG_REL_NS}">
            <Relationship Id="a" Type="{R_NS}/font" Target="fonts/Face%20A.ttf"/>
            <Relationship Id="b" Type="{STRICT_R_NS}/font" Target="/word/fonts/Face%20A.ttf"/>
            <Relationship Id="c" Type="{R_NS}/image" Target="fonts/Face%20A.ttf"/>
            <Relationship Id="d" Type="{R_NS}/font" Target="fonts/Face%20A.ttf" TargetMode="External"/>
        </Relationships>"#);
        let mut parts = HashMap::from([
            (FONT_TABLE.to_owned(), table.into_bytes()),
            (rels_path_for(FONT_TABLE).to_uppercase(), rels.into_bytes()),
            ("word/fonts/face a.ttf".into(), sample[0].data.clone()),
        ]);
        let faces = extract_embedded_fonts(&parts);
        assert_eq!(faces.len(), 2);
        assert!(!faces[0].bold && !faces[0].italic);
        assert!(!faces[1].bold && faces[1].italic);
        parts.insert("word/fonts/FACE A.TTF".into(), Vec::new());
        assert!(extract_embedded_fonts(&parts).is_empty());
        assert_eq!(font_part_path(&parts, FONT_TABLE, "word/fonts/face a.ttf"), Some("word/fonts/face a.ttf"));
        assert_eq!(font_part_path(&parts, FONT_TABLE, "word/fonts/Face A.ttf"), None);
    }

    #[test]
    fn default_namespace_font_table_keeps_obfuscated_style_and_alternate() {
        let sample = extract_strict_font_table_fixture("Custom Sans");
        let guid = "{00112233-4455-6677-8899-AABBCCDDEEFF}";
        let encoded = deobfuscate_odttf(&sample[0].data, guid).unwrap();
        for ns in [STRICT_W_NS, crate::xml_util::W_NS] {
            let table = format!(
                r#"<fonts xmlns="{ns}" xmlns:rel="{STRICT_R_NS}">
                    <font name="École Sans">
                        <altName val="Custom Sans"/>
                        <embedBoldItalic rel:id="face" fontKey="{guid}"/>
                    </font>
                </fonts>"#
            );
            let rels = format!(
                r#"<Relationships xmlns="{PKG_REL_NS}">
                    <Relationship Id="face" Type="{STRICT_R_NS}/font" Target="fonts/style.odttf"/>
                </Relationships>"#
            );
            let parts = HashMap::from([
                (FONT_TABLE.to_owned(), table.into_bytes()),
                (rels_path_for(FONT_TABLE), rels.into_bytes()),
                ("word/fonts/style.odttf".to_owned(), encoded.clone()),
            ]);
            let fonts = extract_embedded_fonts(&parts);
            assert_eq!(fonts.len(), 1);
            assert!(fonts[0].bold && fonts[0].italic);
            assert_eq!(fonts[0].data, sample[0].data);
            let alts = font_table_explicit_alternates(&parts);
            assert_eq!(alts["école sans"], "Custom Sans");
            assert_eq!(font_table_alternates(&parts), alts);
        }
    }

    #[test]
    fn embedded_font_lookup_matches_fullwidth_case_without_changing_character_width() {
        let extracted = extract_strict_font_table_fixture("ＡＢ ゴシックW5");
        assert_eq!(extracted.len(), 2);
        for font in &extracted {
            assert_eq!(font.declared_family.to_ascii_lowercase(), "ａｂ ゴシックw5");
            assert_eq!(font.actual_family, "Custom Sans");
        }
    }

    #[test]
    fn embedded_font_lookup_matches_accented_case_without_merging_style_slots() {
        let extracted = extract_strict_font_table_fixture("École Sans");
        assert_eq!(extracted.len(), 2);
        for font in &extracted {
            assert_eq!(font.declared_family.to_ascii_lowercase(), "école sans");
        }
        assert!(!extracted[0].bold && !extracted[0].italic);
        assert!(extracted[1].bold && !extracted[1].italic);
    }

    #[test]
    fn explicit_font_table_alternates_reads_transitional_and_strict_and_skips_self() {
        const NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        let mut parts = HashMap::new();
        parts.insert(
            "word/fontTable.xml".to_string(),
            format!(
                r#"<w:fonts xmlns:w="{NS}">
                    <w:font w:name="Display Sans"><w:altName w:val="Verdana"/></w:font>
                    <w:font w:name="SelfFace"><w:altName w:val="selfface"/></w:font>
                    <w:font w:name="EmptyAlt"><w:altName w:val="  "/></w:font>
                </w:fonts>"#
            )
            .into_bytes(),
        );
        let alts = font_table_explicit_alternates(&parts);
        assert_eq!(alts.get("display sans").map(String::as_str), Some("Verdana"));
        assert!(!alts.contains_key("selfface"));
        assert!(!alts.contains_key("emptyalt"));

        let mut strict = HashMap::new();
        strict.insert(
            "word/fontTable.xml".to_string(),
            format!(
                r#"<w:fonts xmlns:w="{STRICT_W_NS}">
                    <w:font w:name="Strict Sans"><w:altName w:val="Calibri"/></w:font>
                </w:fonts>"#
            )
            .into_bytes(),
        );
        let strict_alts = font_table_explicit_alternates(&strict);
        assert_eq!(strict_alts.get("strict sans").map(String::as_str), Some("Calibri"));
    }

    #[test]
    fn theme_serif_alternates_match_only_pure_latin_roman_serif_under_cambria_theme() {
        const NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        const A_NS: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
        let mut parts = HashMap::new();
        parts.insert(
            "word/theme/theme1.xml".to_string(),
            format!(
                r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
                    <a:majorFont><a:latin typeface="Cambria"/></a:majorFont>
                    <a:minorFont><a:latin typeface="Calibri"/></a:minorFont>
                </a:fontScheme></a:themeElements></a:theme>"#
            )
            .into_bytes(),
        );
        parts.insert(
            "word/fontTable.xml".to_string(),
            format!(
                r#"<w:fonts xmlns:w="{NS}">
                    <w:font w:name="Custom Old Serif">
                        <w:panose1 w:val="02020502060401020303"/>
                        <w:family w:val="roman"/>
                        <w:sig w:usb0="00000003" w:csb0="00000001"/>
                    </w:font>
                    <w:font w:name="Custom With Alt">
                        <w:altName w:val="Calibri"/>
                        <w:panose1 w:val="02020502060401020303"/>
                        <w:family w:val="roman"/>
                        <w:sig w:usb0="00000003" w:csb0="00000001"/>
                    </w:font>
                    <w:font w:name="Indic Roman">
                        <w:panose1 w:val="020B0604020202020204"/>
                        <w:family w:val="roman"/>
                        <w:sig w:usb0="00008003" w:csb0="00000001"/>
                    </w:font>
                    <w:font w:name="Arabic Roman">
                        <w:panose1 w:val="02020502060401020303"/>
                        <w:family w:val="roman"/>
                        <w:sig w:usb0="00000003" w:csb0="00000041"/>
                    </w:font>
                    <w:font w:name="Invalid PANOSE">
                        <w:panose1 w:val="02中"/>
                        <w:family w:val="roman"/>
                        <w:sig w:usb0="00000003" w:csb0="00000001"/>
                    </w:font>
                    <w:font w:name="Custom Swiss">
                        <w:panose1 w:val="02020502060401020303"/>
                        <w:family w:val="swiss"/>
                        <w:sig w:usb0="00000003" w:csb0="00000001"/>
                    </w:font>
                </w:fonts>"#
            )
            .into_bytes(),
        );
        let alts = font_table_theme_serif_alternates(&parts);
        assert_eq!(alts.get("custom old serif").map(String::as_str), Some("Cambria"));
        assert!(!alts.contains_key("custom with alt"));
        assert!(!alts.contains_key("indic roman"));
        assert!(!alts.contains_key("arabic roman"));
        assert!(!alts.contains_key("custom swiss"));
        assert!(!alts.contains_key("invalid panose"));

        // Non-Cambria theme must not synthesize Cambria alternates.
        parts.insert(
            "word/theme/theme1.xml".to_string(),
            format!(
                r#"<a:theme xmlns:a="{A_NS}"><a:themeElements><a:fontScheme>
                    <a:majorFont><a:latin typeface="Aptos Display"/></a:majorFont>
                    <a:minorFont><a:latin typeface="Aptos"/></a:minorFont>
                </a:fontScheme></a:themeElements></a:theme>"#
            )
            .into_bytes(),
        );
        assert!(font_table_theme_serif_alternates(&parts).is_empty());
    }
}
