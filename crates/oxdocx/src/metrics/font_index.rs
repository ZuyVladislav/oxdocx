use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;
use ttf_parser::{Face, name_id};
use typst::text::FontInfo;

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
    pub supports_cyrillic: bool,
}

#[derive(Clone)]
struct Variant {
    face: FontFace,
    weight: u16,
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

    let (typst_box, asc_r, desc_r, win_asc_r, win_desc_r, word_adv) =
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
            let (wa_r, wd_r, word_h) = if os2.use_typographic_metrics() {
                (ar, dr, (typo_asc - typo_desc + typo_gap) / upem)
            } else {
                let win_h = (win_asc + win_desc) / upem;
                (win_asc / upem, win_desc / upem, win_h.max(hhea_adv))
            };
            (tb, ar, dr, wa_r, wd_r, word_h)
        } else {
            (
                hhea_box,
                hhea_asc / upem,
                hhea_desc.abs() / upem,
                hhea_asc / upem,
                hhea_desc.abs() / upem,
                hhea_adv,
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
        supports_cyrillic,
    })
}

struct ParsedFontFile {
    filename_low: String,
    first_face: Option<FontFace>,
    entries: Vec<(Vec<String>, Variant)>,
    infos: Vec<(PathBuf, u32, FontInfo)>,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn legacy_narrow_family_name(path: &Path, index: u32, typst_family: &str) -> Option<String> {
    let data = read_sfnt_metadata_bytes(path).or_else(|| fs::read(path).ok())?;
    let font = Face::parse(&data, index).ok()?;
    find_narrow_family_name(&font, typst_family)
}

/// Returns the unstripped `"<Family> Variable"` name (e.g. `"Segoe UI Variable"`) when Typst's
/// `FontInfo` stripped `" Variable"` from a variable font, colliding with a static family of the
/// same base name (`"Segoe UI"`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn legacy_variable_family_name(
    path: &Path,
    index: u32,
    typst_family: &str,
) -> Option<String> {
    let data = read_sfnt_metadata_bytes(path).or_else(|| fs::read(path).ok())?;
    let font = Face::parse(&data, index).ok()?;
    find_variable_family_name(&font, typst_family)
}

#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn legacy_weight_subfamily_name(
    path: &Path,
    index: u32,
    typst_family: &str,
) -> Option<String> {
    let data = read_sfnt_metadata_bytes(path).or_else(|| fs::read(path).ok())?;
    let font = Face::parse(&data, index).ok()?;
    find_weight_subfamily_name(&font, typst_family)
}

#[cfg(not(target_arch = "wasm32"))]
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

fn parse_font_file(path: &Path, data: &[u8], collect_infos: bool) -> Option<ParsedFontFile> {
    let filename_low = path
        .file_name()
        .and_then(|name| name.to_str())?
        .to_ascii_lowercase();
    let count = ttf_parser::fonts_in_collection(data).unwrap_or(1);
    let mut first_face = None;
    let mut entries = Vec::with_capacity(count as usize);
    let mut infos = Vec::new();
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
        let info = if collect_infos {
            FontInfo::new(data, index)
        } else {
            None
        };
        let mut typst_family = info.as_ref().map(|fi| fi.family.clone());
        if let Some(fi) = info {
            // Typst strips "Narrow" from legacy Name ID 1 families into `FontStretch::Condensed` /
            // `SemiCondensed`, so `font: ("Aptos Narrow", "Intos Narrow", ...)` misses the narrow
            // face unless we also expose its legacy family name at normal stretch.
            if fi.variant.stretch != typst::text::FontStretch::NORMAL {
                if let Some(narrow_family) = find_narrow_family_name(&font, &fi.family) {
                    typst_family = Some(narrow_family.clone());
                    let mut alias = fi.clone();
                    alias.family = narrow_family;
                    alias.variant.stretch = typst::text::FontStretch::NORMAL;
                    infos.push((path.to_path_buf(), index, alias));
                }
            }
            infos.push((path.to_path_buf(), index, fi));
        }
        let mut names: Vec<_> = font
            .names()
            .into_iter()
            .filter(|entry| {
                matches!(entry.name_id, name_id::FAMILY | name_id::TYPOGRAPHIC_FAMILY)
            })
            .filter_map(|entry| entry.to_string())
            .map(|name| name.trim().to_lowercase())
            .filter(|name| !name.is_empty())
            .collect();
        names.sort_unstable();
        names.dedup();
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
        infos,
    })
}

impl FontIndex {
    pub fn scan(dirs: &[PathBuf]) -> Self {
        Self::scan_internal(dirs, false).0
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn scan_with_font_infos(dirs: &[PathBuf]) -> (Self, Vec<(PathBuf, u32, FontInfo)>) {
        Self::scan_internal(dirs, true)
    }

    fn insert_parsed(
        &mut self,
        item: ParsedFontFile,
        mut all_infos: Option<&mut Vec<(PathBuf, u32, FontInfo)>>,
    ) {
        if let Some(first) = item.first_face {
            self.files.entry(item.filename_low).or_insert(first);
        }
        for (names, variant) in item.entries {
            let key = (variant.face.path.clone(), variant.face.index);
            if let Some(ref m) = variant.metrics {
                self.meta.entry(key.clone()).or_insert_with(|| m.clone());
            }
            if let Some(ref tf) = variant.typst_family {
                self.typst_families.entry(key).or_insert_with(|| tf.clone());
            }
            for name in names {
                self.families
                    .entry(name)
                    .or_default()
                    .push(variant.clone());
            }
        }
        if let Some(ref mut infos) = all_infos {
            infos.extend(item.infos);
        }
    }

    pub fn from_memory_fonts(fonts: &[(String, Vec<u8>)]) -> Self {
        let mut index = Self::default();
        for (name, bytes) in fonts {
            if let Some(parsed) = parse_font_file(Path::new(name), bytes, false) {
                index.insert_parsed(parsed, None);
            }
        }
        index
    }

    fn scan_internal(dirs: &[PathBuf], collect_infos: bool) -> (Self, Vec<(PathBuf, u32, FontInfo)>) {
        let mut all_files = Vec::new();
        for dir in dirs {
            let mut files = scoped_files(dir);
            files.sort_unstable();
            all_files.extend(files);
        }

        #[cfg(not(target_arch = "wasm32"))]
        let parsed: Vec<Option<ParsedFontFile>> = all_files
            .par_iter()
            .map(|path| {
                let data = read_sfnt_metadata_bytes(path)?;
                let mut res = parse_font_file(path, &data, collect_infos)?;
                // If metadata stub failed to yield any face or FontInfo for a non-empty font,
                // fall back to full file read for complete fidelity.
                if res.entries.is_empty() || (collect_infos && res.infos.is_empty()) {
                    let full = fs::read(path).ok()?;
                    res = parse_font_file(path, &full, collect_infos)?;
                }
                Some(res)
            })
            .collect();
        #[cfg(target_arch = "wasm32")]
        let parsed: Vec<Option<ParsedFontFile>> = all_files
            .iter()
            .map(|path| {
                let data = read_sfnt_metadata_bytes(path)?;
                let mut res = parse_font_file(path, &data, collect_infos)?;
                if res.entries.is_empty() || (collect_infos && res.infos.is_empty()) {
                    let full = fs::read(path).ok()?;
                    res = parse_font_file(path, &full, collect_infos)?;
                }
                Some(res)
            })
            .collect();

        let mut index = Self::default();
        let mut all_infos = Vec::new();
        for item in parsed.into_iter().flatten() {
            if let Some(first) = item.first_face {
                index
                    .files
                    .entry(item.filename_low)
                    .or_insert(first);
            }
            for (names, variant) in item.entries {
                let key = (variant.face.path.clone(), variant.face.index);
                if let Some(ref m) = variant.metrics {
                    index.meta.entry(key.clone()).or_insert_with(|| m.clone());
                }
                if let Some(ref tf) = variant.typst_family {
                    index.typst_families.entry(key).or_insert_with(|| tf.clone());
                }
                for name in names {
                    index
                        .families
                        .entry(name)
                        .or_default()
                        .push(variant.clone());
                }
            }
            if collect_infos {
                all_infos.extend(item.infos);
            }
        }
        if collect_infos {
            // In Open font sets that lack dedicated Intos faces (e.g. Open 53), register
            // distinct Typst family aliases backed by Carlito / Liberation Sans Narrow / Caladea
            // so downstream table/bullet metric lookups retain the 2500/2048 Aptos line box
            // instead of collapsing to Carlito's 2048/2048 box (double leading).
            // The final boolean restricts Light/Semilight aliases to non-bold faces so `<w:b/>`
            // does not switch to heavy Carlito-Bold where Windows ships no Bold TTF.
            let virtual_aliases: &[(&[&str], &[(&str, &str)], &str, &str, bool)] = &[
                (
                    &["aptos", "intos"],
                    &[
                        ("carlito", "Carlito"),
                        ("liberation sans", "Liberation Sans"),
                        ("dejavu sans", "DejaVu Sans"),
                    ],
                    "carlito opentext",
                    "Carlito OpenText",
                    false,
                ),
                (
                    &["aptos display", "intos display"],
                    &[
                        ("carlito", "Carlito"),
                        ("liberation sans", "Liberation Sans"),
                        ("dejavu sans", "DejaVu Sans"),
                    ],
                    "carlito opendisplay",
                    "Carlito OpenDisplay",
                    false,
                ),
                (
                    &["aptos narrow", "intos narrow"],
                    &[
                        ("liberation sans narrow", "Liberation Sans Narrow"),
                        ("carlito", "Carlito"),
                        ("liberation sans", "Liberation Sans"),
                        ("dejavu sans", "DejaVu Sans"),
                    ],
                    "carlito opennarrow",
                    "Carlito OpenNarrow",
                    false,
                ),
                (
                    &["aptos serif"],
                    &[
                        ("caladea", "Caladea"),
                        ("liberation serif", "Liberation Serif"),
                        ("dejavu serif", "DejaVu Serif"),
                    ],
                    "caladea openserif",
                    "Caladea OpenSerif",
                    false,
                ),
                (
                    &["traditional arabic"],
                    &[
                        ("noto naskh arabic", "Noto Naskh Arabic"),
                        ("amiri", "Amiri"),
                        ("dejavu sans", "DejaVu Sans"),
                        ("noto sans arabic", "Noto Sans Arabic"),
                    ],
                    "dejavu opentradarabic",
                    "DejaVu OpenTradArabic",
                    false,
                ),
                (
                    &["simplified arabic"],
                    &[
                        ("noto naskh arabic", "Noto Naskh Arabic"),
                        ("amiri", "Amiri"),
                        ("dejavu sans", "DejaVu Sans"),
                        ("noto sans arabic", "Noto Sans Arabic"),
                    ],
                    "dejavu opensimparabic",
                    "DejaVu OpenSimpArabic",
                    false,
                ),
                (
                    &["arabic typesetting"],
                    &[
                        ("noto naskh arabic", "Noto Naskh Arabic"),
                        ("amiri", "Amiri"),
                        ("dejavu sans", "DejaVu Sans"),
                        ("noto sans arabic", "Noto Sans Arabic"),
                    ],
                    "dejavu openarabtypeset",
                    "DejaVu OpenArabTypeset",
                    false,
                ),
                (
                    &["sakkal majalla"],
                    &[
                        ("noto naskh arabic", "Noto Naskh Arabic"),
                        ("amiri", "Amiri"),
                        ("dejavu sans", "DejaVu Sans"),
                        ("noto sans arabic", "Noto Sans Arabic"),
                    ],
                    "dejavu opensakkalmajalla",
                    "DejaVu OpenSakkalMajalla",
                    false,
                ),
                (
                    &["segoe ui"],
                    &[
                        ("carlito", "Carlito"),
                        ("liberation sans", "Liberation Sans"),
                        ("dejavu sans", "DejaVu Sans"),
                    ],
                    "carlito opensegoe",
                    "Carlito OpenSegoe",
                    false,
                ),
                (
                    &["segoe ui light", "segoe ui semilight"],
                    &[
                        ("carlito", "Carlito"),
                        ("liberation sans", "Liberation Sans"),
                        ("dejavu sans", "DejaVu Sans"),
                    ],
                    "carlito opensegoeui",
                    "Carlito OpenSegoeUI",
                    true,
                ),
                (
                    &["calibri light"],
                    &[
                        ("carlito", "Carlito"),
                        ("liberation sans", "Liberation Sans"),
                        ("dejavu sans", "DejaVu Sans"),
                    ],
                    "carlito opencalibrilight",
                    "Carlito OpenCalibriLight",
                    true,
                ),
                (
                    &["segoe ui symbol"],
                    &[
                        ("dejavu sans", "DejaVu Sans"),
                        ("liberation sans", "Liberation Sans"),
                    ],
                    "dejavu opensegoesym",
                    "DejaVu OpenSegoeSym",
                    false,
                ),
            ];
            for &(skip_if_present, sources, dst_low, dst_display, non_bold_only) in virtual_aliases {
                if skip_if_present
                    .iter()
                    .any(|fam| index.families.contains_key(*fam))
                {
                    continue;
                }
                let Some(&(src_low, src_display)) = sources
                    .iter()
                    .find(|&&(fam_low, _)| index.families.contains_key(fam_low))
                else {
                    continue;
                };
                if let Some(variants) = index.families.get(src_low).cloned() {
                    let filtered: Vec<_> = if non_bold_only {
                        let non_bold: Vec<_> = variants
                            .iter()
                            .filter(|v| v.weight <= 450)
                            .cloned()
                            .collect();
                        if non_bold.is_empty() {
                            variants
                        } else {
                            non_bold
                        }
                    } else {
                        variants
                    };
                    index.families.insert(dst_low.to_string(), filtered);
                }
                let mut cloned_infos = Vec::new();
                for (path, face_idx, fi) in &all_infos {
                    if fi.family.eq_ignore_ascii_case(src_display) {
                        if non_bold_only && fi.variant.weight.to_number() > 450 {
                            continue;
                        }
                        let mut alias = fi.clone();
                        alias.family = dst_display.to_string();
                        alias.variant.stretch = typst::text::FontStretch::NORMAL;
                        cloned_infos.push((path.clone(), *face_idx, alias));
                    }
                }
                all_infos.extend(cloned_infos);
            }
        }
        (index, all_infos)
    }

    #[cfg(all(test, feature = "embedded-fonts", not(target_arch = "wasm32")))]
    fn add_font(&mut self, path: &Path, data: &[u8]) {
        if let Some(item) = parse_font_file(path, data, false) {
            if let Some(first) = item.first_face {
                self.files.entry(item.filename_low).or_insert(first);
            }
            for (names, variant) in item.entries {
                let key = (variant.face.path.clone(), variant.face.index);
                if let Some(ref m) = variant.metrics {
                    self.meta.entry(key.clone()).or_insert_with(|| m.clone());
                }
                if let Some(ref tf) = variant.typst_family {
                    self.typst_families.entry(key).or_insert_with(|| tf.clone());
                }
                for name in names {
                    self.families
                        .entry(name)
                        .or_default()
                        .push(variant.clone());
                }
            }
        }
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
                    variant.weight.abs_diff(if bold { 700 } else { 400 }),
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
            east_asian: false,
            symbol_only: false,
            typst_family: None,
            metrics: None,
        });
    }
}

#[cfg(all(test, feature = "embedded-fonts", not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn open_type_names_resolve_unrelated_filenames_and_styles() {
        let mut index = FontIndex::default();
        for (font, info) in typst_kit::fonts::embedded() {
            if info.family == "Libertinus Serif" {
                let id = if info.variant.weight.to_number() >= 700 { "b" } else { "r" };
                let posture = if info.variant.style == typst::text::FontStyle::Normal { "n" } else { "i" };
                index.add_font(Path::new(&format!("{id}{posture}.otf")), font.data().as_slice());
            }
        }
        assert_eq!(index.family("libertinus serif", false, false).unwrap().path, Path::new("rn.otf"));
        assert_eq!(index.family("libertinus serif", true, true).unwrap().path, Path::new("bi.otf"));
        assert_eq!(index.has_style("libertinus serif", true, true), Some(true));
        assert!(index.family("rn", false, false).is_none());
    }

    #[test]
    fn sfnt_metadata_stub_matches_full_font_info_and_metrics() {
        let fonts_dir = crate::metrics::fonts_dir();
        if !fonts_dir.is_dir() {
            return;
        }
        let mut checked = 0usize;
        for path in scoped_files(&fonts_dir).into_iter().take(40) {
            let Ok(meta) = fs::metadata(&path) else { continue };
            if meta.len() <= META_STUB_THRESHOLD {
                continue;
            }
            let Ok(full) = fs::read(&path) else { continue };
            let Some(stub) = read_sfnt_metadata_bytes(&path) else { continue };
            let full_count = ttf_parser::fonts_in_collection(&full).unwrap_or(1);
            let stub_count = ttf_parser::fonts_in_collection(&stub).unwrap_or(1);
            assert_eq!(stub_count, full_count, "face count mismatch for {:?}", path);
            for idx in 0..full_count {
                let full_info = FontInfo::new(&full, idx);
                let stub_info = FontInfo::new(&stub, idx);
                assert_eq!(stub_info, full_info, "FontInfo mismatch for {:?}#{idx}", path);
                let full_face = Face::parse(&full, idx).ok();
                let stub_face = Face::parse(&stub, idx).ok();
                if let (Some(ff), Some(sf)) = (full_face, stub_face) {
                    let fm = extract_cached_metrics(&ff).unwrap();
                    let sm = extract_cached_metrics(&sf).unwrap();
                    assert_eq!(sm.word_single_ratio, fm.word_single_ratio);
                    assert_eq!(sm.typst_box_ratio, fm.typst_box_ratio);
                    assert_eq!(sm.supports_cyrillic, fm.supports_cyrillic);
                }
            }
            checked += 1;
            if checked >= 8 {
                break;
            }
        }
        assert!(checked > 0, "expected at least one large font file > 256 KiB");
    }

    #[test]
    fn font_has_glyph_reads_cmap_for_installed_faces() {
        let fonts_dir = crate::metrics::fonts_dir();
        if !fonts_dir.is_dir() {
            return;
        }
        let idx = FontIndex::scan(&[fonts_dir]);
        if idx.family("times new roman", false, false).is_some() {
            assert!(idx.font_has_glyph("times new roman", 'A'));
            assert!(!idx.font_has_glyph("times new roman", '\u{FD5E}'));
        }
        assert!(!idx.font_has_glyph("nonexistent_family_xyz", 'A'));
    }
}
