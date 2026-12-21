use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;
use ttf_parser::{Face, name_id};

#[derive(Clone, Debug)]
pub(super) struct FontFace {
    pub path: PathBuf,
    pub index: u32,
}

#[derive(Clone, Debug)]
pub(super) struct CachedFaceMetrics {
    pub word_single_ratio: f64,
    pub typst_box_ratio: f64,
    pub ascent_ratio: f64,
    pub descent_ratio: f64,
    pub win_ascent_ratio: f64,
    pub win_descent_ratio: f64,
    pub ext_leading_ratio: f64,
    pub supports_cyrillic: bool,
}

#[derive(Clone)]
struct Variant {
    face: FontFace,
    weight: u16,
    width_class: u16,
    subfamily_penalty: u8,
    dir_priority: u8,
    num_glyphs: u16,
    exact_id1: bool,
    italic: bool,
    east_asian: bool,
    symbol_only: bool,
    typst_family: Option<String>,
    metrics: Option<CachedFaceMetrics>,
}

#[derive(Default)]
pub(super) struct FontIndex {
    files: HashMap<String, FontFace>,
    families: HashMap<String, Vec<Variant>>,
    meta: HashMap<(PathBuf, u32), CachedFaceMetrics>,
    typst_families: HashMap<(PathBuf, u32), String>,
}

/// Resolve paths before reading font data and ignore links outside the selected root.
pub(crate) fn scoped_files(dir: &Path) -> Vec<PathBuf> {
    fn visit(dir: &Path, root: &Path, seen_dirs: &mut HashSet<PathBuf>, files: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            let raw_path = entry.path();
            if ft.is_symlink() {
                let Ok(path) = raw_path.canonicalize() else { continue };
                if !path.starts_with(root) {
                    continue;
                }
                let Ok(metadata) = path.metadata() else { continue };
                if metadata.is_dir() {
                    if seen_dirs.insert(path.clone()) {
                        visit(&path, root, seen_dirs, files);
                    }
                } else if metadata.is_file() && is_font_path(&path) {
                    files.push(path);
                }
            } else if ft.is_dir() {
                if seen_dirs.insert(raw_path.clone()) {
                    visit(&raw_path, root, seen_dirs, files);
                }
            } else if ft.is_file() && is_font_path(&raw_path) {
                files.push(raw_path);
            }
        }
    }

    let mut files = Vec::new();
    if let Ok(root) = dir.canonicalize() {
        let mut seen_dirs = HashSet::from([root.clone()]);
        visit(&root, &root, &mut seen_dirs, &mut files);
    }
    files
}

#[inline]
fn is_font_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc" | "otc"))
}

const META_STUB_THRESHOLD: u64 = 256 * 1024;
const MAX_STUB_BYTES: usize = 6 * 1024 * 1024;

#[inline]
fn wants_metadata_table(tag: [u8; 4]) -> bool {
    matches!(
        &tag,
        b"head"
            | b"hhea"
            | b"maxp"
            | b"OS/2"
            | b"name"
            | b"cmap"
            | b"post"
            | b"fvar"
            | b"MATH"
            | b"STAT"
    )
}

#[inline]
fn rd_be_u16(b: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([b[off], b[off + 1]])
}

#[inline]
fn rd_be_u32(b: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn is_sfnt_scaler(tag: &[u8]) -> bool {
    matches!(tag, b"\x00\x01\x00\x00" | b"OTTO" | b"true" | b"typ1")
}

/// Reads only the OpenType metadata tables (`head`, `hhea`, `maxp`, `OS/2`,
/// `name`, `cmap`, `post`, `fvar`, `MATH`, `STAT`) from large font files so
/// directory scans skip multi-megabyte glyph outline tables (`glyf`/`CFF`).
pub(crate) fn read_sfnt_metadata_bytes(path: &Path) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len == 0 {
        return None;
    }
    if file_len <= META_STUB_THRESHOLD {
        let mut buf = Vec::with_capacity(file_len as usize);
        file.read_to_end(&mut buf).ok()?;
        return Some(buf);
    }
    if let Some(stub) = read_sfnt_metadata_stub(&mut file, file_len) {
        return Some(stub);
    }
    file.seek(SeekFrom::Start(0)).ok()?;
    let mut buf = Vec::with_capacity(file_len as usize);
    file.read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn read_sfnt_metadata_stub(file: &mut File, file_len: u64) -> Option<Vec<u8>> {
    let mut hdr = [0u8; 12];
    file.read_exact(&mut hdr).ok()?;

    let (is_ttc, ttc_ver, face_offsets): (bool, [u8; 4], Vec<u64>) = if &hdr[0..4] == b"ttcf" {
        let ver = [hdr[4], hdr[5], hdr[6], hdr[7]];
        let count = rd_be_u32(&hdr, 8) as usize;
        if count == 0 || count > 256 {
            return None;
        }
        let mut off_buf = vec![0u8; count * 4];
        file.read_exact(&mut off_buf).ok()?;
        let offsets = (0..count)
            .map(|i| u64::from(rd_be_u32(&off_buf, i * 4)))
            .collect();
        (true, ver, offsets)
    } else if is_sfnt_scaler(&hdr[0..4]) {
        (false, [0; 4], vec![0])
    } else {
        return None;
    };

    struct FaceDir {
        scaler: [u8; 4],
        records: Vec<([u8; 4], u32, u32, u32)>, // tag, checksum, src_off, len
    }

    let mut faces = Vec::with_capacity(face_offsets.len());
    let mut unique_slices: HashMap<(u32, u32), usize> = HashMap::new();
    let mut slice_list: Vec<(u32, u32)> = Vec::new();
    let mut total_payload: usize = 0;

    for face_off in face_offsets {
        if face_off + 12 > file_len {
            return None;
        }
        let mut fhdr = [0u8; 12];
        if face_off == 0 && !is_ttc {
            fhdr = hdr;
        } else {
            file.seek(SeekFrom::Start(face_off)).ok()?;
            file.read_exact(&mut fhdr).ok()?;
        }
        if !is_sfnt_scaler(&fhdr[0..4]) {
            return None;
        }
        let num_tables = rd_be_u16(&fhdr, 4) as usize;
        if num_tables == 0 || num_tables > 512 {
            return None;
        }
        let dir_bytes_len = num_tables * 16;
        if face_off + 12 + dir_bytes_len as u64 > file_len {
            return None;
        }
        let mut dir_buf = vec![0u8; dir_bytes_len];
        file.read_exact(&mut dir_buf).ok()?;

        let mut records = Vec::with_capacity(10);
        for i in 0..num_tables {
            let rec = &dir_buf[i * 16..(i + 1) * 16];
            let tag = [rec[0], rec[1], rec[2], rec[3]];
            if !wants_metadata_table(tag) {
                continue;
            }
            let checksum = rd_be_u32(rec, 4);
            let offset = rd_be_u32(rec, 8);
            let length = rd_be_u32(rec, 12);
            if u64::from(offset) + u64::from(length) > file_len {
                return None;
            }
            let key = (offset, length);
            if !unique_slices.contains_key(&key) {
                let padded = ((length as usize) + 3) & !3;
                total_payload = total_payload.checked_add(padded)?;
                if total_payload > MAX_STUB_BYTES {
                    return None;
                }
                let idx = slice_list.len();
                unique_slices.insert(key, idx);
                slice_list.push(key);
            }
            records.push((tag, checksum, offset, length));
        }
        if records.is_empty() {
            return None;
        }
        records.sort_unstable_by_key(|r| r.0);
        faces.push(FaceDir {
            scaler: [fhdr[0], fhdr[1], fhdr[2], fhdr[3]],
            records,
        });
    }

    // Read unique tables in ascending file offset order to minimize disk seeks.
    let mut order: Vec<usize> = (0..slice_list.len()).collect();
    order.sort_unstable_by_key(|&i| slice_list[i].0);

    let header_size = if is_ttc {
        12 + faces.len() * 4
    } else {
        0
    };
    let mut dir_offsets = Vec::with_capacity(faces.len());
    let mut cursor = header_size;
    for f in &faces {
        dir_offsets.push(cursor);
        cursor += 12 + f.records.len() * 16;
    }
    cursor = (cursor + 3) & !3;

    let mut dst_offsets = vec![0u32; slice_list.len()];
    let mut out = vec![0u8; cursor + total_payload];
    let mut write_pos = cursor;
    for idx in order {
        let (src_off, length) = slice_list[idx];
        dst_offsets[idx] = write_pos as u32;
        if length > 0 {
            file.seek(SeekFrom::Start(u64::from(src_off))).ok()?;
            file.read_exact(&mut out[write_pos..write_pos + length as usize])
                .ok()?;
        }
        write_pos += ((length as usize) + 3) & !3;
    }

    if is_ttc {
        out[0..4].copy_from_slice(b"ttcf");
        out[4..8].copy_from_slice(&ttc_ver);
        out[8..12].copy_from_slice(&(faces.len() as u32).to_be_bytes());
        for (i, &off) in dir_offsets.iter().enumerate() {
            let p = 12 + i * 4;
            out[p..p + 4].copy_from_slice(&(off as u32).to_be_bytes());
        }
    }

    for (f, &dir_off) in faces.iter().zip(&dir_offsets) {
        let n = f.records.len() as u16;
        let max_pow2 = if n == 0 {
            0u16
        } else {
            1u16 << (15 - n.leading_zeros() as u16)
        };
        let search_range = max_pow2 * 16;
        let entry_selector = if max_pow2 == 0 {
            0u16
        } else {
            max_pow2.trailing_zeros() as u16
        };
        let range_shift = n * 16 - search_range;

        out[dir_off..dir_off + 4].copy_from_slice(&f.scaler);
        out[dir_off + 4..dir_off + 6].copy_from_slice(&n.to_be_bytes());
        out[dir_off + 6..dir_off + 8].copy_from_slice(&search_range.to_be_bytes());
        out[dir_off + 8..dir_off + 10].copy_from_slice(&entry_selector.to_be_bytes());
        out[dir_off + 10..dir_off + 12].copy_from_slice(&range_shift.to_be_bytes());

        for (ri, &(tag, checksum, src_off, length)) in f.records.iter().enumerate() {
            let p = dir_off + 12 + ri * 16;
            let dst_off = dst_offsets[unique_slices[&(src_off, length)]];
            out[p..p + 4].copy_from_slice(&tag);
            out[p + 4..p + 8].copy_from_slice(&checksum.to_be_bytes());
            out[p + 8..p + 12].copy_from_slice(&dst_off.to_be_bytes());
            out[p + 12..p + 16].copy_from_slice(&length.to_be_bytes());
        }
    }

    Some(out)
}

fn extract_cached_metrics(face: &Face<'_>) -> Option<CachedFaceMetrics> {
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
                // Typst's `ShapedText::measure` clamps `top` and `bottom` to `>= 0`
                // (`top.set_max(ascender)`, `bottom.set_max(-descender)`). Legacy fonts
                // with a positive `OS/2.sTypoDescender` (e.g. `Lucida Sans Typewriter`,
                // `sTypoDescender = +420`) therefore render with `bottom = 0` and box
                // height `ascender / upem` rather than `(ascender - descender) / upem`.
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
            // MS Word places GDI `tmExternalLeading` above the baseline only for legacy
            // non-`USE_TYPO_METRICS` fonts (e.g. Times New Roman `hhea.lineGap=87`, Arial `67`).
            // For `USE_TYPO_METRICS` faces (`fsSelection & 0x80`), `sTypoLineGap` is line-box
            // spacing below/between lines, not a top baseline shift.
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

    let supports_cyrillic = face.glyph_index('а').is_some() && face.glyph_index('Я').is_some();

    Some(CachedFaceMetrics {
        word_single_ratio: word_adv,
        typst_box_ratio: typst_box,
        ascent_ratio: asc_r,
        descent_ratio: desc_r,
        win_ascent_ratio: win_asc_r,
        win_descent_ratio: win_desc_r,
        ext_leading_ratio: ext_leading_r,
        supports_cyrillic,
    })
}

struct ParsedFontFile {
    filename_low: String,
    first_face: Option<FontFace>,
    entries: Vec<(Vec<(String, bool)>, Variant)>,
}

pub(crate) fn legacy_narrow_family_name(path: &Path, index: u32, typst_family: &str) -> Option<String> {
    let data = read_sfnt_metadata_bytes(path).or_else(|| fs::read(path).ok())?;
    let font = Face::parse(&data, index).ok()?;
    find_narrow_family_name(&font, typst_family)
}

/// Returns the unstripped `"<Family> Variable"` name (e.g. `"Segoe UI Variable"`) when Typst's
/// `FontInfo` stripped `" Variable"` from a variable font, colliding with a static family of the
/// same base name (`"Segoe UI"`).
pub(crate) fn legacy_variable_family_name(
    path: &Path,
    index: u32,
    typst_family: &str,
) -> Option<String> {
    let data = read_sfnt_metadata_bytes(path).or_else(|| fs::read(path).ok())?;
    let font = Face::parse(&data, index).ok()?;
    find_variable_family_name(&font, typst_family)
}

fn find_variable_family_name(font: &Face<'_>, typst_family: &str) -> Option<String> {
    font.names()
        .into_iter()
        .filter(|entry| matches!(entry.name_id, name_id::TYPOGRAPHIC_FAMILY | name_id::FAMILY))
        .filter_map(|entry| entry.to_string())
        .map(|name| name.trim().to_string())
        .find(|name| {
            let low = name.to_ascii_lowercase();
            low.strip_suffix(" variable")
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(typst_family))
        })
}

/// Returns the Win32 GDI legacy Name ID 1 subfamily (e.g. `"Segoe UI Light"`,
/// `"Segoe UI Semilight"`, `"Calibri Light"`) when Typst collapsed it under Name ID 16.
pub(crate) fn legacy_weight_subfamily_name(
    path: &Path,
    index: u32,
    typst_family: &str,
) -> Option<String> {
    let data = read_sfnt_metadata_bytes(path).or_else(|| fs::read(path).ok())?;
    let font = Face::parse(&data, index).ok()?;
    find_weight_subfamily_name(&font, typst_family)
}

fn find_weight_subfamily_name(font: &Face<'_>, typst_family: &str) -> Option<String> {
    font.names()
        .into_iter()
        .filter(|entry| entry.name_id == name_id::FAMILY)
        .filter_map(|entry| entry.to_string())
        .map(|name| name.trim().to_string())
        .find(|name| {
            let low = name.to_ascii_lowercase();
            [" light", " semilight"].iter().any(|suffix| {
                low.strip_suffix(suffix)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(typst_family))
            })
        })
}

fn find_narrow_family_name(font: &Face<'_>, typst_family: &str) -> Option<String> {
    font.names()
        .into_iter()
        .filter(|entry| entry.name_id == name_id::FAMILY)
        .filter_map(|entry| entry.to_string())
        .map(|name| name.trim().to_string())
        .find(|name| {
            name.len() > typst_family.len()
                && name.ends_with(" Narrow")
                && !name.eq_ignore_ascii_case(typst_family)
        })
}

fn preferred_english_family_name(font: &Face<'_>) -> Option<String> {
    let mut best: Option<(u8, String)> = None;
    for entry in font.names() {
        if !matches!(entry.name_id, name_id::FAMILY | name_id::TYPOGRAPHIC_FAMILY) {
            continue;
        }
        let Some(raw) = entry.to_string() else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_id1 = entry.name_id == name_id::FAMILY;
        let is_win_en = entry.platform_id == ttf_parser::PlatformId::Windows
            && entry.language_id == 0x0409;
        let is_ascii = trimmed.is_ascii();
        let rank = match (is_id1, is_win_en, is_ascii) {
            (true, true, true) => 0,
            (false, true, true) => 1,
            (true, _, true) => 2,
            (false, _, true) => 3,
            (true, _, false) => 4,
            (false, _, false) => 5,
        };
        if best.as_ref().is_none_or(|(br, _)| rank < *br) {
            best = Some((rank, trimmed.to_owned()));
            if rank == 0 {
                break;
            }
        }
    }
    best.map(|(_, name)| name)
}

fn is_non_standard_subfamily(sub_low: &str) -> bool {
    if sub_low.is_empty()
        || matches!(
            sub_low,
            "regular"
                | "normal"
                | "roman"
                | "book"
                | "plain"
                | "bold"
                | "italic"
                | "oblique"
                | "bold italic"
                | "bold oblique"
                | "text"
                | "text italic"
        )
    {
        return false;
    }
    sub_low.split_whitespace().any(|tok| {
        matches!(
            tok,
            "light"
                | "thin"
                | "extralight"
                | "ultralight"
                | "hairline"
                | "semilight"
                | "demilight"
                | "narrow"
                | "condensed"
                | "semicondensed"
                | "compressed"
                | "extended"
                | "expanded"
                | "black"
                | "heavy"
                | "extrabold"
                | "ultrabold"
                | "semibold"
                | "demibold"
                | "medium"
                | "display"
                | "banner"
                | "small"
                | "subheading"
                | "heading"
        )
    })
}

fn extract_fvar_instance_subfamilies(font: &Face<'_>) -> Vec<String> {
    let Some(fvar) = font.raw_face().table(ttf_parser::Tag::from_bytes(b"fvar")) else {
        return Vec::new();
    };
    if fvar.len() < 16 {
        return Vec::new();
    }
    let axes_off = rd_be_u16(fvar, 4) as usize;
    let axis_cnt = rd_be_u16(fvar, 8) as usize;
    let axis_sz = rd_be_u16(fvar, 10) as usize;
    let inst_cnt = rd_be_u16(fvar, 12) as usize;
    let inst_sz = rd_be_u16(fvar, 14) as usize;
    let Some(inst_base) = axis_cnt.checked_mul(axis_sz).and_then(|n| axes_off.checked_add(n)) else {
        return Vec::new();
    };
    if inst_sz < 4 || inst_cnt == 0 {
        return Vec::new();
    }
    let mut name_by_id: HashMap<u16, String> = HashMap::new();
    for entry in font.names() {
        if entry.name_id < 256 {
            continue;
        }
        let Some(raw) = entry.to_string() else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() || !trimmed.is_ascii() {
            continue;
        }
        let is_win_en = entry.platform_id == ttf_parser::PlatformId::Windows
            && entry.language_id == 0x0409;
        if is_win_en || !name_by_id.contains_key(&entry.name_id) {
            name_by_id.insert(entry.name_id, trimmed.to_ascii_lowercase());
        }
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for i in 0..inst_cnt {
        let Some(off) = i.checked_mul(inst_sz).and_then(|n| inst_base.checked_add(n)) else {
            break;
        };
        if off + 2 > fvar.len() {
            break;
        }
        let sub_id = rd_be_u16(fvar, off);
        let Some(inst_name) = name_by_id.get(&sub_id) else {
            continue;
        };
        let stripped = strip_regular_bold_italic_tokens(inst_name);
        for cand in [inst_name.as_str(), stripped.as_str()] {
            if !cand.is_empty()
                && !matches!(
                    cand,
                    "regular" | "bold" | "italic" | "bold italic" | "oblique" | "bold oblique"
                )
                && seen.insert(cand.to_string())
            {
                out.push(cand.to_string());
            }
        }
    }
    out
}

fn strip_regular_bold_italic_tokens(name: &str) -> String {
    name.split_whitespace()
        .filter(|tok| !matches!(*tok, "regular" | "normal" | "bold" | "italic" | "oblique"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn parse_font_file(path: &Path, data: &[u8]) -> Option<ParsedFontFile> {
    let filename_low = path
        .file_name()
        .and_then(|name| name.to_str())?
        .to_ascii_lowercase();
    let count = ttf_parser::fonts_in_collection(data).unwrap_or(1);
    let mut first_face = None;
    let mut entries = Vec::with_capacity(count as usize);
    for index in 0..count {
        let Ok(font) = Face::parse(data, index) else {
            continue;
        };
        let face = FontFace {
            path: path.to_path_buf(),
            index,
        };
        if index == 0 {
            first_face = Some(face.clone());
        }
        let typst_family: Option<String> = preferred_english_family_name(&font);
        let mut name_map: HashMap<String, bool> = HashMap::new();
        let mut base_families: Vec<String> = Vec::new();
        let mut subfamily_penalty = 0u8;
        for entry in font.names() {
            if matches!(entry.name_id, name_id::SUBFAMILY | name_id::TYPOGRAPHIC_SUBFAMILY) {
                if let Some(raw) = entry.to_string() {
                    let sub_low = raw.trim().to_ascii_lowercase();
                    if is_non_standard_subfamily(&sub_low) {
                        subfamily_penalty = 1;
                    }
                }
                continue;
            }
            if !matches!(entry.name_id, name_id::FAMILY | name_id::TYPOGRAPHIC_FAMILY) {
                continue;
            }
            let Some(raw) = entry.to_string() else {
                continue;
            };
            let trimmed = raw.trim().to_lowercase();
            if trimmed.is_empty() {
                continue;
            }
            if !base_families.contains(&trimmed) {
                base_families.push(trimmed.clone());
            }
            let is_id1 = entry.name_id == name_id::FAMILY;
            name_map
                .entry(trimmed)
                .and_modify(|flag| *flag |= is_id1)
                .or_insert(is_id1);
        }
        // Register OpenType `fvar` named instance family aliases (e.g. "Bahnschrift Condensed",
        // "Sitka Heading", "Segoe UI Variable Display") with `exact_id1 = false` so static faces
        // always retain priority while variable subfamilies resolve directly to their VF file.
        if font.is_variable() {
            for inst_sub in extract_fvar_instance_subfamilies(&font) {
                for base in &base_families {
                    let candidate_base = base.strip_suffix(" text").unwrap_or(base.as_str());
                    for root in [base.as_str(), candidate_base] {
                        let alias = format!("{root} {inst_sub}");
                        name_map.entry(alias).or_insert(false);
                    }
                }
            }
        }
        let mut names: Vec<(String, bool)> = name_map.into_iter().collect();
        names.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let east_asian = ['一', '人'].iter().all(|&ch| font.glyph_index(ch).is_some())
            || ['가', '한'].iter().all(|&ch| font.glyph_index(ch).is_some());
        // ulCodePageRange1 bit 31 marks the Windows symbol encoding.
        let symbol_only = ['A', 'a'].iter().all(|&ch| font.glyph_index(ch).is_none())
            && font
                .raw_face()
                .table(ttf_parser::Tag::from_bytes(b"OS/2"))
                .and_then(|table| table.get(78..86))
                .is_some_and(|code_pages| code_pages[0] & 0x80 != 0);
        let metrics = extract_cached_metrics(&font);
        let variant = Variant {
            face,
            weight: font.weight().to_number(),
            width_class: font.width().to_number(),
            subfamily_penalty,
            dir_priority: 0,
            num_glyphs: font.number_of_glyphs(),
            exact_id1: true,
            italic: font.is_italic() || font.is_oblique(),
            east_asian,
            symbol_only,
            typst_family,
            metrics,
        };
        entries.push((names, variant));
    }
    Some(ParsedFontFile {
        filename_low,
        first_face,
        entries,
    })
}

impl FontIndex {
    pub fn scan(dirs: &[PathBuf]) -> Self {
        Self::scan_direct(dirs)
    }

    pub fn is_empty(&self) -> bool {
        self.families.is_empty() && self.files.is_empty()
    }

    /// Merges missing families, filenames, and metadata from `other` without
    /// overwriting any face already discovered in `self`.
    pub fn merge_missing_from(&mut self, other: FontIndex) {
        for (name, face) in other.files {
            self.files.entry(name).or_insert(face);
        }
        for (key, m) in other.meta {
            self.meta.entry(key).or_insert(m);
        }
        for (key, tf) in other.typst_families {
            self.typst_families.entry(key).or_insert(tf);
        }
        for (fam, variants) in other.families {
            self.families.entry(fam).or_insert(variants);
        }
    }

    pub fn from_memory_fonts(fonts: &[(PathBuf, std::sync::Arc<Vec<u8>>)]) -> (Self, usize) {
        let mut index = Self::default();
        let mut face_count = 0usize;
        for (path, data) in fonts {
            if let Some(item) = parse_font_file(path, data) {
                if let Some(first) = item.first_face {
                    index.files.entry(item.filename_low).or_insert(first);
                }
                for (names, variant) in item.entries {
                    face_count += 1;
                    let key = (variant.face.path.clone(), variant.face.index);
                    if let Some(ref m) = variant.metrics {
                        index.meta.entry(key.clone()).or_insert_with(|| m.clone());
                    }
                    if let Some(ref tf) = variant.typst_family {
                        index.typst_families.entry(key).or_insert_with(|| tf.clone());
                    }
                    for (name, exact_id1) in names {
                        let mut v = variant.clone();
                        v.exact_id1 = exact_id1;
                        index.families.entry(name).or_default().push(v);
                    }
                }
            }
        }
        (index, face_count)
    }

    fn scan_direct(dirs: &[PathBuf]) -> Self {
        let mut all_files: Vec<(u8, PathBuf)> = Vec::new();
        for (dir_idx, dir) in dirs.iter().enumerate() {
            let prio = u8::try_from(dir_idx).unwrap_or(u8::MAX);
            let mut files = scoped_files(dir);
            files.sort_unstable();
            all_files.extend(files.into_iter().map(|p| (prio, p)));
        }
        #[cfg(not(target_arch = "wasm32"))]
        let parsed: Vec<Option<(u8, ParsedFontFile)>> = all_files
            .par_iter()
            .map(|(prio, path)| {
                let data = read_sfnt_metadata_bytes(path)?;
                let mut res = parse_font_file(path, &data)?;
                if res.entries.is_empty() {
                    let full = fs::read(path).ok()?;
                    res = parse_font_file(path, &full)?;
                }
                Some((*prio, res))
            })
            .collect();
        #[cfg(target_arch = "wasm32")]
        let parsed: Vec<Option<(u8, ParsedFontFile)>> = all_files
            .iter()
            .map(|(prio, path)| {
                let data = read_sfnt_metadata_bytes(path)?;
                let mut res = parse_font_file(path, &data)?;
                if res.entries.is_empty() {
                    let full = fs::read(path).ok()?;
                    res = parse_font_file(path, &full)?;
                }
                Some((*prio, res))
            })
            .collect();
        let mut index = Self::default();
        for (prio, item) in parsed.into_iter().flatten() {
            if let Some(first) = item.first_face {
                index.files.entry(item.filename_low).or_insert(first);
            }
            for (names, mut variant) in item.entries {
                variant.dir_priority = prio;
                let key = (variant.face.path.clone(), variant.face.index);
                if let Some(ref m) = variant.metrics {
                    index.meta.entry(key.clone()).or_insert_with(|| m.clone());
                }
                if let Some(ref tf) = variant.typst_family {
                    index.typst_families.entry(key).or_insert_with(|| tf.clone());
                }
                for (name, exact_id1) in names {
                    let mut v = variant.clone();
                    v.exact_id1 = exact_id1;
                    index.families.entry(name).or_default().push(v);
                }
            }
        }
        index
    }

    pub fn family(&self, low: &str, bold: bool, italic: bool) -> Option<&FontFace> {
        self.select(low, bold, italic, |_| true)
    }

    /// Unlike `family`, never count a nearest-weight or upright fallback
    /// as an installed copy of a document's requested style.
    pub fn has_style(&self, low: &str, bold: bool, italic: bool) -> Option<bool> {
        let variants = self.families.get(low)?;
        Some(variants.iter().any(|v| v.italic == italic && (v.weight >= 600) == bold))
    }

    #[cfg(test)]
    pub fn has_only_bold_faces(&self, low: &str) -> bool {
        self.families
            .get(low)
            .is_some_and(|vs| !vs.is_empty() && vs.iter().all(|v| v.weight >= 600))
    }

    pub fn lacks_regular_weight_face(&self, low: &str) -> bool {
        self.families.get(low).is_some_and(|vs| {
            !vs.is_empty()
                && !vs.iter().any(|v| {
                    !v.italic
                        && ((351..=549).contains(&v.weight)
                            || (v.weight <= 549 && v.subfamily_penalty == 0))
                })
        })
    }

    pub fn has_primary_dir_face(&self, low: &str) -> bool {
        self.families
            .get(low)
            .is_some_and(|vs| vs.iter().any(|v| v.dir_priority == 0))
    }

    pub fn body_family(&self, low: &str, bold: bool, italic: bool) -> Option<&FontFace> {
        // East Asian runs already have an independent font slot and fallback.
        // Symbol fonts also have a separate, explicit OOXML symbol route.
        self.select(low, bold, italic, |variant| {
            !variant.east_asian && !variant.symbol_only
        })
    }

    pub fn family_at_path(
        &self,
        low: &str,
        path: &Path,
        bold: bool,
        italic: bool,
    ) -> Option<&FontFace> {
        self.select(low, bold, italic, |variant| variant.face.path == path)
    }

    pub fn cached_metrics(&self, face: &FontFace) -> Option<&CachedFaceMetrics> {
        self.meta.get(&(face.path.clone(), face.index))
    }

    pub fn cached_typst_family(&self, face: &FontFace) -> Option<&str> {
        self.typst_families
            .get(&(face.path.clone(), face.index))
            .map(String::as_str)
    }

    /// Returns `true` when the indexed regular face for `family` maps `ch`
    /// to a non-zero glyph ID in its OpenType `cmap` table.
    pub fn font_has_glyph(&self, family: &str, ch: char) -> bool {
        let low = family.trim().trim_matches(['"', '\'']).to_lowercase();
        if low.is_empty() {
            return false;
        }
        let Some(face) = self.family(&low, false, false) else {
            return false;
        };
        if let Some(mem) = crate::metrics::memory_font_bytes(&face.path) {
            return Face::parse(&mem, face.index)
                .ok()
                .and_then(|ttf| ttf.glyph_index(ch))
                .is_some_and(|gid| gid.0 != 0);
        }
        let Some(bytes) =
            read_sfnt_metadata_bytes(&face.path).or_else(|| fs::read(&face.path).ok())
        else {
            return false;
        };
        Face::parse(&bytes, face.index)
            .ok()
            .and_then(|ttf| ttf.glyph_index(ch))
            .is_some_and(|gid| gid.0 != 0)
    }

    fn select(
        &self,
        low: &str,
        bold: bool,
        italic: bool,
        accept: impl Fn(&Variant) -> bool,
    ) -> Option<&FontFace> {
        self.families
            .get(low)?
            .iter()
            .filter(|variant| accept(variant))
            .min_by_key(|variant| {
                (
                    variant.italic != italic,
                    variant.width_class.abs_diff(5),
                    variant.weight.abs_diff(if bold { 700 } else { 400 }),
                    variant.subfamily_penalty,
                    !variant.exact_id1,
                    variant.dir_priority,
                    std::cmp::Reverse(variant.num_glyphs),
                    variant.face.path.as_os_str(),
                    variant.face.index,
                )
            })
            .map(|variant| &variant.face)
    }

    pub fn filename(&self, name: &str) -> Option<&FontFace> {
        self.files.get(name)
    }

    #[cfg(test)]
    pub fn from_filenames(files: HashMap<String, PathBuf>) -> Self {
        let mut index = Self::default();
        for (name, path) in files {
            index.add_filename(name, path);
        }
        index
    }

    #[cfg(test)]
    pub fn add_filename(&mut self, name: String, path: PathBuf) {
        self.files.insert(name, FontFace { path, index: 0 });
    }

    #[cfg(test)]
    pub fn add_named_face(&mut self, family: &str, path: PathBuf) {
        self.families.entry(family.into()).or_default().push(Variant {
            face: FontFace { path, index: 0 },
            italic: false,
            weight: 400,
            width_class: 5,
            subfamily_penalty: 0,
            dir_priority: 0,
            num_glyphs: 256,
            exact_id1: true,
            east_asian: false,
            symbol_only: false,
            typst_family: None,
            metrics: None,
        });
    }
}

#[cfg(test)]
mod selection_tests {
    use super::*;

    #[test]
    fn subfamily_penalty_prefers_regular_over_light_at_equal_weight() {
        assert!(!is_non_standard_subfamily("regular"));
        assert!(!is_non_standard_subfamily("bold italic"));
        assert!(is_non_standard_subfamily("light"));
        assert!(is_non_standard_subfamily("semilight"));
        assert!(is_non_standard_subfamily("condensed"));

        let mut idx = FontIndex::default();
        idx.families.entry("candara".to_string()).or_default().push(Variant {
            face: FontFace {
                path: PathBuf::from("candaral.ttf"),
                index: 0,
            },
            weight: 400,
            width_class: 5,
            subfamily_penalty: 1,
            dir_priority: 0,
            num_glyphs: 500,
            exact_id1: true,
            italic: false,
            east_asian: false,
            symbol_only: false,
            typst_family: None,
            metrics: None,
        });
        idx.families.entry("candara".to_string()).or_default().push(Variant {
            face: FontFace {
                path: PathBuf::from("candara.ttf"),
                index: 0,
            },
            weight: 400,
            width_class: 5,
            subfamily_penalty: 0,
            dir_priority: 0,
            num_glyphs: 500,
            exact_id1: true,
            italic: false,
            east_asian: false,
            symbol_only: false,
            typst_family: None,
            metrics: None,
        });
        assert_eq!(
            idx.family("candara", false, false).unwrap().path,
            Path::new("candara.ttf")
        );
    }

    #[test]
    fn has_only_bold_faces_distinguishes_absent_bold_only_and_regular_families() {
        let mut idx = FontIndex::default();
        assert!(!idx.has_only_bold_faces("missing family"));
        assert!(!idx.lacks_regular_weight_face("missing family"));
        idx.families.entry("serif cloud".to_string()).or_default().push(Variant {
            face: FontFace {
                path: PathBuf::from("serif-bold.ttf"),
                index: 0,
            },
            weight: 700,
            width_class: 5,
            subfamily_penalty: 0,
            dir_priority: 0,
            num_glyphs: 400,
            exact_id1: true,
            italic: false,
            east_asian: false,
            symbol_only: false,
            typst_family: None,
            metrics: None,
        });
        assert!(idx.has_only_bold_faces("serif cloud"));
        assert!(idx.lacks_regular_weight_face("serif cloud"));
        idx.families.entry("light only".to_string()).or_default().push(Variant {
            face: FontFace {
                path: PathBuf::from("light-only.ttf"),
                index: 0,
            },
            weight: 300,
            width_class: 5,
            subfamily_penalty: 1,
            dir_priority: 0,
            num_glyphs: 400,
            exact_id1: true,
            italic: false,
            east_asian: false,
            symbol_only: false,
            typst_family: None,
            metrics: None,
        });
        assert!(idx.lacks_regular_weight_face("light only"));
        idx.families.entry("book regular".to_string()).or_default().push(Variant {
            face: FontFace {
                path: PathBuf::from("book-regular.ttf"),
                index: 0,
            },
            weight: 300,
            width_class: 5,
            subfamily_penalty: 0,
            dir_priority: 0,
            num_glyphs: 400,
            exact_id1: true,
            italic: false,
            east_asian: false,
            symbol_only: false,
            typst_family: None,
            metrics: None,
        });
        assert!(!idx.lacks_regular_weight_face("book regular"));
        idx.add_named_face("serif cloud", PathBuf::from("serif-regular.ttf"));
        assert!(!idx.has_only_bold_faces("serif cloud"));
        assert!(!idx.lacks_regular_weight_face("serif cloud"));
    }

    #[test]
    fn select_prefers_earlier_dir_then_richer_glyph_coverage() {
        let mut idx = FontIndex::default();
        idx.families.entry("dupface".to_string()).or_default().push(Variant {
            face: FontFace {
                path: PathBuf::from("a_subset.ttf"),
                index: 0,
            },
            weight: 400,
            width_class: 5,
            subfamily_penalty: 0,
            dir_priority: 1,
            num_glyphs: 2000,
            exact_id1: true,
            italic: false,
            east_asian: false,
            symbol_only: false,
            typst_family: None,
            metrics: None,
        });
        idx.families.entry("dupface".to_string()).or_default().push(Variant {
            face: FontFace {
                path: PathBuf::from("z_sys_small.ttf"),
                index: 0,
            },
            weight: 400,
            width_class: 5,
            subfamily_penalty: 0,
            dir_priority: 0,
            num_glyphs: 900,
            exact_id1: true,
            italic: false,
            east_asian: false,
            symbol_only: false,
            typst_family: None,
            metrics: None,
        });
        idx.families.entry("dupface".to_string()).or_default().push(Variant {
            face: FontFace {
                path: PathBuf::from("m_sys_full.ttf"),
                index: 0,
            },
            weight: 400,
            width_class: 5,
            subfamily_penalty: 0,
            dir_priority: 0,
            num_glyphs: 1400,
            exact_id1: true,
            italic: false,
            east_asian: false,
            symbol_only: false,
            typst_family: None,
            metrics: None,
        });
        assert_eq!(
            idx.family("dupface", false, false).unwrap().path,
            Path::new("m_sys_full.ttf")
        );
    }
}
