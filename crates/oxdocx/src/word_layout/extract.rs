//! Direct OOXML (`.docx`) -> [`WordDocIR`] extractor reusing `StyleResolver`,
//! `NumberingEngine`, `strict_ooxml`, `revisions`, `fields`, and `metrics`.

use std::collections::HashMap;
use std::io::{BufReader, Cursor, Read, Seek};
use std::path::Path;

use roxmltree::{Document, Node};
use zip::ZipArchive;

use crate::CompileOptions;
use crate::metrics::{
    EmbeddedFontMetricsGuard, canonical_ms_family, get_font_metrics, normalize_font_name,
};
use crate::numbering::{MarkerAlign, NumberingEngine, clean_bullet};
use crate::styles::{
    BorderDef, PPr, ParaBorder, RPr, StyleResolver, extract_borders, extract_cell_mar,
    shading_fill,
};
use crate::xml_util::{
    A_NS, C_NS, DGM_NS, M_NS, R_NS, V_NS, W_NS, WP_NS, alternate_content_branch, attr_ns, attr_w,
    child_ns, child_w, desc_ns, int_attr, is_ns, is_w, iter_text, onoff, parse_color,
};

const W14_NS: &str = "http://schemas.microsoft.com/office/word/2010/wordml";
const SVG_NS: &str = "http://schemas.microsoft.com/office/drawing/2016/SVG/main";

use super::ir::*;

/// Extracts a typed [`WordDocIR`] from a `.docx` file on disk.
pub fn extract_docx_path_to_ir(docx_path: &Path, opts: &CompileOptions) -> Result<WordDocIR, String> {
    let file = std::fs::File::open(docx_path).map_err(|e| format!("read_docx_failed:{e}"))?;
    extract_docx_reader_to_ir(BufReader::new(file), Some(docx_path), opts)
}

/// Extracts a typed [`WordDocIR`] from in-memory `.docx` bytes.
pub fn extract_docx_bytes_to_ir(bytes: &[u8], opts: &CompileOptions) -> Result<WordDocIR, String> {
    extract_docx_reader_to_ir(Cursor::new(bytes), None, opts)
}

fn extract_docx_reader_to_ir(
    reader: impl Read + Seek,
    source_path: Option<&Path>,
    opts: &CompileOptions,
) -> Result<WordDocIR, String> {
    let (mut parts, warnings) = read_zip_parts(reader)?;

    crate::strict_ooxml::alias_canonical_parts(&mut parts);
    for (name, bytes) in &mut parts {
        if name.len() >= 4 && name.as_bytes()[name.len() - 4..].eq_ignore_ascii_case(b".xml") {
            crate::strict_ooxml::normalize_part(name, bytes);
        }
    }
    alias_document_rels_targets(&mut parts);

    crate::bidi::complex_theme::resolve_cross_slot_themes(&mut parts);
    let margin_comments = crate::revisions::prepare_parts(&mut parts, opts.revisions, opts.comments);
    let _ = crate::fields::prepare_parts(&mut parts, opts.eval_fields, source_path);

    let mut embedded_fonts = crate::embedded_fonts::extract_embedded_fonts(&parts);
    crate::bidi::native_faces::add(&parts, &mut embedded_fonts);
    crate::metrics::stage_doc_font_alternates(&parts, &embedded_fonts);
    let _emb_guard = EmbeddedFontMetricsGuard::enter(&embedded_fonts);

    let styles = StyleResolver::new(&parts);
    let default_body_font = styles.base_rpr().font;
    let numbering = NumberingEngine::new(&parts, &styles);
    let metadata = parse_core_metadata(&parts);
    let font_table_fallbacks = parse_font_table_fallbacks(&parts);
    let mirror_indent_styles = parse_mirror_indent_styles(&parts);
    let settings = WordLayoutSettings {
        compatibility_mode: styles.settings.compatibility_mode,
        auto_hyphenation: styles.settings.auto_hyphenation,
        hyphenation_zone_pt: styles.settings.hyphenation_zone_pt,
        default_tab_stop_pt: styles.settings.default_tab_stop_pt,
        dont_use_html_autospacing: styles.settings.dont_use_html_autospacing,
        even_and_odd_headers: styles.settings.even_and_odd_headers,
        mirror_margins: styles.settings.mirror_margins,
        no_column_balance: parse_no_column_balance(&parts),
        use_fe_layout: styles.settings.use_fe_layout,
        adjust_line_height_in_table: styles.settings.adjust_line_height_in_table,
        do_not_flip_mirror_indents: parse_do_not_flip_mirror_indents(&parts),
        compress_cjk_punctuation: styles.settings.compress_cjk_punctuation,
        theme_east_asia_is_ja: styles
            .settings
            .theme_east_asia_language
            .as_deref()
            .and_then(|tag| tag.split(['-', '_']).next())
            .is_some_and(|lang| lang.eq_ignore_ascii_case("ja")),
    };

    let kashida_styles = crate::bidi::kashida::KashidaStyles::read(
        parts.get("word/styles.xml").map(Vec::as_slice),
    );
    let mut ctx = ExtractCtx {
        parts: &parts,
        styles: &styles,
        numbering,
        kashida_styles,
        mirror_indent_styles,
        rels_cache: HashMap::new(),
        images: Vec::new(),
        image_by_path: HashMap::new(),
        footnote_seq: 0,
        footnote_num_fmt: "decimal".to_string(),
        footnote_marks: HashMap::new(),
        active_footnote_mark: None,
        endnote_marks: HashMap::new(),
        active_endnote_mark: None,
        current_page_w_pt: 612.0,
        current_page_h_pt: 792.0,
        current_mar_top_pt: 56.7,
        current_mar_bottom_pt: 56.7,
        current_doc_grid_line_pitch_pt: None,
        current_doc_grid_char_delta_pt: 0.0,
        current_doc_grid_char_pitch_pt: None,
        dark_bg_auto_white: false,
        relative_ref_values: HashMap::new(),
        endnote_cont_sep_pt: None,
        in_endnote_body: false,
        margin_comments_enabled: margin_comments.enabled(),
        default_template_kerning: !parts.contains_key("word/settings.xml")
            && styles_has_doc_defaults_without_rpr_default(&parts),
    };

    let raw_doc = parts
        .get("word/document.xml")
        .ok_or_else(|| "word/document.xml missing in DOCX".to_string())?;
    let doc_xml = std::str::from_utf8(raw_doc).map_err(|e| format!("document_xml_utf8:{e}"))?;
    let doc = Document::parse(doc_xml).map_err(|e| format!("document_xml_parse:{e}"))?;
    let root = doc.root_element();
    let paper_fill = parse_paper_background(root, &styles.theme.colors);
    let body = child_w(root, "body").ok_or_else(|| "w:body missing in word/document.xml".to_string())?;
    ctx.relative_ref_values = ctx.resolve_relative_ref_values(body);

    let sections = ctx.extract_sections(body)?;
    let default_cw = sections
        .first()
        .map_or(468.0, |s| (s.page_width_pt - s.margins.left_pt - s.margins.right_pt).max(72.0));
    let (
        footnotes,
        footnote_sep_height_pt,
        footnote_sep_rule_offset_pt,
        footnote_sep_bidi,
        footnote_sep_indent_pt,
        footnote_cont_notice_reserve_pt,
    ) = ctx.extract_footnotes_part(default_cw);

    drop(_emb_guard);
    Ok(WordDocIR {
        metadata,
        settings,
        paper_fill,
        embedded_fonts,
        font_table_fallbacks,
        images: ctx.images,
        footnotes,
        footnote_marks: ctx.footnote_marks,
        footnote_sep_height_pt,
        footnote_sep_rule_offset_pt,
        footnote_sep_bidi,
        footnote_sep_indent_pt,
        footnote_cont_notice_reserve_pt,
        endnote_cont_sep_pt: ctx.endnote_cont_sep_pt,
        margin_comments,
        default_body_font,
        sections,
        warnings,
    })
}

fn read_zip_parts(reader: impl Read + Seek) -> Result<(HashMap<String, Vec<u8>>, Vec<String>), String> {
    let mut parts = HashMap::new();
    let mut warnings = Vec::new();
    let mut zf = ZipArchive::new(reader).map_err(|e| format!("zip_open_failed:{e}"))?;
    for i in 0..zf.len() {
        let mut file = zf.by_index(i).map_err(|e| format!("zip_entry:{e}"))?;
        if file.is_dir() {
            continue;
        }
        let name = file.name().map_err(|e| format!("zip_name:{e}"))?.into_owned();
        let mut buf = Vec::new();
        if let Err(error) = file.read_to_end(&mut buf) {
            if error.kind() != std::io::ErrorKind::InvalidData
                || error.to_string() != "Invalid checksum"
                || !matches!(
                    file.compression(),
                    zip::CompressionMethod::Stored | zip::CompressionMethod::Deflated
                )
            {
                return Err(format!("zip_read:{error}"));
            }
            let size = file.size();
            drop(file);
            let mut recovered = zf
                .by_index_with_options(i, zip::ZipReadOptions::new().ignore_crc32(true))
                .map_err(|e| format!("zip_entry:{e}"))?;
            buf.clear();
            recovered.read_to_end(&mut buf).map_err(|e| format!("zip_read:{e}"))?;
            if buf.len() as u64 != size {
                return Err(format!("zip_read:{name}: uncompressed size mismatch"));
            }
            warnings.push(format!("zip_crc_mismatch:{name}"));
        }
        if (name.ends_with(".xml") || name.ends_with(".rels")) && buf.starts_with(&[0xEF, 0xBB, 0xBF]) {
            buf.drain(..3);
        }
        if name.len() >= 5 && name.as_bytes()[name.len() - 5..].eq_ignore_ascii_case(b".rels") {
            crate::strict_ooxml::normalize_part(&name, &mut buf);
        }
        parts.insert(name, buf);
    }
    Ok((parts, warnings))
}

fn resolve_zip_target(base_part: &str, target: &str) -> String {
    let clean = target.trim().replace('\\', "/");
    if let Some(abs) = clean.strip_prefix('/') {
        return normalize_rel_segments(abs);
    }
    let base_dir = base_part.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let joined = if base_dir.is_empty() {
        clean
    } else {
        format!("{base_dir}/{clean}")
    };
    normalize_rel_segments(&joined)
}

fn normalize_rel_segments(path: &str) -> String {
    let mut stack: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            other => stack.push(other),
        }
    }
    stack.join("/")
}

fn rels_path_for(part_path: &str) -> String {
    match part_path.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{part_path}.rels"),
    }
}

fn alias_document_rels_targets(parts: &mut HashMap<String, Vec<u8>>) {
    let Some(rels_raw) = parts.get("word/_rels/document.xml.rels").cloned() else {
        return;
    };
    let Ok(rels_txt) = std::str::from_utf8(&rels_raw) else {
        return;
    };
    let Ok(rels_doc) = Document::parse(rels_txt.trim_start_matches('\u{FEFF}')) else {
        return;
    };
    for rel in rels_doc
        .root_element()
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "Relationship")
    {
        let (Some(rtype), Some(target)) = (rel.attribute("Type"), rel.attribute("Target")) else {
            continue;
        };
        if rel
            .attribute("TargetMode")
            .is_some_and(|m| m.eq_ignore_ascii_case("external"))
        {
            continue;
        }
        let is_ooxml_rel = rtype
            .starts_with("http://schemas.openxmlformats.org/officeDocument/2006/relationships/")
            || rtype.starts_with("http://purl.oclc.org/ooxml/officeDocument/relationships/");
        if !is_ooxml_rel {
            continue;
        }
        let canonical = match rtype.rsplit('/').next().unwrap_or("") {
            "styles" => Some("word/styles.xml"),
            "settings" => Some("word/settings.xml"),
            "fontTable" => Some("word/fontTable.xml"),
            "numbering" => Some("word/numbering.xml"),
            "footnotes" => Some("word/footnotes.xml"),
            "endnotes" => Some("word/endnotes.xml"),
            "theme" => Some("word/theme/theme1.xml"),
            _ => None,
        };
        if let Some(canon) = canonical {
            if !parts.contains_key(canon) {
                let resolved = resolve_zip_target("word/document.xml", target);
                if let Some(bytes) = parts.get(&resolved).cloned() {
                    parts.insert(canon.to_string(), bytes);
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
struct RelEntry {
    target: String,
    external: bool,
}

fn parse_part_rels(parts: &HashMap<String, Vec<u8>>, part_path: &str) -> HashMap<String, RelEntry> {
    let mut map = HashMap::new();
    let rpath = rels_path_for(part_path);
    let Some(raw) = parts.get(&rpath) else {
        return map;
    };
    let Ok(txt) = std::str::from_utf8(raw) else {
        return map;
    };
    let Ok(doc) = Document::parse(txt.trim_start_matches('\u{FEFF}')) else {
        return map;
    };
    for rel in doc
        .root_element()
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "Relationship")
    {
        let (Some(id), Some(target)) = (rel.attribute("Id"), rel.attribute("Target")) else {
            continue;
        };
        let external = rel
            .attribute("TargetMode")
            .is_some_and(|m| m.eq_ignore_ascii_case("external"));
        let resolved = if external {
            target.trim().to_string()
        } else {
            let decoded = crate::strict_ooxml::decode_part_path(target)
                .unwrap_or_else(|| target.to_string());
            resolve_zip_target(part_path, &decoded)
        };
        map.insert(id.to_string(), RelEntry { target: resolved, external });
    }
    map
}

fn parse_paper_background(doc_root: Node, theme_colors: &HashMap<String, String>) -> Option<RgbColor> {
    let bg = child_w(doc_root, "background")?;
    let hex = shading_fill(bg, theme_colors)
        .or_else(|| parse_color(attr_w(bg, "color"), Some(theme_colors)))?;
    RgbColor::parse_hex(&hex).filter(|&c| c != RgbColor::WHITE)
}

fn parse_no_column_balance(parts: &HashMap<String, Vec<u8>>) -> bool {
    let Some(raw) = parts.get("word/settings.xml") else {
        return false;
    };
    let Ok(txt) = std::str::from_utf8(raw) else {
        return false;
    };
    let Ok(doc) = Document::parse(txt.trim_start_matches('\u{FEFF}')) else {
        return false;
    };
    let root = doc.root_element();
    for node in root.descendants().filter(|n| n.is_element()) {
        if is_w(node, "noColumnBalance") || is_w(node, "notBalanced") {
            if onoff(Some(node), true) {
                return true;
            }
        }
    }
    false
}

fn parse_do_not_flip_mirror_indents(parts: &HashMap<String, Vec<u8>>) -> bool {
    let Some(raw) = parts.get("word/settings.xml") else {
        return false;
    };
    let Ok(txt) = std::str::from_utf8(raw) else {
        return false;
    };
    let Ok(doc) = Document::parse(txt.trim_start_matches('\u{FEFF}')) else {
        return false;
    };
    doc.root_element().descendants().any(|n| {
        is_w(n, "compatSetting")
            && attr_w(n, "name") == Some("doNotFlipMirrorIndents")
            && attr_w(n, "val").is_some_and(|v| v != "0" && !v.eq_ignore_ascii_case("false"))
    })
}

fn parse_mirror_indent_styles(parts: &HashMap<String, Vec<u8>>) -> HashMap<String, bool> {
    let mut out = HashMap::new();
    let Some(raw) = parts.get("word/styles.xml") else {
        return out;
    };
    let Ok(txt) = std::str::from_utf8(raw) else {
        return out;
    };
    let Ok(doc) = Document::parse(txt.trim_start_matches('\u{FEFF}')) else {
        return out;
    };
    for st in doc.root_element().children().filter(|n| is_w(*n, "style")) {
        if let Some(sid) = attr_w(st, "styleId")
            && let Some(ppr) = child_w(st, "pPr")
            && let Some(mi) = child_w(ppr, "mirrorIndents")
        {
            out.insert(sid.to_string(), onoff(Some(mi), true));
        }
    }
    out
}

fn parse_font_table_fallbacks(
    parts: &HashMap<String, Vec<u8>>,
) -> Vec<(String, Option<String>, Option<String>)> {
    let mut out = Vec::new();
    let Some(raw) = parts.get("word/fontTable.xml") else {
        return out;
    };
    let Ok(txt) = std::str::from_utf8(raw) else {
        return out;
    };
    let Ok(doc) = Document::parse(txt.trim_start_matches('\u{FEFF}')) else {
        return out;
    };
    for font in doc.root_element().children().filter(|n| is_w(*n, "font")) {
        let Some(name) = attr_w(font, "name").map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let alt_name = child_w(font, "altName")
            .and_then(|n| attr_w(n, "val"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let family_kind = child_w(font, "family")
            .and_then(|n| attr_w(n, "val"))
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "auto");
        if alt_name.is_some() || family_kind.is_some() {
            out.push((name.to_lowercase(), alt_name, family_kind));
        }
    }
    out
}

fn parse_core_metadata(parts: &HashMap<String, Vec<u8>>) -> DocCoreMeta {
    let mut meta = DocCoreMeta::default();
    if let Some(ts_override) = std::env::var("DIRECTCORE_PDF_TIMESTAMP")
        .ok()
        .and_then(|s| parse_w3cdtf(&s))
    {
        meta.timestamp = Some(ts_override);
    }
    let Some(raw) = parts.get("docProps/core.xml") else {
        if meta.timestamp.is_none() {
            meta.timestamp = current_utc_doc_timestamp();
        }
        return meta;
    };
    let Ok(txt) = std::str::from_utf8(raw) else {
        return meta;
    };
    let Ok(doc) = Document::parse(txt.trim_start_matches('\u{FEFF}')) else {
        return meta;
    };
    let mut created_ts = None;
    let mut modified_ts = None;
    for el in doc.root_element().children().filter(|n| n.is_element()) {
        let val = el.text().unwrap_or("").trim();
        if val.is_empty() {
            continue;
        }
        match el.tag_name().name() {
            "title" => meta.title = Some(val.to_string()),
            "subject" | "description" => {
                if meta.subject.is_none() || el.tag_name().name() == "subject" {
                    meta.subject = Some(val.to_string());
                }
            }
            "creator" => {
                for part in val.split(';').map(str::trim).filter(|s| !s.is_empty()) {
                    meta.authors.push(part.to_string());
                }
            }
            "keywords" => {
                for kw in val.split([',', ';']).map(str::trim).filter(|s| !s.is_empty()) {
                    meta.keywords.push(kw.to_string());
                }
            }
            "language" => meta.language = Some(val.to_string()),
            "created" => created_ts = parse_w3cdtf(val),
            "modified" => modified_ts = parse_w3cdtf(val),
            _ => {}
        }
    }
    if meta.timestamp.is_none() {
        meta.timestamp = modified_ts.or(created_ts).or_else(current_utc_doc_timestamp);
    }
    meta
}

fn current_utc_doc_timestamp() -> Option<DocTimestamp> {
    let now = time::OffsetDateTime::now_utc();
    let year = u16::try_from(now.year()).ok()?;
    Some(DocTimestamp {
        year,
        month: now.month() as u8,
        day: now.day(),
        hour: now.hour(),
        minute: now.minute(),
        second: now.second(),
        offset_minutes: 0,
    })
}

fn parse_w3cdtf(raw: &str) -> Option<DocTimestamp> {
    let s = raw.trim();
    if let Ok(odt) = time::OffsetDateTime::parse(s, &time::format_description::well_known::Rfc3339) {
        return Some(DocTimestamp {
            year: u16::try_from(odt.year()).ok()?,
            month: odt.month() as u8,
            day: odt.day(),
            hour: odt.hour(),
            minute: odt.minute(),
            second: odt.second(),
            offset_minutes: i16::try_from(odt.offset().whole_seconds() / 60).unwrap_or(0),
        });
    }
    if s.len() >= 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-' {
        let year: u16 = s.get(0..4)?.parse().ok()?;
        let month: u8 = s.get(5..7)?.parse().ok()?;
        let day: u8 = s.get(8..10)?.parse().ok()?;
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        return Some(DocTimestamp {
            year,
            month,
            day,
            hour: 0,
            minute: 0,
            second: 0,
            offset_minutes: 0,
        });
    }
    None
}

struct RawSectRefs {
    width_pt: f64,
    height_pt: f64,
    margins: PageMargins,
    break_kind: SectionBreakKind,
    title_pg: bool,
    page_num_start: Option<i64>,
    page_num_format: String,
    cols_num: usize,
    cols_space_pt: f64,
    cols_sep: bool,
    cols_equal_width: bool,
    col_widths_pt: Vec<(f64, f64)>,
    doc_grid_line_pitch_pt: Option<f64>,
    doc_grid_char_delta_pt: Option<f64>,
    doc_grid_char_pitch_pt: Option<f64>,
    line_num_raw: Option<(u32, u32, Option<f64>, LineNumberRestart)>,
    headers: HashMap<String, String>,
    footers: HashMap<String, String>,
}

struct ExtractCtx<'a> {
    parts: &'a HashMap<String, Vec<u8>>,
    styles: &'a StyleResolver,
    numbering: NumberingEngine,
    kashida_styles: crate::bidi::kashida::KashidaStyles,
    mirror_indent_styles: HashMap<String, bool>,
    rels_cache: HashMap<String, HashMap<String, RelEntry>>,
    images: Vec<ImageAsset>,
    image_by_path: HashMap<String, usize>,
    footnote_seq: usize,
    footnote_num_fmt: String,
    footnote_marks: HashMap<i64, String>,
    active_footnote_mark: Option<String>,
    endnote_marks: HashMap<i64, String>,
    active_endnote_mark: Option<String>,
    current_page_w_pt: f64,
    current_page_h_pt: f64,
    current_mar_top_pt: f64,
    current_mar_bottom_pt: f64,
    current_doc_grid_line_pitch_pt: Option<f64>,
    current_doc_grid_char_delta_pt: f64,
    current_doc_grid_char_pitch_pt: Option<f64>,
    dark_bg_auto_white: bool,
    relative_ref_values: HashMap<roxmltree::NodeId, String>,
    endnote_cont_sep_pt: Option<(f64, bool)>,
    in_endnote_body: bool,
    margin_comments_enabled: bool,
    default_template_kerning: bool,
}

/// Returns `true` when `word/styles.xml` defines `<w:docDefaults>` without `<w:rPrDefault>`.
/// When such a package also omits `word/settings.xml`, Word inherits default font kerning from
/// the normal document template rather than leaving kerning disabled.
fn styles_has_doc_defaults_without_rpr_default(parts: &HashMap<String, Vec<u8>>) -> bool {
    let Some(raw) = parts.get("word/styles.xml") else {
        return false;
    };
    let Ok(txt) = std::str::from_utf8(raw) else {
        return false;
    };
    let Ok(doc) = Document::parse(txt.trim_start_matches('\u{FEFF}')) else {
        return false;
    };
    child_w(doc.root_element(), "docDefaults")
        .is_some_and(|dd| child_w(dd, "rPrDefault").is_none())
}

struct RelativeRefCandidate {
    text_nodes: Vec<roxmltree::NodeId>,
    bookmark: String,
    plain_numeric_r: bool,
}

/// ECMA-376 §17.16.5.51 (`REF` with `\r`, `\w`, or `\n`): collect unlocked
/// paragraph-number cross-references so plain decimal `\r` targets can track
/// active numbering and unnumbered targets resolve to `"0"` as in Word.
fn relative_decimal_refs(paragraph: Node) -> Vec<RelativeRefCandidate> {
    fn field_type<'a>(node: Node<'a, '_>) -> Option<&'a str> {
        if is_w(node, "fldChar") {
            attr_w(node, "fldCharType")
        } else {
            None
        }
    }
    fn collect_parts<'a>(container: Node<'a, 'a>, out: &mut Vec<Node<'a, 'a>>) {
        for child in container.children().filter(Node::is_element) {
            if is_w(child, "r") {
                for item in child
                    .children()
                    .filter(|n| n.is_element() && !is_w(*n, "rPr"))
                {
                    out.push(item);
                }
            } else if is_w(child, "ins")
                || is_w(child, "hyperlink")
                || is_w(child, "smartTag")
                || is_w(child, "sdt")
                || is_w(child, "sdtContent")
            {
                collect_parts(child, out);
            }
        }
    }
    let mut parts = Vec::new();
    collect_parts(paragraph, &mut parts);
    let mut depth = 0usize;
    let mut references = Vec::new();
    for (index, &node) in parts.iter().enumerate() {
        match field_type(node) {
            Some("begin") => depth += 1,
            Some("end") => depth = depth.saturating_sub(1),
            _ => continue,
        }
        if depth != 1
            || field_type(node) != Some("begin")
            || matches!(attr_w(node, "fldLock"), Some("1" | "true" | "on"))
        {
            continue;
        }
        let mut instruction = String::new();
        let mut text_nodes: Vec<Node> = Vec::new();
        let mut phase = 0u8;
        let mut nested = 0usize;
        let mut closed = false;
        let mut clean = true;
        for &part in &parts[index + 1..] {
            match field_type(part) {
                Some("begin") => {
                    nested += 1;
                    clean = false;
                }
                Some("end") => {
                    if nested == 0 {
                        closed = true;
                        break;
                    }
                    nested -= 1;
                }
                Some("separate") if nested == 0 && phase == 0 => {
                    phase = 1;
                }
                _ if nested == 0 => {
                    if phase == 0 && is_w(part, "instrText") {
                        if let Some(t) = part.text() {
                            instruction.push_str(t);
                        }
                    } else if phase == 1 && is_w(part, "t") {
                        text_nodes.push(part);
                    }
                }
                _ => {}
            }
        }
        if !closed || !clean || phase != 1 || text_nodes.is_empty() {
            continue;
        }
        let mut arguments = instruction.split_whitespace();
        if !arguments
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("REF"))
        {
            continue;
        }
        let Some(bookmark) = arguments
            .next()
            .map(|name| name.trim_matches('"'))
            .filter(|name| !name.is_empty() && !name.starts_with('\\'))
        else {
            continue;
        };
        let mut has_r = false;
        let mut has_num_switch = false;
        let supported = loop {
            match arguments.next().map(str::to_ascii_lowercase).as_deref() {
                Some(r"\r") => {
                    has_r = true;
                    has_num_switch = true;
                }
                Some(r"\w" | r"\n") => {
                    has_num_switch = true;
                }
                Some(r"\h") => {}
                Some(r"\*")
                    if arguments
                        .next()
                        .is_some_and(|s| s.eq_ignore_ascii_case("MERGEFORMAT")) => {}
                None => break true,
                _ => break false,
            }
        };
        if has_num_switch && supported {
            let plain_numeric_r = has_r
                && text_nodes.len() == 1
                && text_nodes[0]
                    .text()
                    .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
            references.push(RelativeRefCandidate {
                text_nodes: text_nodes.into_iter().map(|n| n.id()).collect(),
                bookmark: bookmark.to_ascii_lowercase(),
                plain_numeric_r,
            });
        }
    }
    references
}

impl<'a> ExtractCtx<'a> {
    fn resolve_relative_ref_values(&self, body: Node) -> HashMap<roxmltree::NodeId, String> {
        let main_story = |node: Node| {
            crate::xml_util::in_selected_alternate_content(node)
                && !node.ancestors().any(|ancestor| {
                    is_w(ancestor, "txbxContent")
                        || is_w(ancestor, "del")
                        || is_w(ancestor, "moveFrom")
                })
        };
        let mut visited = std::collections::HashSet::new();
        let candidates = body
            .descendants()
            .filter(|node| is_w(*node, "instrText"))
            .filter_map(|node| node.ancestors().find(|anc| is_w(*anc, "p")))
            .filter(|paragraph| visited.insert(paragraph.id()) && main_story(*paragraph))
            .flat_map(relative_decimal_refs)
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return HashMap::new();
        }
        let targets = candidates
            .iter()
            .map(|c| c.bookmark.as_str())
            .collect::<std::collections::HashSet<_>>();

        let mut numbering = NumberingEngine::new(self.parts, self.styles);
        let mut labels: HashMap<String, Option<String>> = HashMap::new();
        let mut unnumbered = std::collections::HashSet::new();
        for paragraph in body
            .descendants()
            .filter(|node| is_w(*node, "p") && main_story(*node))
        {
            let table_style = paragraph
                .ancestors()
                .find(|node| is_w(*node, "tbl"))
                .and_then(|table| child_w(table, "tblPr"))
                .and_then(|props| child_w(props, "tblStyle"))
                .and_then(|style| attr_w(style, "val"));
            let mut props = self.styles.resolve_paragraph(paragraph, table_style, None);
            props.num_ilvl = numbering.paragraph_level(&props, child_w(paragraph, "pPr"), self.styles);
            let label = numbering.next_label(&props);
            if paragraph.parent() != Some(body) {
                continue;
            }
            for bookmark in paragraph.descendants().filter(|node| {
                is_w(*node, "bookmarkStart")
                    && !node
                        .ancestors()
                        .take_while(|anc| *anc != paragraph)
                        .any(|anc| is_w(anc, "txbxContent") || is_w(anc, "del") || is_w(anc, "moveFrom"))
            }) {
                if let Some(name) = attr_w(bookmark, "name").map(str::to_ascii_lowercase) {
                    if targets.contains(name.as_str()) {
                        if let Some(ref lbl) = label {
                            let plain_dec = (lbl.is_decimal
                                && !lbl.text.is_empty()
                                && lbl.text.bytes().all(|b| b.is_ascii_digit()))
                            .then(|| lbl.text.clone());
                            labels.entry(name).or_insert(plain_dec);
                        } else {
                            unnumbered.insert(name);
                        }
                    }
                }
            }
        }
        let mut resolved = HashMap::new();
        for cand in candidates {
            if cand.plain_numeric_r {
                if let Some(Some(number)) = labels.get(&cand.bookmark) {
                    resolved.insert(cand.text_nodes[0], number.clone());
                    continue;
                }
            }
            if !labels.contains_key(&cand.bookmark) && unnumbered.contains(&cand.bookmark) {
                resolved.insert(cand.text_nodes[0], "0".to_string());
                for &extra in &cand.text_nodes[1..] {
                    resolved.insert(extra, String::new());
                }
            }
        }
        resolved
    }
    fn rels_for(&mut self, part_path: &str) -> HashMap<String, RelEntry> {
        if let Some(hit) = self.rels_cache.get(part_path) {
            return hit.clone();
        }
        let parsed = parse_part_rels(self.parts, part_path);
        self.rels_cache.insert(part_path.to_string(), parsed.clone());
        parsed
    }

    fn intern_image(&mut self, zip_path: &str) -> Option<usize> {
        if let Some(&id) = self.image_by_path.get(zip_path) {
            return Some(id);
        }
        let raw = self.parts.get(zip_path).or_else(|| {
            let low = zip_path.to_ascii_lowercase();
            self.parts
                .iter()
                .find(|(k, _)| k.to_ascii_lowercase() == low)
                .map(|(_, v)| v)
        })?;
        let ext = zip_path
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();

        let (bytes, mime_ext) = if ext == "emf" {
            if let Some(svg) = crate::wmf::emf_to_svg(raw) {
                (svg, "svg".to_string())
            } else if let Some(png) = crate::wmf::wmf_emf_to_png(raw) {
                (png, "png".to_string())
            } else {
                return None;
            }
        } else if ext == "wmf" {
            if let Some(svg) = crate::wmf::wmf_to_svg(raw) {
                (svg, "svg".to_string())
            } else if let Some(png) = crate::wmf::wmf_emf_to_png(raw) {
                (png, "png".to_string())
            } else {
                return None;
            }
        } else {
            (raw.clone(), ext)
        };

        let id = self.images.len();
        self.images.push(ImageAsset { bytes, mime_ext });
        self.image_by_path.insert(zip_path.to_string(), id);
        Some(id)
    }

    fn intern_image_with_tone(
        &mut self,
        zip_path: &str,
        gain: f64,
        blacklevel: f64,
        grayscale: bool,
    ) -> Option<usize> {
        let needs_tone = (gain - 1.0).abs() > 1e-4 || blacklevel.abs() > 1e-4 || grayscale;
        if !needs_tone {
            return self.intern_image(zip_path);
        }
        let cache_key = format!(
            "{zip_path}#g{:.4}_b{:.4}_gs{}",
            gain,
            blacklevel,
            u8::from(grayscale)
        );
        if let Some(&id) = self.image_by_path.get(&cache_key) {
            return Some(id);
        }
        let base_id = self.intern_image(zip_path)?;
        let base_asset = self.images.get(base_id)?.clone();
        if base_asset.mime_ext == "svg" {
            return Some(base_id);
        }
        if let Some(png_bytes) = apply_image_tone_transform(&base_asset.bytes, gain, blacklevel, grayscale) {
            let id = self.images.len();
            self.images.push(ImageAsset {
                bytes: png_bytes,
                mime_ext: "png".to_string(),
            });
            self.image_by_path.insert(cache_key, id);
            Some(id)
        } else {
            Some(base_id)
        }
    }

    fn intern_svg_bytes(&mut self, svg_bytes: Vec<u8>) -> usize {
        let id = self.images.len();
        self.images.push(ImageAsset {
            bytes: svg_bytes,
            mime_ext: "svg".to_string(),
        });
        id
    }

    fn extract_sections(&mut self, body: Node) -> Result<Vec<SectionIR>, String> {
        let mut flat_nodes = Vec::new();
        collect_story_elements(body, &mut flat_nodes);

        let body_sect_pr = body.children().rev().find(|c| is_w(*c, "sectPr"));
        let mut sect_prs: Vec<Option<Node>> = Vec::new();
        for &node in &flat_nodes {
            if is_w(node, "p") {
                if let Some(sp) = ppr_child_last(node, "sectPr") {
                    sect_prs.push(Some(sp));
                }
            }
        }
        sect_prs.push(body_sect_pr);

        let mut raw_groups: Vec<(Vec<Node>, Option<Node>)> = Vec::new();
        let mut raw_carrier_after: Vec<f64> = Vec::new();
        let mut current_blocks: Vec<Node> = Vec::new();

        for node in flat_nodes {
            if is_w(node, "p") {
                if let Some(sp) = ppr_child_last(node, "sectPr") {
                    // Keep paragraph content before the section break unless it is a pure empty carrier.
                    let prev_was_table = current_blocks.last().is_some_and(|n| is_w(*n, "tbl"));
                    let is_continuous_sp = child_w(sp, "type")
                        .and_then(|t| attr_w(t, "val"))
                        .is_some_and(|v| v.eq_ignore_ascii_case("continuous"));
                    let next_sp_opt = sect_prs.get(raw_groups.len() + 1).copied().flatten();
                    let next_is_continuous = next_sp_opt.is_some_and(|nsp| {
                        child_w(nsp, "type")
                            .and_then(|t| attr_w(t, "val"))
                            .is_some_and(|v| v.eq_ignore_ascii_case("continuous"))
                    });
                    let next_is_continuous_multicol = next_is_continuous
                        && next_sp_opt.is_some_and(|nsp| {
                            child_w(nsp, "cols")
                                .and_then(|c| int_attr(Some(c), "num"))
                                .is_some_and(|n| n > 1)
                        });
                    let prev_sp_opt = raw_groups.last().and_then(|(_, prev_sp)| *prev_sp);
                    let prev_group_was_continuous = prev_sp_opt
                        .and_then(|prev_sp| child_w(prev_sp, "type"))
                        .and_then(|t| attr_w(t, "val"))
                        .is_some_and(|v| v.eq_ignore_ascii_case("continuous"));
                    let prev_group_multi_col = prev_sp_opt
                        .and_then(|prev_sp| child_w(prev_sp, "cols"))
                        .and_then(|c| int_attr(Some(c), "num"))
                        .is_some_and(|n| n > 1);
                    let has_run_after_table = prev_was_table
                        && (((is_continuous_sp || next_is_continuous)
                            && (node.children().any(|c| is_w(c, "r"))
                                || ppr_child_last(node, "rPr").is_some()))
                            || next_is_continuous_multicol);
                    let consecutive_empty_continuous = prev_group_was_continuous
                        && is_continuous_sp
                        && current_blocks.is_empty()
                        && (prev_group_multi_col || ppr_child_last(node, "pStyle").is_some());
                    let kept = current_blocks.is_empty()
                        || paragraph_has_content_or_break(node)
                        || has_run_after_table
                        || consecutive_empty_continuous;
                    let carrier_after_pt = if kept {
                        current_blocks.push(node);
                        0.0
                    } else {
                        self.styles
                            .resolve_paragraph(node, None, None)
                            .space_after_pt
                            .max(0.0)
                    };
                    raw_groups.push((std::mem::take(&mut current_blocks), Some(sp)));
                    raw_carrier_after.push(carrier_after_pt);
                    continue;
                }
            }
            current_blocks.push(node);
        }
        raw_groups.push((current_blocks, body_sect_pr));
        raw_carrier_after.push(0.0);

        let doc_rels = self.rels_for("word/document.xml");
        let section_endnote_ids = self.plan_section_endnotes(&raw_groups);
        #[derive(Default)]
        struct FootnotePrCfg {
            fmt: Option<String>,
            start: Option<usize>,
            restart: Option<String>,
        }
        fn read_footnote_pr_cfg(parent: Option<Node>) -> FootnotePrCfg {
            let props = parent.and_then(|n| child_w(n, "footnotePr"));
            FootnotePrCfg {
                fmt: props
                    .and_then(|p| child_w(p, "numFmt"))
                    .and_then(|n| attr_w(n, "val"))
                    .map(str::to_string),
                start: props
                    .and_then(|p| child_w(p, "numStart"))
                    .and_then(|n| int_attr(Some(n), "val"))
                    .and_then(|v| usize::try_from(v).ok()),
                restart: props
                    .and_then(|p| child_w(p, "numRestart"))
                    .and_then(|n| attr_w(n, "val"))
                    .map(str::to_string),
            }
        }
        let fn_defaults = self
            .parts
            .get("word/settings.xml")
            .and_then(|b| std::str::from_utf8(b).ok())
            .and_then(|s| Document::parse(s.trim_start_matches('\u{FEFF}')).ok())
            .map(|d| read_footnote_pr_cfg(Some(d.root_element())))
            .unwrap_or_default();
        let mut prev_refs: Option<RawSectRefs> = None;
        let mut sections = Vec::with_capacity(raw_groups.len());

        let normal_sz_pt = self.styles.normal_font_size_pt();
        for (sec_i, (nodes, sp_opt)) in raw_groups.into_iter().enumerate() {
            let sec_fn = read_footnote_pr_cfg(sp_opt);
            self.footnote_num_fmt = sec_fn
                .fmt
                .as_deref()
                .or(fn_defaults.fmt.as_deref())
                .unwrap_or("decimal")
                .to_string();
            let fn_restart = sec_fn.restart.as_deref().or(fn_defaults.restart.as_deref());
            let fn_start = sec_fn.start.or(fn_defaults.start).unwrap_or(1);
            let footnote_restart_each_page = fn_restart == Some("eachPage");
            if sec_i == 0 || fn_restart == Some("eachSect") {
                self.footnote_seq = fn_start.saturating_sub(1);
            }
            let refs = parse_raw_sect_pr(sp_opt, prev_refs.as_ref(), &doc_rels, normal_sz_pt);
            let defines_own_first_hf = prev_refs.as_ref().is_none_or(|prev| {
                refs.headers.get("first") != prev.headers.get("first")
                    || refs.footers.get("first") != prev.footers.get("first")
            });
            self.current_page_w_pt = refs.width_pt;
            self.current_page_h_pt = refs.height_pt;
            self.current_mar_top_pt = refs.margins.top_pt;
            self.current_mar_bottom_pt = refs.margins.bottom_pt;
            self.current_doc_grid_line_pitch_pt = refs.doc_grid_line_pitch_pt;
            self.current_doc_grid_char_delta_pt = refs.doc_grid_char_delta_pt.unwrap_or(0.0);
            self.current_doc_grid_char_pitch_pt = refs.doc_grid_char_pitch_pt;
            let content_w = (refs.width_pt - refs.margins.left_pt - refs.margins.right_pt).max(72.0);

            let mut blocks = Vec::with_capacity(nodes.len());
            for n in nodes {
                if is_w(n, "p") {
                    blocks.push(BlockIR::Paragraph(self.extract_paragraph(
                        n,
                        "word/document.xml",
                        false,
                        None,
                        None,
                        content_w,
                    )));
                } else if is_w(n, "tbl") {
                    blocks.push(BlockIR::Table(self.extract_table(
                        n,
                        "word/document.xml",
                        false,
                        content_w,
                    )));
                }
            }
            if let Some(eids) = section_endnote_ids.get(sec_i) {
                if !eids.is_empty() {
                    self.append_section_endnotes(eids, content_w, &mut blocks);
                }
            }

            let headers_footers = HeaderFooterSet {
                default_header: refs
                    .headers
                    .get("default")
                    .and_then(|p| self.extract_hf_story(p, content_w, refs.height_pt, refs.margins.left_pt)),
                first_header: refs
                    .headers
                    .get("first")
                    .and_then(|p| self.extract_hf_story(p, content_w, refs.height_pt, refs.margins.left_pt)),
                even_header: refs
                    .headers
                    .get("even")
                    .and_then(|p| self.extract_hf_story(p, content_w, refs.height_pt, refs.margins.left_pt)),
                default_footer: refs
                    .footers
                    .get("default")
                    .and_then(|p| self.extract_hf_story(p, content_w, refs.height_pt, refs.margins.left_pt)),
                first_footer: refs
                    .footers
                    .get("first")
                    .and_then(|p| self.extract_hf_story(p, content_w, refs.height_pt, refs.margins.left_pt)),
                even_footer: refs
                    .footers
                    .get("even")
                    .and_then(|p| self.extract_hf_story(p, content_w, refs.height_pt, refs.margins.left_pt)),
            };

            let line_numbering = refs.line_num_raw.map(|(count_by, start, distance_pt, restart)| {
                let ln_rpr = self.styles.line_number_rpr();
                let style = self.resolve_run_style(&ln_rpr, None);
                LineNumberingIR {
                    count_by,
                    start,
                    distance_pt,
                    restart,
                    style,
                }
            });

            sections.push(SectionIR {
                page_width_pt: refs.width_pt,
                page_height_pt: refs.height_pt,
                margins: refs.margins,
                break_kind: refs.break_kind,
                title_pg: refs.title_pg,
                defines_own_first_hf,
                footnote_restart_each_page,
                footnote_num_fmt: self.footnote_num_fmt.clone(),
                footnote_num_start: fn_start,
                page_num_start: refs.page_num_start,
                page_num_format: refs.page_num_format.clone(),
                cols_num: refs.cols_num,
                cols_space_pt: refs.cols_space_pt,
                cols_sep: refs.cols_sep,
                cols_equal_width: refs.cols_equal_width,
                col_widths_pt: refs.col_widths_pt.clone(),
                doc_grid_line_pitch_pt: refs.doc_grid_line_pitch_pt,
                doc_grid_char_delta_pt: refs.doc_grid_char_delta_pt,
                line_numbering,
                headers_footers,
                trailing_carrier_after_pt: raw_carrier_after.get(sec_i).copied().unwrap_or(0.0),
                blocks,
            });
            prev_refs = Some(refs);
        }

        Ok(sections)
    }

    fn extract_hf_story(
        &mut self,
        part_path: &str,
        content_w: f64,
        page_h_pt: f64,
        ml_pt: f64,
    ) -> Option<StoryIR> {
        let raw = self.parts.get(part_path)?;
        let txt = std::str::from_utf8(raw).ok()?;
        let doc = Document::parse(txt.trim_start_matches('\u{FEFF}')).ok()?;
        let _hf_alt = crate::metrics::FurnitureFontAlternates::enter(self.parts, |_| true);
        let mut bottom_frame_reserve_pt = 0.0_f64;
        for fp in doc
            .root_element()
            .descendants()
            .filter(|n| is_w(*n, "framePr") && !n.ancestors().any(|a| is_w(a, "pPrChange")))
        {
            let va = attr_w(fp, "vAnchor").unwrap_or("");
            if !va.eq_ignore_ascii_case("page") {
                continue;
            }
            let wrap = attr_w(fp, "wrap").unwrap_or("auto");
            if wrap.eq_ignore_ascii_case("none") {
                continue;
            }
            let x_pt = int_attr(Some(fp), "x").unwrap_or(0) as f64 / 20.0;
            let y_pt = int_attr(Some(fp), "y").unwrap_or(0) as f64 / 20.0;
            let w_pt = int_attr(Some(fp), "w").unwrap_or(0) as f64 / 20.0;
            if y_pt > page_h_pt * 0.55
                && y_pt < page_h_pt
                && x_pt <= ml_pt + 40.0
                && w_pt >= content_w * 0.30
            {
                bottom_frame_reserve_pt = bottom_frame_reserve_pt.max(page_h_pt - y_pt);
            }
        }
        let mut nodes = Vec::new();
        collect_story_elements(doc.root_element(), &mut nodes);
        let mut blocks = Vec::new();
        for n in nodes {
            if is_w(n, "p") {
                blocks.push(BlockIR::Paragraph(self.extract_paragraph(
                    n,
                    part_path,
                    true,
                    None,
                    None,
                    content_w,
                )));
            } else if is_w(n, "tbl") {
                blocks.push(BlockIR::Table(self.extract_table(
                    n,
                    part_path,
                    true,
                    content_w,
                )));
            }
        }
        // MS Word includes even a single empty paragraph inside an explicitly referenced header/footer
        // when computing top/bottom margin expansion (`header_dist + hdr_h > top_pt`).
        (!blocks.is_empty()).then_some(StoryIR {
            blocks,
            bottom_frame_reserve_pt,
        })
    }

    fn extract_footnotes_part(&mut self, content_w: f64) -> (HashMap<i64, Vec<BlockIR>>, f64, f64, bool, f64, f64) {
        let mut out = HashMap::new();
        let mut sep_height_pt = 17.5_f64;
        let mut sep_rule_offset_pt = 11.5_f64;
        let mut sep_bidi = false;
        let mut sep_indent_pt = 0.0_f64;
        let mut cont_notice_reserve_pt = 0.0_f64;
        let Some(raw) = self.parts.get("word/footnotes.xml") else {
            return (out, sep_height_pt, sep_rule_offset_pt, sep_bidi, sep_indent_pt, cont_notice_reserve_pt);
        };
        let Ok(txt) = std::str::from_utf8(raw) else {
            return (out, sep_height_pt, sep_rule_offset_pt, sep_bidi, sep_indent_pt, cont_notice_reserve_pt);
        };
        let Ok(doc) = Document::parse(txt.trim_start_matches('\u{FEFF}')) else {
            return (out, sep_height_pt, sep_rule_offset_pt, sep_bidi, sep_indent_pt, cont_notice_reserve_pt);
        };
        for fn_node in doc.root_element().children().filter(|n| is_w(*n, "footnote")) {
            let ftype = attr_w(fn_node, "type").unwrap_or("normal");
            if ftype == "separator" {
                let sep_ps: Vec<Node> = fn_node.children().filter(|n| is_w(*n, "p")).collect();
                if let Some(&p_el) = sep_ps.first() {
                    let pp = self.styles.resolve_paragraph(p_el, None, None);
                    sep_bidi = pp.bidi;
                    sep_indent_pt = pp.ind_left_pt.max(0.0);
                    let has_sep_element = desc_ns(p_el, W_NS, "separator").is_some();
                    let has_direct_style = ppr_child_last(p_el, "pStyle").is_some();
                    let has_direct_sz = ppr_child_last(p_el, "rPr")
                        .and_then(|r| child_w(r, "sz"))
                        .is_some();
                    let rpr = pp.p_mark_rpr.as_ref().unwrap_or(&pp.rpr);
                    // Word's unstyled `<w:footnote w:type="separator"/>` paragraph uses `docDefaults`
                    // run size (default 10pt) rather than inheriting a larger `Normal` style size.
                    let sep_size_pt = if has_direct_style || has_direct_sz {
                        rpr.size_pt
                    } else {
                        self.styles
                            .doc_rpr
                            .as_ref()
                            .and_then(|d| d.size_pt)
                            .unwrap_or(10.0)
                    };
                    let sep_font = if has_direct_style || has_direct_sz {
                        rpr.font.as_str()
                    } else {
                        self.styles
                            .doc_rpr
                            .as_ref()
                            .and_then(|d| d.font.as_deref())
                            .unwrap_or(rpr.font.as_str())
                    };
                    let fm = get_font_metrics(Some(sep_font), false, false);
                    let single_h = (fm.word_single_ratio * sep_size_pt).max(if has_sep_element { 10.0 } else { 8.0 });
                    let has_direct_spacing = ppr_child_last(p_el, "spacing").is_some();
                    let line_h = if has_direct_spacing {
                        match pp.line_val {
                            Some(lv) => match pp
                                .line_rule
                                .as_deref()
                                .unwrap_or("auto")
                                .to_ascii_lowercase()
                                .as_str()
                            {
                                "exact" => (lv / 20.0).max(4.0),
                                "atleast" => single_h.max(lv / 20.0),
                                _ => single_h * (lv / 240.0).max(0.5),
                            },
                            None => single_h,
                        }
                    } else {
                        single_h
                    };
                    if !has_sep_element {
                        // Text/tab-drawn separator (e.g. `<w:t>__________________</w:t>` or underlined `<w:tab/>`):
                        // ASCII/tab runs need the standard footnote top clearance (~5.2pt) above the
                        // styled line height + `space_after`, whereas an explicit `<w:rtl/>` text run
                        // (`__________` in a tall CS script font) already carries its top clearance inside
                        // its tall CS ascent box.
                        let sp_after = if pp.after_auto { 0.0 } else { pp.space_after_pt.max(0.0) };
                        let has_rtl_text_run =
                            desc_ns(p_el, W_NS, "t").is_some() && desc_ns(p_el, W_NS, "rtl").is_some();
                        let top_clearance = if pp.bidi && !has_rtl_text_run { 5.2 } else { 0.0 };
                        sep_height_pt = (top_clearance + line_h + sp_after).clamp(10.0, 36.0);
                        let sep_below_pt = (sp_after + single_h * 0.25).clamp(2.5, sep_height_pt - 3.0);
                        sep_rule_offset_pt = (sep_height_pt - sep_below_pt).clamp(3.0, sep_height_pt - 2.0);
                        continue;
                    }
                    // Add body Normal/docDefaults extra proportional leading to the separator
                    // clearance for LTR separators (matches Word's footnote separator top gap).
                    let body_extra_leading_pt = if pp.bidi {
                        0.0
                    } else {
                        let base_p = self.styles.base_ppr();
                        let norm_overrides_base = pp
                            .line_val
                            .zip(base_p.line_val)
                            .is_some_and(|(pv, bv)| pv > bv + 1.0);
                        let use_norm = !has_direct_spacing
                            && !has_direct_style
                            && (base_p.line_val.is_none() || norm_overrides_base);
                        let eff_rule = if use_norm {
                            pp.line_rule.as_deref()
                        } else {
                            base_p.line_rule.as_deref()
                        };
                        let eff_lv = if use_norm { pp.line_val } else { base_p.line_val };
                        let is_auto = eff_rule
                            .unwrap_or("auto")
                            .eq_ignore_ascii_case("auto");
                        if is_auto {
                            if let Some(lv) = eff_lv.filter(|&v| v > 240.0) {
                                let (norm_font, norm_sz) = if norm_overrides_base && use_norm {
                                    (pp.rpr.font.as_str(), pp.rpr.size_pt)
                                } else if use_norm {
                                    (sep_font, sep_size_pt)
                                } else {
                                    (base_p.rpr.font.as_str(), base_p.rpr.size_pt)
                                };
                                let norm_fm = get_font_metrics(Some(norm_font), false, false);
                                let norm_single = (norm_fm.word_single_ratio * norm_sz).max(10.0);
                                (norm_single * (lv / 240.0 - 1.0)).clamp(0.0, 18.0)
                            } else {
                                0.0
                            }
                        } else {
                            0.0
                        }
                    };
                    let sep_below_pt =
                        (single_h * 0.50).clamp(3.0, 8.5) + body_extra_leading_pt;
                    let neutral_direct_spacing = !has_direct_spacing
                        || (pp.space_before_pt.abs() < 0.05
                            && pp.space_after_pt.abs() < 0.05
                            && !pp.before_auto
                            && !pp.after_auto
                            && pp.line_rule
                                .as_deref()
                                .unwrap_or("auto")
                                .eq_ignore_ascii_case("auto")
                            && pp.line_val.unwrap_or(240.0) <= 240.5);
                    let is_neutral_unstyled = !has_direct_style
                        && !has_direct_sz
                        && neutral_direct_spacing
                        && single_h >= 11.0;
                    let extra_top = if is_neutral_unstyled {
                        if pp.bidi { 0.0 } else { 2.8 }
                    } else if pp.bidi {
                        5.2
                    } else {
                        5.7
                    };
                    let mut extra_sep_below_pt = 0.0f64;
                    if sep_ps.len() > 1 || (!pp.after_auto && pp.space_after_pt > 0.5) {
                        if !pp.after_auto {
                            extra_sep_below_pt += pp.space_after_pt.max(0.0);
                        }
                        for &ep in &sep_ps[1..] {
                            let epp = self.styles.resolve_paragraph(ep, None, None);
                            let erpr = epp.p_mark_rpr.as_ref().unwrap_or(&epp.rpr);
                            let efm = get_font_metrics(Some(&erpr.font), false, false);
                            let esingle = (efm.word_single_ratio * erpr.size_pt).max(8.0);
                            let eadv = match epp.line_val {
                                Some(lv) => match epp
                                    .line_rule
                                    .as_deref()
                                    .unwrap_or("auto")
                                    .to_ascii_lowercase()
                                    .as_str()
                                {
                                    "exact" => (lv / 20.0).max(4.0),
                                    "atleast" => esingle.max(lv / 20.0),
                                    _ => esingle * (lv / 240.0).max(0.5),
                                },
                                None => esingle,
                            };
                            let eafter = if epp.after_auto {
                                0.0
                            } else {
                                epp.space_after_pt.max(0.0)
                            };
                            extra_sep_below_pt += eadv + eafter;
                        }
                    }
                    let min_sep_h = if is_neutral_unstyled && pp.bidi {
                        13.4
                    } else {
                        14.5
                    };
                    let max_sep_h = if extra_sep_below_pt > 0.5 { 120.0 } else { 36.0 };
                    sep_height_pt =
                        (line_h + extra_top + body_extra_leading_pt + extra_sep_below_pt)
                            .clamp(min_sep_h, max_sep_h);
                    let total_below_pt = sep_below_pt + extra_sep_below_pt;
                    sep_rule_offset_pt =
                        (sep_height_pt - total_below_pt).clamp(4.0, sep_height_pt - 3.0);
                }
                continue;
            }
            if ftype.eq_ignore_ascii_case("continuationNotice")
                && self.styles.settings.compatibility_mode <= 14
            {
                // In Word 2010 and earlier (`compatibilityMode <= 14`) with Bidi or FE layout,
                // an empty `<w:footnote w:type="continuationNotice"/>` paragraph still reserves
                // one paragraph slot at the bottom of the footnote area on pages carrying footnotes.
                if let Some(cn_p) = child_w(fn_node, "p")
                    && iter_text(cn_p).trim().is_empty()
                {
                    let mut pp = self.styles.resolve_paragraph(cn_p, None, None);
                    if pp.bidi || self.styles.settings.use_fe_layout {
                        if pp.bidi {
                            if let Some(cs_font) = pp.rpr.complex.font.clone()
                                && crate::bidi::line_metrics(&cs_font, false).is_some()
                            {
                                pp.rpr.font = cs_font;
                                if let Some(cs_sz) = pp.rpr.complex.size_pt {
                                    pp.rpr.size_pt = cs_sz;
                                }
                            }
                        }
                        let single_h = if let Some((asc, desc)) = pp
                            .bidi
                            .then(|| crate::bidi::line_metrics(&pp.rpr.font, false))
                            .flatten()
                        {
                            (asc + desc) * pp.rpr.size_pt
                        } else {
                            let fm = get_font_metrics(Some(&pp.rpr.font), pp.rpr.bold, pp.rpr.italic);
                            fm.word_single_ratio * pp.rpr.size_pt
                        };
                        let lv = pp.line_val.unwrap_or(240.0);
                        let rule = pp.line_rule.as_deref().unwrap_or("auto");
                        let adv = if rule.eq_ignore_ascii_case("exact") {
                            lv / 20.0
                        } else if rule.eq_ignore_ascii_case("atLeast") {
                            single_h.max(lv / 20.0)
                        } else {
                            single_h * lv / 240.0
                        };
                        let h = (pp.space_before_pt + adv + pp.space_after_pt).clamp(0.0, 36.0);
                        if h > 1.0 {
                            cont_notice_reserve_pt = h;
                        }
                    }
                }
                continue;
            }
            if ftype.eq_ignore_ascii_case("continuationSeparator")
                || ftype.eq_ignore_ascii_case("continuationNotice")
            {
                continue;
            }
            let Some(fid) = int_attr(Some(fn_node), "id") else {
                continue;
            };
            let Some(mark) = self.footnote_marks.get(&fid).cloned() else {
                continue;
            };
            self.active_footnote_mark = Some(mark);
            let mut nodes = Vec::new();
            collect_story_elements(fn_node, &mut nodes);
            let mut blocks = Vec::new();
            for n in nodes {
                if is_w(n, "p") {
                    blocks.push(BlockIR::Paragraph(self.extract_paragraph(
                        n,
                        "word/footnotes.xml",
                        true,
                        None,
                        None,
                        content_w,
                    )));
                } else if is_w(n, "tbl") {
                    blocks.push(BlockIR::Table(self.extract_table(
                        n,
                        "word/footnotes.xml",
                        true,
                        content_w,
                    )));
                }
            }
            self.active_footnote_mark = None;
            if !blocks.is_empty() {
                out.insert(fid, blocks);
            }
        }
        if !sep_bidi && !out.is_empty() {
            let rtl_fn_cnt = out
                .values()
                .filter(|blks| matches!(blks.first(), Some(BlockIR::Paragraph(p)) if p.bidi))
                .count();
            if rtl_fn_cnt * 2 > out.len() {
                sep_bidi = true;
            }
        }
        (
            out,
            sep_height_pt,
            sep_rule_offset_pt,
            sep_bidi,
            sep_indent_pt,
            cont_notice_reserve_pt,
        )
    }

    fn plan_section_endnotes(&mut self, raw_groups: &[(Vec<Node>, Option<Node>)]) -> Vec<Vec<i64>> {
        let mut entries = vec![Vec::new(); raw_groups.len()];
        let Some(raw_en) = self.parts.get("word/endnotes.xml") else {
            return entries;
        };
        let Ok(en_txt) = std::str::from_utf8(raw_en) else {
            return entries;
        };
        let Ok(en_doc) = Document::parse(en_txt.trim_start_matches('\u{FEFF}')) else {
            return entries;
        };
        let valid_ids: std::collections::HashSet<i64> = en_doc
            .root_element()
            .children()
            .filter(|n| is_w(*n, "endnote") && attr_w(*n, "type").unwrap_or("normal") == "normal")
            .filter_map(|n| int_attr(Some(n), "id"))
            .collect();
        if valid_ids.is_empty() || raw_groups.is_empty() {
            return entries;
        }

        #[derive(Default)]
        struct EndnotePr {
            pos: Option<String>,
            fmt: Option<String>,
            start: Option<u32>,
            restart: Option<String>,
            suppress: bool,
        }
        fn read_endnote_pr(parent: Option<Node>) -> EndnotePr {
            let props = parent.and_then(|n| child_w(n, "endnotePr"));
            EndnotePr {
                pos: props.and_then(|p| child_w(p, "pos")).and_then(|n| attr_w(n, "val")).map(str::to_string),
                fmt: props.and_then(|p| child_w(p, "numFmt")).and_then(|n| attr_w(n, "val")).map(str::to_string),
                start: props
                    .and_then(|p| child_w(p, "numStart"))
                    .and_then(|n| int_attr(Some(n), "val"))
                    .and_then(|v| u32::try_from(v).ok()),
                restart: props
                    .and_then(|p| child_w(p, "numRestart"))
                    .and_then(|n| attr_w(n, "val"))
                    .map(str::to_string),
                suppress: onoff(parent.and_then(|n| child_w(n, "noEndnote")), false),
            }
        }

        let defaults = self
            .parts
            .get("word/settings.xml")
            .and_then(|b| std::str::from_utf8(b).ok())
            .and_then(|s| Document::parse(s.trim_start_matches('\u{FEFF}')).ok())
            .map(|d| read_endnote_pr(Some(d.root_element())))
            .unwrap_or_default();

        let last = raw_groups.len() - 1;
        let mut next = defaults.start.unwrap_or(1);
        let mut pending: Vec<i64> = Vec::new();
        for (i, (nodes, sp_opt)) in raw_groups.iter().enumerate() {
            let props = read_endnote_pr(*sp_opt);
            if i == 0
                || props
                    .restart
                    .as_deref()
                    .or(defaults.restart.as_deref())
                    .is_some_and(|v| v == "eachSect")
            {
                next = props.start.or(defaults.start).unwrap_or(1);
            }
            let fmt = props
                .fmt
                .as_deref()
                .or(defaults.fmt.as_deref())
                .unwrap_or("lowerRoman");
            let section_end = props
                .pos
                .as_deref()
                .or(defaults.pos.as_deref())
                == Some("sectEnd");
            for reference in nodes
                .iter()
                .flat_map(|n| n.descendants())
                .filter(|n| is_w(*n, "endnoteReference"))
            {
                let Some(eid) = int_attr(Some(reference), "id") else {
                    continue;
                };
                if !valid_ids.contains(&eid) || self.endnote_marks.contains_key(&eid) {
                    continue;
                }
                let custom = matches!(
                    attr_w(reference, "customMarkFollows"),
                    Some("1" | "true" | "on")
                );
                let mark = if custom {
                    String::new()
                } else {
                    let eff_fmt = if fmt == "bullet" { "decimal" } else { fmt };
                    let m = crate::numbering::format_counter(i64::from(next), eff_fmt);
                    next = next.saturating_add(1);
                    m
                };
                self.endnote_marks.insert(eid, mark);
                if section_end {
                    pending.push(eid);
                } else {
                    entries[last].push(eid);
                }
            }
            if (section_end && !props.suppress) || i == last {
                entries[i].append(&mut pending);
            }
        }
        entries
    }

    fn append_section_endnotes(
        &mut self,
        endnote_ids: &[i64],
        content_w: f64,
        blocks: &mut Vec<BlockIR>,
    ) {
        let Some(raw) = self.parts.get("word/endnotes.xml") else {
            return;
        };
        let Ok(txt) = std::str::from_utf8(raw) else {
            return;
        };
        let Ok(doc) = Document::parse(txt.trim_start_matches('\u{FEFF}')) else {
            return;
        };

        let mut sep_half_slot = 7.5_f64;
        let mut sep_bidi = false;
        let mut has_cont_sep = false;
        let mut by_id: HashMap<i64, Node> = HashMap::new();
        for en_node in doc.root_element().children().filter(|n| is_w(*n, "endnote")) {
            let etype = attr_w(en_node, "type").unwrap_or("normal");
            if etype == "separator" {
                if let Some(p_el) = en_node.children().find(|n| is_w(*n, "p")) {
                    let pp = self.styles.resolve_paragraph(p_el, None, None);
                    sep_bidi = pp.bidi;
                    let has_explicit = pp.bidi
                        || ppr_child_last(p_el, "pStyle").is_some()
                        || ppr_child_last(p_el, "rPr")
                            .and_then(|r| child_w(r, "sz"))
                            .is_some();
                    let rpr = pp.p_mark_rpr.as_ref().unwrap_or(&pp.rpr);
                    let sz = if pp.bidi {
                        rpr.complex.size_pt.unwrap_or(rpr.size_pt)
                    } else {
                        rpr.size_pt
                    };
                    let font = if pp.bidi {
                        rpr.complex.font.as_deref().unwrap_or(&rpr.font)
                    } else {
                        &rpr.font
                    };
                    let fm = get_font_metrics(Some(font), false, false);
                    let single_h = (fm.word_single_ratio * sz).max(10.0);
                    let adv = match pp.line_val {
                        Some(lv) => match pp
                            .line_rule
                            .as_deref()
                            .unwrap_or("auto")
                            .to_ascii_lowercase()
                            .as_str()
                        {
                            "exact" => (lv / 20.0).max(4.0),
                            "atleast" => single_h.max(lv / 20.0),
                            _ => single_h * (lv / 240.0).max(0.5),
                        },
                        None => single_h,
                    };
                    sep_half_slot = if !has_explicit && (11.0..=16.0).contains(&adv) {
                        7.5
                    } else if adv > 0.2 {
                        (adv * 0.5).clamp(2.0, 14.0)
                    } else {
                        7.5
                    };
                }
                continue;
            }
            if etype.eq_ignore_ascii_case("continuationSeparator") {
                if desc_ns(en_node, W_NS, "continuationSeparator").is_some() {
                    has_cont_sep = true;
                }
                continue;
            }
            if etype.eq_ignore_ascii_case("continuationNotice") {
                continue;
            }
            if let Some(eid) = int_attr(Some(en_node), "id") {
                by_id.insert(eid, en_node);
            }
        }

        let mut note_blocks: Vec<BlockIR> = Vec::new();
        let saved_numbering = std::mem::replace(
            &mut self.numbering,
            NumberingEngine::new(self.parts, self.styles),
        );
        for &eid in endnote_ids {
            let Some(&en_node) = by_id.get(&eid) else {
                continue;
            };
            let mark = self.endnote_marks.get(&eid).cloned().unwrap_or_default();
            self.active_endnote_mark = Some(mark);
            self.in_endnote_body = true;
            let mut nodes = Vec::new();
            collect_story_elements(en_node, &mut nodes);
            for n in nodes {
                if is_w(n, "p") {
                    note_blocks.push(BlockIR::Paragraph(self.extract_paragraph(
                        n,
                        "word/endnotes.xml",
                        true,
                        None,
                        None,
                        content_w,
                    )));
                } else if is_w(n, "tbl") {
                    note_blocks.push(BlockIR::Table(self.extract_table(
                        n,
                        "word/endnotes.xml",
                        true,
                        content_w,
                    )));
                }
            }
            self.in_endnote_body = false;
            self.active_endnote_mark = None;
        }
        self.numbering = saved_numbering;

        if note_blocks.is_empty() {
            return;
        }
        // If no explicit bidi was set on the separator paragraph, inherit from the first endnote paragraph.
        if !sep_bidi {
            if let Some(BlockIR::Paragraph(first_p)) = note_blocks.first() {
                sep_bidi = first_p.bidi;
            }
        }
        if has_cont_sep {
            self.endnote_cont_sep_pt = Some((sep_half_slot, sep_bidi));
        }
        let base_rpr = self.styles.base_rpr();
        let p_mark_style = self.resolve_run_style(&base_rpr, None);
        blocks.push(BlockIR::Paragraph(ParagraphIR {
            style_id: None,
            align: ParaAlign::Left,
            kashida_level: 0,
            bidi: sep_bidi,
            ind_left_pt: 0.0,
            ind_right_pt: 0.0,
            ind_first_line_pt: 0.0,
            mirror_indents: false,
            space_before_pt: 0.0,
            space_after_pt: 0.0,
            before_auto: false,
            after_auto: false,
            contextual_spacing: false,
            direct_contextual_spacing: false,
            line_spacing: LineSpacingRule::Auto(1.0),
            keep_next: true,
            keep_lines: true,
            page_break_before: false,
            widow_control: false,
            suppress_hyphens: true,
            suppress_line_numbers: true,
            word_wrap: true,
            overflow_punct: true,
            snap_to_grid: false,
            adjust_right_ind: false,
            auto_space_de: false,
            auto_space_dn: false,
            doc_grid_line_pitch_pt: None,
            doc_grid_char_delta_pt: 0.0,
            character_grid_pitch_pt: None,
            in_table: false,
            outline_level: None,
            num_id: None,
            bg_color: None,
            borders: BoxBorders::default(),
            tabs: Vec::new(),
            list_marker: None,
            frame_pr: None,
            p_mark_style,
            p_mark_hint_east_asia: false,
            inlines: Vec::new(),
            anchored_images: Vec::new(),
            anchored_textboxes: Vec::new(),
            endnote_separator: Some((sep_half_slot, sep_bidi)),
            is_endnote_body: true,
            is_vanished: false,
            is_compact_table_tail_candidate: false,
            has_explicit_ppr: false,
            has_change_bar: false,
            has_para_level_change_bar: false,
            has_direct_spacing_expansion: false,
            has_last_rendered_page_break: false,
            text_alignment_baseline: false,
            text_alignment_center: false,
        }));
        blocks.extend(note_blocks);
    }

    fn extract_paragraph(
        &mut self,
        p_el: Node,
        part_path: &str,
        in_hf: bool,
        table_style_id: Option<&str>,
        table_cnf: Option<&HashMap<String, bool>>,
        avail_w: f64,
    ) -> ParagraphIR {
        let mut pp = self
            .styles
            .resolve_paragraph(p_el, table_style_id, table_cnf);
        let ppr_for_num = p_el
            .children()
            .rev()
            .filter(|c| is_w(*c, "pPr"))
            .find(|pr| child_w(*pr, "numPr").is_some())
            .or_else(|| child_w(p_el, "pPr"));

        let list_info = if !in_hf {
            pp.num_ilvl = self.numbering.paragraph_level(&pp, ppr_for_num, self.styles);
            self.numbering.next_label(&pp)
        } else {
            None
        };

        let direct_ind = ppr_child_last(p_el, "ind");
        if let Some(ref li) = list_info {
            let no_direct_left = direct_ind
                .map(|ind| attr_w(ind, "left").is_none() && attr_w(ind, "start").is_none())
                .unwrap_or(true);
            if no_direct_left && !pp.style_ind_left {
                if let Some(il) = li.ind_left_pt {
                    pp.ind_left_pt = il;
                }
            }
            let no_direct_right = direct_ind
                .is_none_or(|ind| attr_w(ind, "right").is_none() && attr_w(ind, "end").is_none());
            if no_direct_right && !pp.style_ind_right {
                if let Some(ir) = li.ind_right_pt {
                    pp.ind_right_pt = ir;
                }
            }
            let no_direct_fh = direct_ind
                .map(|ind| attr_w(ind, "hanging").is_none() && attr_w(ind, "firstLine").is_none())
                .unwrap_or(true);
            if no_direct_fh && !pp.style_ind_fh {
                if let Some(ih) = li.ind_hanging_pt {
                    if ih >= 0.0 {
                        pp.ind_hanging_pt = ih;
                        pp.ind_first_pt = 0.0;
                    } else {
                        pp.ind_first_pt = -ih;
                        pp.ind_hanging_pt = 0.0;
                    }
                }
            }
            for (pos, tab_opt) in &li.tab_ops {
                match tab_opt {
                    Some(ts) => {
                        pp.tabs.entry(*pos).or_insert_with(|| ts.clone());
                    }
                    None => {
                        pp.tabs.remove(pos);
                    }
                }
            }
        }

        // ECMA-376 §17.9.18: suppressing a numbered style's list with direct
        // `<w:numId w:val="0"/>` clears the inherited hanging indent unless
        // the paragraph sets `hanging` or `firstLine` directly.
        if list_info.is_none()
            && pp.ind_hanging_pt > 0.0
            && pp.num_id == Some(0)
            && ppr_child_last(p_el, "numPr")
                .and_then(|np| int_attr(child_w(np, "numId"), "val"))
                == Some(0)
            && ppr_child_last(p_el, "ind").is_none_or(|ind| {
                attr_w(ind, "hanging").is_none()
                    && attr_w(ind, "firstLine").is_none()
                    && attr_w(ind, "hangingChars").is_none()
                    && attr_w(ind, "firstLineChars").is_none()
            })
            && pp
                .style_id
                .as_deref()
                .and_then(|sid| self.styles.style_numbering_id(sid))
                .is_some_and(|nid| nid > 0)
        {
            pp.ind_hanging_pt = 0.0;
        }

        let list_marker = list_info.and_then(|li| {
            if li.empty_bullet && li.text.trim().is_empty() {
                return None;
            }
            let cleaned = if li.is_bullet {
                clean_bullet(&li.text, Some(&li.rpr.font))
            } else {
                li.text
            };
            let mut marker_style = self.resolve_run_style_for_cs(&li.rpr, pp.bidi || li.rpr.rtl, None);
            if let Some(ref mf) = li.metric_font {
                if li.is_bullet
                    && (mf.eq_ignore_ascii_case("Symbol") || mf.eq_ignore_ascii_case("SymbolMT"))
                {
                    marker_style.requested_family = "Symbol".to_string();
                    marker_style.resolved_family = "Symbol".to_string();
                }
                let fm = get_font_metrics(Some(mf), li.rpr.bold, li.rpr.italic);
                marker_style.win_ascent_ratio = fm.win_ascent_ratio;
                marker_style.win_descent_ratio = fm.win_descent_ratio;
                marker_style.word_single_ratio = fm.word_single_ratio;
            }
            let suffix = match li.suff.to_ascii_lowercase().as_str() {
                "space" => MarkerSuffixKind::Space,
                "nothing" | "none" => MarkerSuffixKind::Nothing,
                _ => MarkerSuffixKind::Tab,
            };
            let align = match li.marker_align {
                MarkerAlign::Start => MarkerAlignKind::Start,
                MarkerAlign::Center => MarkerAlignKind::Center,
                MarkerAlign::End => MarkerAlignKind::End,
            };
            Some(ListMarkerIR {
                text: cleaned,
                style: marker_style,
                suffix,
                align,
            })
        });

        // `StyleResolver::resolve_paragraph` already resolved Transitional/Strict `left`/`start`
        // and `right`/`end` against `pp.bidi` into visual `"left"` / `"right"`.
        let align = match pp.align.to_ascii_lowercase().as_str() {
            "center" => ParaAlign::Center,
            "right" | "end" => ParaAlign::Right,
            "both" | "justify" | "mediumkashida" | "highkashida" | "lowkashida" => ParaAlign::Justify,
            "distribute" | "thaidistribute" => ParaAlign::Distribute,
            _ => ParaAlign::Left,
        };

        let line_spacing = match pp.line_val {
            None => LineSpacingRule::Auto(1.0),
            Some(lv) => match pp.line_rule.as_deref().unwrap_or("auto").to_ascii_lowercase().as_str() {
                "exact" => LineSpacingRule::Exact((lv / 20.0).max(1.0)),
                "atleast" => LineSpacingRule::AtLeast((lv / 20.0).max(0.0)),
                _ => LineSpacingRule::Auto((lv / 240.0).max(0.25)),
            },
        };

        let outline_level = resolve_outline_level(&pp, p_el, in_hf);
        let bg_color = pp.bg.as_deref().and_then(RgbColor::parse_hex);
        let borders = convert_para_borders(&pp.borders);

        let mut tabs: Vec<TabStopIR> = pp
            .tabs
            .values()
            .filter_map(|t| {
                let align = match t.val.to_ascii_lowercase().as_str() {
                    "center" => TabAlignKind::Center,
                    "right" | "end" => TabAlignKind::Right,
                    "decimal" => TabAlignKind::Decimal,
                    "clear" => TabAlignKind::Clear,
                    "bar" | "num" => TabAlignKind::Left,
                    _ => TabAlignKind::Left,
                };
                if align == TabAlignKind::Clear {
                    return None;
                }
                let leader = match t.leader.to_ascii_lowercase().as_str() {
                    "dot" | "middleDot" | "middledot" => TabLeaderKind::Dot,
                    "hyphen" => TabLeaderKind::Hyphen,
                    "underscore" | "heavy" => TabLeaderKind::Underscore,
                    _ => TabLeaderKind::None,
                };
                Some(TabStopIR {
                    pos_pt: t.pos_pt,
                    align,
                    leader,
                })
            })
            .collect();
        tabs.sort_by(|a, b| a.pos_pt.partial_cmp(&b.pos_pt).unwrap_or(std::cmp::Ordering::Equal));

        let mark_rpr = pp.p_mark_rpr.as_ref().unwrap_or(&pp.rpr);
        let p_mark_style = if let Some(cs_sz) = crate::bidi::empty_bidi_mark_size(p_el, &pp) {
            let mut st = self.resolve_run_style_for_cs(mark_rpr, false, None);
            st.size_pt = cs_sz;
            st
        } else {
            self.resolve_run_style_for_cs(mark_rpr, mark_rpr.rtl, None)
        };
        let p_mark_hint_east_asia = ppr_child_last(p_el, "rPr")
            .and_then(|props| child_w(props, "rFonts"))
            .is_some_and(|fonts| attr_w(fonts, "hint") == Some("eastAsia"));
        let in_table = table_cnf.is_some();
        let table_allows_grid = !in_table || self.styles.settings.adjust_line_height_in_table;
        let cell_minimum_above_pitch = in_table
            && self.current_doc_grid_line_pitch_pt.is_some_and(|pitch| {
                ppr_child_last(p_el, "spacing")
                    .filter(|sp| attr_w(*sp, "lineRule") == Some("atLeast"))
                    .and_then(|sp| int_attr(Some(sp), "line"))
                    .is_some_and(|twips| twips as f64 / 20.0 > pitch)
            });
        let doc_grid_line_pitch_pt =
            if !in_hf && pp.snap_to_grid && table_allows_grid && !cell_minimum_above_pitch {
                self.current_doc_grid_line_pitch_pt
            } else {
                None
            };
        let doc_grid_char_delta_pt = if !in_hf && pp.snap_to_grid && table_allows_grid {
            self.current_doc_grid_char_delta_pt
        } else {
            0.0
        };
        let character_grid_pitch_pt = if !in_hf && pp.snap_to_grid && table_allows_grid {
            self.current_doc_grid_char_pitch_pt
        } else {
            None
        };

        // Resolve ECMA-376 `beforeLines`/`afterLines` and `leftChars`/`rightChars` against the
        // active section grid pitch (or paragraph single-line height when no grid is active).
        let line_unit_pt = doc_grid_line_pitch_pt.unwrap_or_else(|| {
            let fe_face = super::linebreak::canonical_east_asian_declared_font(&pp.rpr.font)
                .or_else(|| {
                    if self.styles.settings.use_fe_layout || p_mark_hint_east_asia {
                        pp.rpr
                            .east_asia_font
                            .as_deref()
                            .and_then(super::linebreak::canonical_east_asian_declared_font)
                    } else {
                        None
                    }
                });
            if let Some((_, _, natural)) =
                fe_face.and_then(|f| super::linebreak::east_asian_line_metrics(f, false))
            {
                natural * 1.3 * pp.rpr.size_pt
            } else {
                let fm = get_font_metrics(Some(&pp.rpr.font), pp.rpr.bold, pp.rpr.italic);
                fm.word_single_ratio * pp.rpr.size_pt
            }
        });
        pp.resolve_line_unit_spacing(line_unit_pt, doc_grid_line_pitch_pt.is_some());
        if doc_grid_line_pitch_pt.is_some() {
            let doc_sz = self
                .styles
                .doc_rpr
                .as_ref()
                .and_then(|r| r.size_pt)
                .unwrap_or(pp.rpr.size_pt);
            let base_char_pt = (doc_sz + doc_grid_char_delta_pt).max(6.0);
            pp.resolve_grid_character_indents(base_char_pt);
        }

        let mut ind_first_line_pt = if pp.ind_hanging_pt > 0.0 {
            -pp.ind_hanging_pt
        } else {
            pp.ind_first_pt
        };

        let rels = self.rels_for(part_path);
        let mut inlines = Vec::new();
        let mut anchored_images = Vec::new();
        let mut anchored_textboxes = Vec::new();
        let mut field_stack: Vec<FieldState> = Vec::new();
        // Negative paragraph indents widen the drawable horizontal track for full-bleed inline
        // images (e.g. full-page header banners with `<w:ind w:left="-1417" w:right="-1417"/>`).
        let para_inline_avail_w =
            (avail_w - pp.ind_left_pt.min(0.0) - pp.ind_right_pt.min(0.0)).max(avail_w);

        self.extract_inline_children(
            p_el,
            part_path,
            &pp,
            &rels,
            para_inline_avail_w,
            &mut field_stack,
            &mut inlines,
            &mut anchored_images,
            &mut anchored_textboxes,
        );
        // When a paragraph explicitly carries both `w:firstLineChars` and `w:firstLine`
        // alongside horizontally condensed run scaling (`w:w < 100`), Word stores the
        // condensed character-unit indent directly in `w:firstLine`.
        if ind_first_line_pt > 0.5 && pp.ind_first_chars.is_some_and(|c| c > 0) {
            if let Some(raw_first_pt) = ppr_child_last(p_el, "ind")
                .and_then(|ind| int_attr(Some(ind), "firstLine"))
                .filter(|&v| v > 0)
                .map(|v| v as f64 / 20.0)
            {
                let first_run_condensed = inlines.iter().find_map(|inl| match inl {
                    InlineIR::Text(run) => Some(run.style.text_scale_pct < 100),
                    _ => None,
                });
                if first_run_condensed == Some(true) && raw_first_pt < ind_first_line_pt - 0.5 {
                    ind_first_line_pt = raw_first_pt;
                }
            }
        }
        apply_fit_text_groups(p_el, &mut inlines);

        // ECMA-376 §22.1.2.77-78: when a bare `<m:oMath>` is the sole visible content of a
        // non-list body paragraph without explicit directional `<w:jc>`, MS Word promotes it to a
        // centered display equation (UndOvr limits, display fraction size, no inline boundary pad).
        if !in_table
            && pp.num_id.is_none()
            && crate::styles::is_sole_visible_body_omath(p_el)
        {
            let explicit_dir_jc = p_el
                .children()
                .filter(|c| is_w(*c, "pPr"))
                .filter_map(|ppr| ppr.children().filter(|c| is_w(*c, "jc")).last())
                .last()
                .and_then(|j| attr_w(j, "val"))
                .is_some_and(|v| matches!(v, "left" | "start" | "right" | "end"));
            if !explicit_dir_jc {
                for inl in &mut inlines {
                    if let InlineIR::Math(math_ir) = inl {
                        math_ir.display = true;
                        math_ir.left_pad_em = 0.0;
                        math_ir.right_pad_em = 0.0;
                    }
                }
                ind_first_line_pt = 0.0;
            }
        }

        // ECMA-376 §22.1.2.78 (`<m:oMathPara>`): a display math paragraph defaults to centered
        // alignment unless `<m:oMathParaPr><m:jc>` specifies `left` or `right` (or equation
        // numbering via `#(...)` already expanded to center/right positional tabs), and does not
        // apply paragraph first-line indentation to the display equation block.
        let align = if let Some(omath_para) = p_el
            .children()
            .find(|c| c.is_element() && c.tag_name().namespace() == Some(M_NS) && c.tag_name().name() == "oMathPara")
        {
            ind_first_line_pt = 0.0;
            let has_eq_num_tabs = inlines
                .iter()
                .any(|in_| matches!(in_, InlineIR::PositionalTab { .. }));
            if has_eq_num_tabs {
                ParaAlign::Left
            } else {
                let m_jc = omath_para
                    .children()
                    .find(|c| c.is_element() && c.tag_name().name() == "oMathParaPr")
                    .and_then(|pr| pr.children().find(|c| c.is_element() && c.tag_name().name() == "jc"))
                    .and_then(|jc| jc.attribute((M_NS, "val")).or_else(|| jc.attribute("val")))
                    .unwrap_or("centerGroup");
                match m_jc.to_ascii_lowercase().as_str() {
                    "left" => ParaAlign::Left,
                    "right" => ParaAlign::Right,
                    _ => ParaAlign::Center,
                }
            }
        } else {
            align
        };

        let ppr_for_frame = p_el
            .children()
            .rev()
            .filter(|c| is_w(*c, "pPr"))
            .find(|pr| child_w(*pr, "framePr").is_some());
        let frame_pr = parse_frame_pr(ppr_for_frame);
        let mirror_indents = if let Some(mi) = ppr_child_last(p_el, "mirrorIndents") {
            onoff(Some(mi), true)
        } else if !self.mirror_indent_styles.is_empty() {
            let mut inherited = false;
            for st in self.styles.style_chain(pp.style_id.as_deref()).into_iter().rev() {
                if let Some(&val) = self.mirror_indent_styles.get(&st.id) {
                    inherited = val;
                    break;
                }
            }
            inherited
        } else {
            false
        };

        let kashida_level = if align == ParaAlign::Justify && !in_hf {
            self.kashida_styles
                .feature(self.styles, p_el, table_style_id, table_cnf)
                .map_or(0, |lvl| lvl.min(3) as u8)
        } else {
            0
        };

        let in_textbox = p_el.ancestors().any(|n| is_w(n, "txbxContent"));
        let in_footnote = part_path == "word/footnotes.xml" || self.in_endnote_body;
        let has_change_bar = !in_table
            && !in_footnote
            && !in_textbox
            && crate::revisions::has_change_bar(p_el);

        let mark_vanished = pp.p_mark_rpr.as_ref().is_some_and(|r| r.vanish);
        let is_vanished = mark_vanished
            && !in_table
            && !in_hf
            && !has_change_bar
            && inlines.is_empty()
            && anchored_images.is_empty()
            && anchored_textboxes.is_empty();

        let direct_contextual_spacing = ppr_child_last(p_el, "contextualSpacing")
            .is_some_and(|el| onoff(Some(el), true));
        let has_direct_spacing_expansion = child_w(p_el, "pPr")
            .and_then(|pr| child_w(pr, "spacing"))
            .is_some_and(|sp| {
                int_attr(Some(sp), "after").unwrap_or(0) > 0
                    || int_attr(Some(sp), "line").unwrap_or(240) > 240
            });
        let has_last_rendered_page_break = p_el
            .descendants()
            .any(|n| is_w(n, "lastRenderedPageBreak"));

        let is_compact_table_tail_candidate = if !in_table
            && !in_hf
            && !has_change_bar
            && inlines
                .iter()
                .all(|inl| matches!(inl, InlineIR::ReviewAnchor(_)))
            && anchored_images.is_empty()
            && anchored_textboxes.is_empty()
            && borders.top.is_none()
            && borders.bottom.is_none()
            && borders.left.is_none()
            && borders.right.is_none()
            && bg_color.is_none()
            && !pp.page_break_before
            && pp.space_before_pt.abs() < 0.05
        {
            let p_mark_hp = child_w(p_el, "pPr")
                .and_then(|pr| child_w(pr, "rPr"))
                .and_then(|rp| child_w(rp, "sz"))
                .and_then(|sz| int_attr(Some(sz), "val"))
                .filter(|&v| v > 0);
            let has_run_content = p_el.descendants().any(|d| {
                matches!(
                    d.tag_name().name(),
                    "t" | "tab" | "br" | "cr" | "sym" | "drawing" | "pict" | "object" | "fldChar" | "instrText"
                )
            });
            let has_empty_spacing_elem = child_w(p_el, "pPr")
                .and_then(|pr| child_w(pr, "spacing"))
                .is_some_and(|sp| sp.attributes().next().is_none());
            let run_only_empty = p_el.children().any(|c| is_w(c, "r"))
                && p_el
                    .children()
                    .filter(|c| is_w(*c, "r"))
                    .all(|r| r.children().filter(|c| c.is_element()).all(|c| is_w(c, "rPr")));
            !has_run_content
                && ((pp.space_after_pt.abs() < 0.05 && p_mark_hp.is_some_and(|hp| hp <= 16))
                    || (p_mark_hp.is_none() && has_empty_spacing_elem && run_only_empty))
        } else {
            false
        };

        ParagraphIR {
            style_id: pp.style_id,
            align,
            kashida_level,
            bidi: pp.bidi,
            ind_left_pt: pp.ind_left_pt,
            ind_right_pt: pp.ind_right_pt,
            ind_first_line_pt,
            mirror_indents,
            space_before_pt: pp.space_before_pt,
            space_after_pt: pp.space_after_pt,
            before_auto: pp.before_auto,
            after_auto: pp.after_auto,
            contextual_spacing: pp.contextual_spacing,
            direct_contextual_spacing,
            line_spacing,
            keep_next: pp.keep_next,
            keep_lines: pp.keep_lines,
            page_break_before: pp.page_break_before,
            widow_control: pp.widow_control,
            suppress_hyphens: pp.suppress_hyphens,
            suppress_line_numbers: pp.suppress_line_numbers,
            word_wrap: pp.word_wrap,
            overflow_punct: pp.overflow_punct,
            snap_to_grid: pp.snap_to_grid,
            adjust_right_ind: pp.adjust_right_ind == Some(true),
            auto_space_de: pp.auto_space_de,
            auto_space_dn: pp.auto_space_dn,
            doc_grid_line_pitch_pt,
            doc_grid_char_delta_pt,
            character_grid_pitch_pt,
            in_table,
            outline_level,
            num_id: pp.num_id,
            bg_color,
            borders,
            tabs,
            list_marker,
            frame_pr,
            p_mark_style,
            p_mark_hint_east_asia,
            inlines,
            anchored_images,
            anchored_textboxes,
            endnote_separator: None,
            is_endnote_body: self.in_endnote_body,
            is_vanished,
            is_compact_table_tail_candidate,
            has_explicit_ppr: child_w(p_el, "pPr").is_some(),
            has_change_bar,
            has_para_level_change_bar: crate::revisions::has_para_level_change_bar(p_el),
            has_direct_spacing_expansion,
            has_last_rendered_page_break,
            text_alignment_baseline: pp
                .text_alignment
                .as_deref()
                .is_some_and(|v| v.eq_ignore_ascii_case("baseline")),
            text_alignment_center: pp
                .text_alignment
                .as_deref()
                .is_some_and(|v| v.eq_ignore_ascii_case("center")),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_inline_children(
        &mut self,
        parent: Node,
        part_path: &str,
        pp: &PPr,
        rels: &HashMap<String, RelEntry>,
        avail_w: f64,
        field_stack: &mut Vec<FieldState>,
        inlines: &mut Vec<InlineIR>,
        anchored_images: &mut Vec<AnchoredImageIR>,
        anchored_textboxes: &mut Vec<AnchoredTextBoxIR>,
    ) {
        for ch in parent.children().filter(|c| c.is_element()) {
            if ch.tag_name().name() == "AlternateContent" {
                if let Some(branch) = alternate_content_branch(ch) {
                    self.extract_inline_children(
                        branch,
                        part_path,
                        pp,
                        rels,
                        avail_w,
                        field_stack,
                        inlines,
                        anchored_images,
                        anchored_textboxes,
                    );
                }
                continue;
            }
            let tag = ch.tag_name().name();
            let ns = ch.tag_name().namespace();

            if ns == Some(M_NS) && (tag == "oMath" || tag == "oMathPara") {
                let base_style = self.resolve_run_style(&pp.rpr, None);
                if let Some(mut math_ir) =
                    super::math_layout::parse_omml_element(ch, base_style.size_pt, base_style.color)
                {
                    let is_para_tail_omath = ch
                        .next_siblings()
                        .skip(1)
                        .filter(|n| n.is_element())
                        .all(|n| {
                            matches!(
                                n.tag_name().name(),
                                "bookmarkStart"
                                    | "bookmarkEnd"
                                    | "proofErr"
                                    | "commentRangeStart"
                                    | "commentRangeEnd"
                                    | "commentReference"
                                    | "permStart"
                                    | "permEnd"
                                    | "del"
                                    | "moveFrom"
                            )
                        });
                    let trailing_disp_brs = if tag == "oMathPara"
                        && is_para_tail_omath
                        && !ch.ancestors().any(|a| is_w(a, "tc"))
                    {
                        ch.children()
                            .filter(|c| is_ns(*c, M_NS, "oMath"))
                            .last()
                            .map_or(0, |om| {
                                om.children()
                                    .filter(|c| c.is_element() && !is_ns(*c, M_NS, "oMathPr"))
                                    .rev()
                                    .take_while(|c| {
                                        is_ns(*c, M_NS, "r")
                                            && c.children().any(|d| is_w(d, "br"))
                                            && iter_text(*c).trim().is_empty()
                                    })
                                    .count()
                            })
                    } else {
                        0
                    };
                    if tag == "oMath"
                        && !math_ir.display
                        && self.styles.is_balance_east_asia_spaces()
                    {
                        let (lp, rp) = inline_math_boundary_pad_em(ch);
                        math_ir.left_pad_em = lp;
                        math_ir.right_pad_em = rp;
                    } else if tag == "oMathPara" {
                        if let Some((expr_nodes, num_nodes)) =
                            split_omml_equation_number(&math_ir.nodes)
                        {
                            let expr_ir = super::math_layout::MathIR {
                                nodes: expr_nodes,
                                display: true,
                                size_pt: math_ir.size_pt,
                                para_size_pt: math_ir.para_size_pt,
                                color: math_ir.color,
                                left_pad_em: 0.0,
                                right_pad_em: 0.0,
                                has_revision: math_ir.has_revision,
                            };
                            let num_ir = super::math_layout::MathIR {
                                nodes: num_nodes,
                                display: false,
                                size_pt: math_ir.size_pt,
                                para_size_pt: math_ir.para_size_pt,
                                color: math_ir.color,
                                left_pad_em: 0.0,
                                right_pad_em: 0.0,
                                has_revision: math_ir.has_revision,
                            };
                            inlines.push(InlineIR::PositionalTab {
                                align: TabAlignKind::Center,
                                leader: TabLeaderKind::None,
                                relative_to_margin: true,
                                style: base_style.clone(),
                            });
                            inlines.push(InlineIR::Math(expr_ir));
                            inlines.push(InlineIR::PositionalTab {
                                align: TabAlignKind::Right,
                                leader: TabLeaderKind::None,
                                relative_to_margin: true,
                                style: base_style,
                            });
                            inlines.push(InlineIR::Math(num_ir));
                            for _ in 0..trailing_disp_brs {
                                inlines.push(InlineIR::LineBreak);
                            }
                            continue;
                        }
                    }
                    inlines.push(InlineIR::Math(math_ir));
                    for _ in 0..trailing_disp_brs {
                        inlines.push(InlineIR::LineBreak);
                    }
                }
                continue;
            }

            match tag {
                "pPr" | "proofErr" | "bookmarkStart" | "bookmarkEnd" | "permStart" | "permEnd"
                | "commentRangeStart" | "commentRangeEnd" | "del" | "moveFrom" => {}
                "hyperlink" => {
                    let link_url = attr_ns(ch, R_NS, "id")
                        .and_then(|rid| rels.get(rid))
                        .filter(|e| e.external)
                        .map(|e| e.target.clone());
                    let start_idx = inlines.len();
                    self.extract_inline_children(
                        ch,
                        part_path,
                        pp,
                        rels,
                        avail_w,
                        field_stack,
                        inlines,
                        anchored_images,
                        anchored_textboxes,
                    );
                    if let Some(url) = link_url {
                        for item in &mut inlines[start_idx..] {
                            if let InlineIR::Text(tr) = item {
                                tr.style.link_url = Some(url.clone());
                            }
                        }
                    }
                }
                "fldSimple" => {
                    let instr = attr_w(ch, "instr").unwrap_or("");
                    if let Some(kind) = classify_dynamic_field(instr) {
                        let fb = iter_text(ch).trim().to_string();
                        let first_r = ch.children().find(|c| is_w(*c, "r"));
                        let rpr = first_r
                            .map(|r| self.styles.resolve_run(r, &pp.rpr))
                            .unwrap_or_else(|| pp.rpr.clone());
                        if !rpr.vanish {
                            inlines.push(InlineIR::Field {
                                kind,
                                fallback_text: fb,
                                style: self.resolve_run_style(&rpr, None),
                            });
                        }
                    } else {
                        self.extract_inline_children(
                            ch,
                            part_path,
                            pp,
                            rels,
                            avail_w,
                            field_stack,
                            inlines,
                            anchored_images,
                            anchored_textboxes,
                        );
                    }
                }
                "sdt" => {
                    if let Some((sym_ch, sym_font)) = extract_empty_sdt_checkbox(ch) {
                        let mut cb_rpr = pp.rpr.clone();
                        if let Some(f) = sym_font {
                            cb_rpr.font = f.to_string();
                        }
                        inlines.push(InlineIR::Text(TextRunIR {
                            text: sym_ch.to_string(),
                            style: self.resolve_run_style(&cb_rpr, None),
                        }));
                    } else if let Some(sc) = child_w(ch, "sdtContent") {
                        self.extract_inline_children(
                            sc,
                            part_path,
                            pp,
                            rels,
                            avail_w,
                            field_stack,
                            inlines,
                            anchored_images,
                            anchored_textboxes,
                        );
                    }
                }
                "smartTag" | "ins" | "moveTo" | "customXml" => {
                    self.extract_inline_children(
                        ch,
                        part_path,
                        pp,
                        rels,
                        avail_w,
                        field_stack,
                        inlines,
                        anchored_images,
                        anchored_textboxes,
                    );
                }
                "ruby" => {
                    if let Some(inl) = self.extract_ruby_node(ch, &pp.rpr) {
                        inlines.push(inl);
                    }
                }
                "r" => {
                    self.extract_run(
                        ch,
                        part_path,
                        pp,
                        rels,
                        avail_w,
                        field_stack,
                        inlines,
                        anchored_images,
                        anchored_textboxes,
                    );
                }
                _ => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_run(
        &mut self,
        r_el: Node,
        part_path: &str,
        pp: &PPr,
        rels: &HashMap<String, RelEntry>,
        avail_w: f64,
        field_stack: &mut Vec<FieldState>,
        inlines: &mut Vec<InlineIR>,
        anchored_images: &mut Vec<AnchoredImageIR>,
        anchored_textboxes: &mut Vec<AnchoredTextBoxIR>,
    ) {
        let mut rpr = self.styles.resolve_run(r_el, &pp.rpr);
        // Word suppresses the Hyperlink character style underline and blue color inside TOC1..TOC9
        // paragraphs unless explicitly overridden on the run itself.
        if is_toc_style_id(pp.style_id.as_deref()) {
            let run_rpr = child_w(r_el, "rPr");
            let is_hl_rstyle = run_rpr
                .and_then(|pr| child_w(pr, "rStyle"))
                .and_then(|rs| attr_w(rs, "val"))
                .is_some_and(|v| v.to_ascii_lowercase().contains("hyperlink"));
            if is_hl_rstyle {
                let explicit_u = run_rpr
                    .and_then(|pr| child_w(pr, "u"))
                    .and_then(|u| attr_w(u, "val"))
                    .is_some_and(|v| !v.eq_ignore_ascii_case("none"));
                if !explicit_u {
                    rpr.underline = false;
                    rpr.double_underline = false;
                }
                let explicit_color = run_rpr.and_then(|pr| child_w(pr, "color")).is_some();
                if !explicit_color {
                    rpr.color = pp.rpr.color.clone();
                }
            }
        }
        let run_has_rev = crate::revisions::has_run_revision(r_el);
        let has_fit_text = child_w(r_el, "rPr")
            .and_then(|pr| child_w(pr, "fitText"))
            .is_some();
        let mut style = self.resolve_run_style_for_cs(&rpr, rpr.rtl, None);
        style.has_revision = run_has_rev;
        if has_fit_text {
            style.skip_doc_grid_char_delta = true;
        }
        let cs_alt = if !rpr.rtl && has_distinct_complex_style(&rpr) {
            let mut alt = self.resolve_run_style_for_cs(&rpr, true, None);
            alt.has_revision = run_has_rev;
            if has_fit_text {
                alt.skip_doc_grid_char_delta = true;
            }
            Some(alt)
        } else {
            None
        };
        let mut text_buf = String::new();
        self.extract_run_children(
            r_el,
            part_path,
            &rpr,
            &style,
            rels,
            avail_w,
            field_stack,
            &mut text_buf,
            inlines,
            anchored_images,
            anchored_textboxes,
        );
        flush_run_text_with_cs(&mut text_buf, inlines, &style, cs_alt.as_ref());
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_run_children(
        &mut self,
        parent: Node,
        part_path: &str,
        rpr: &RPr,
        style: &ResolvedRunStyle,
        rels: &HashMap<String, RelEntry>,
        avail_w: f64,
        field_stack: &mut Vec<FieldState>,
        text_buf: &mut String,
        inlines: &mut Vec<InlineIR>,
        anchored_images: &mut Vec<AnchoredImageIR>,
        anchored_textboxes: &mut Vec<AnchoredTextBoxIR>,
    ) {
        for sub in parent.children().filter(|c| c.is_element()) {
            if sub.tag_name().name() == "AlternateContent" {
                if let Some(branch) = alternate_content_branch(sub) {
                    self.extract_run_children(
                        branch,
                        part_path,
                        rpr,
                        style,
                        rels,
                        avail_w,
                        field_stack,
                        text_buf,
                        inlines,
                        anchored_images,
                        anchored_textboxes,
                    );
                }
                continue;
            }
            match sub.tag_name().name() {
                "t" if self.margin_comments_enabled
                    && crate::revisions::margin_anchor_id(sub).is_some() =>
                {
                    if let Some(card_id) = crate::revisions::margin_anchor_id(sub) {
                        flush_run_text(text_buf, inlines, style);
                        inlines.push(InlineIR::ReviewAnchor(card_id));
                    }
                }
                "fldChar" => {
                    flush_run_text(text_buf, inlines, style);
                    match attr_w(sub, "fldCharType").unwrap_or("") {
                        "begin" => {
                            let (form_checkbox, form_dropdown) =
                                parse_ff_data(sub, style.size_pt);
                            field_stack.push(FieldState {
                                in_instr: true,
                                instr: String::new(),
                                dynamic_kind: None,
                                dynamic_emitted: false,
                                saw_result_content: false,
                                form_checkbox,
                                form_dropdown,
                                style: style.clone(),
                            });
                        }
                        "separate" => {
                            if let Some(top) = field_stack.last_mut() {
                                top.in_instr = false;
                                top.dynamic_kind = classify_dynamic_field(&top.instr);
                            }
                        }
                        "end" => {
                            if let Some(popped) = field_stack.pop() {
                                if let Some((checked, sz_pt)) = popped.form_checkbox {
                                    if !rpr.vanish {
                                        let svg = build_form_checkbox_svg(sz_pt, checked, popped.style.color);
                                        let image_id = self.intern_svg_bytes(svg.into_bytes());
                                        inlines.push(InlineIR::InlineImage(InlineImageIR {
                                            image_id,
                                            width_pt: sz_pt,
                                            height_pt: sz_pt,
                                            orig_width_pt: sz_pt,
                                            orig_height_pt: sz_pt,
                                            rotation_deg: 0.0,
                                            crop: None,
                                            effect_top_pt: 0.0,
                                            effect_bottom_pt: 0.0,
                                            position_pt: 0.0,
                                        }));
                                    }
                                } else if let Some(selected_txt) = popped.form_dropdown {
                                    if !popped.saw_result_content && !selected_txt.is_empty() && !rpr.vanish {
                                        inlines.push(InlineIR::Text(TextRunIR {
                                            text: selected_txt,
                                            style: popped.style,
                                        }));
                                    }
                                } else {
                                    let kind = popped
                                        .dynamic_kind
                                        .or_else(|| classify_dynamic_field(&popped.instr));
                                    if let Some(k) = kind {
                                        if !popped.dynamic_emitted && !rpr.vanish {
                                            inlines.push(InlineIR::Field {
                                                kind: k,
                                                fallback_text: "1".to_string(),
                                                style: popped.style,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                "instrText" => {
                    if let Some(top) = field_stack.last_mut() {
                        if top.in_instr {
                            if let Some(t) = sub.text() {
                                top.instr.push_str(t);
                            }
                        }
                    }
                }
                _ if rpr.vanish => {}
                _ => {
                    let in_instr = field_stack.iter().any(|f| f.in_instr);
                    if in_instr {
                        continue;
                    }
                    if let Some(top_dyn) = field_stack
                        .iter_mut()
                        .rev()
                        .find(|f| f.dynamic_kind.is_some())
                    {
                        if !top_dyn.dynamic_emitted {
                            let fallback = sub.text().unwrap_or("1").trim().to_string();
                            inlines.push(InlineIR::Field {
                                kind: top_dyn.dynamic_kind.unwrap(),
                                fallback_text: if fallback.is_empty() {
                                    "1".to_string()
                                } else {
                                    fallback
                                },
                                style: style.clone(),
                            });
                            top_dyn.dynamic_emitted = true;
                        }
                        continue;
                    }

                    match sub.tag_name().name() {
                        "t" => {
                            let resolved_t = if part_path == "word/document.xml" {
                                self.relative_ref_values
                                    .get(&sub.id())
                                    .map(String::as_str)
                                    .or_else(|| sub.text())
                            } else {
                                sub.text()
                            };
                            if let Some(t) = resolved_t {
                                if !t.is_empty() {
                                    for f in field_stack.iter_mut() {
                                        if !f.in_instr {
                                            f.saw_result_content = true;
                                        }
                                    }
                                }
                                // Per ECMA-376 §17.3.3.31, literal CR/LF inside `<w:t>` never start
                                // a new line in MS Word (line breaks require `<w:br/>` or `<w:cr/>`);
                                // Word normalizes embedded newlines to ordinary spaces.
                                if t.contains(['\n', '\r']) {
                                    let mut prev_cr = false;
                                    for ch in t.chars() {
                                        if ch == '\r' {
                                            text_buf.push(' ');
                                            prev_cr = true;
                                        } else if ch == '\n' {
                                            if !prev_cr {
                                                text_buf.push(' ');
                                            }
                                            prev_cr = false;
                                        } else {
                                            text_buf.push(ch);
                                            prev_cr = false;
                                        }
                                    }
                                } else {
                                    text_buf.push_str(t);
                                }
                            }
                        }
                        "tab" => {
                            flush_run_text(text_buf, inlines, style);
                            inlines.push(InlineIR::Tab(style.clone()));
                        }
                        "ptab" => {
                            flush_run_text(text_buf, inlines, style);
                            let align = match attr_w(sub, "alignment").unwrap_or("left") {
                                "center" => TabAlignKind::Center,
                                "right" => TabAlignKind::Right,
                                _ => TabAlignKind::Left,
                            };
                            let leader = match attr_w(sub, "leader").unwrap_or("none") {
                                "dot" | "middleDot" => TabLeaderKind::Dot,
                                "hyphen" => TabLeaderKind::Hyphen,
                                "underscore" => TabLeaderKind::Underscore,
                                _ => TabLeaderKind::None,
                            };
                            let relative_to_margin =
                                !matches!(attr_w(sub, "relativeTo"), Some("indent"));
                            inlines.push(InlineIR::PositionalTab {
                                align,
                                leader,
                                relative_to_margin,
                                style: style.clone(),
                            });
                        }
                        "footnoteReference" => {
                            flush_run_text(text_buf, inlines, style);
                            if let Some(fid) = int_attr(Some(sub), "id") {
                                let custom = onoff(
                                    sub.attribute((W_NS, "customMarkFollows")).map(|_| sub),
                                    false,
                                );
                                let mark = if custom {
                                    String::new()
                                } else {
                                    self.footnote_seq += 1;
                                    let fmt = self.footnote_num_fmt.as_str();
                                    let eff_fmt = if fmt == "bullet" { "decimal" } else { fmt };
                                    crate::numbering::format_counter(self.footnote_seq as i64, eff_fmt)
                                };
                                self.footnote_marks.insert(fid, mark.clone());
                                let mut sup_style = style.clone();
                                sup_style.vert_align = VertAlignKind::Superscript;
                                inlines.push(InlineIR::FootnoteRef {
                                    footnote_id: fid,
                                    mark_text: mark,
                                    style: sup_style,
                                });
                            }
                        }
                        "footnoteRef" => {
                            if let Some(ref mark) = self.active_footnote_mark {
                                flush_run_text(text_buf, inlines, style);
                                // Preserve the run's resolved vertical alignment (`FootnoteReference`
                                // style or explicit `<w:vertAlign/>`) instead of forcing superscript.
                                inlines.push(InlineIR::Text(TextRunIR {
                                    text: mark.clone(),
                                    style: style.clone(),
                                }));
                            }
                        }
                        "endnoteReference" => {
                            if part_path == "word/document.xml" {
                                if let Some(eid) = int_attr(Some(sub), "id") {
                                    if let Some(mark) = self.endnote_marks.get(&eid).cloned() {
                                        if !mark.is_empty() {
                                            flush_run_text(text_buf, inlines, style);
                                            inlines.push(InlineIR::Text(TextRunIR {
                                                text: mark,
                                                style: style.clone(),
                                            }));
                                        }
                                    }
                                }
                            }
                        }
                        "endnoteRef" => {
                            if let Some(ref mark) = self.active_endnote_mark {
                                if !mark.is_empty() {
                                    flush_run_text(text_buf, inlines, style);
                                    inlines.push(InlineIR::Text(TextRunIR {
                                        text: mark.clone(),
                                        style: style.clone(),
                                    }));
                                }
                            }
                        }
                        "noBreakHyphen" => text_buf.push('\u{2011}'),
                        "softHyphen" => text_buf.push('\u{00AD}'),
                        "ruby" => {
                            flush_run_text(text_buf, inlines, style);
                            if let Some(inl) = self.extract_ruby_node(sub, rpr) {
                                inlines.push(inl);
                            }
                        }
                        "sym" => {
                            flush_run_text(text_buf, inlines, style);
                            if let Some(hex_code) = attr_w(sub, "char") {
                                if let Ok(code) = u32::from_str_radix(hex_code.trim(), 16) {
                                    let sym_font = attr_w(sub, "font").unwrap_or(&rpr.font);
                                    let ch = decode_symbol_codepoint(code, sym_font);
                                    let mut sym_rpr = rpr.clone();
                                    sym_rpr.font = sym_font.to_string();
                                    let sym_style = self.resolve_run_style(&sym_rpr, None);
                                    inlines.push(InlineIR::Text(TextRunIR {
                                        text: ch.to_string(),
                                        style: sym_style,
                                    }));
                                }
                            }
                        }
                        "cr" => {
                            flush_run_text(text_buf, inlines, style);
                            inlines.push(InlineIR::LineBreak);
                        }
                        "br" => {
                            flush_run_text(text_buf, inlines, style);
                            let btype = attr_w(sub, "type").unwrap_or("textWrapping");
                            if btype.eq_ignore_ascii_case("page") {
                                inlines.push(InlineIR::PageBreak);
                            } else if btype.eq_ignore_ascii_case("column") {
                                inlines.push(InlineIR::ColumnBreak);
                            } else {
                                inlines.push(InlineIR::LineBreak);
                            }
                        }
                        "drawing" => {
                            flush_run_text(text_buf, inlines, style);
                            let inl_before = inlines.len();
                            let img_before = anchored_images.len();
                            let tb_before = anchored_textboxes.len();
                            self.extract_drawing(
                                sub,
                                part_path,
                                rels,
                                avail_w,
                                inlines,
                                anchored_images,
                                anchored_textboxes,
                            );
                            if rpr.position_pt.abs() > 1e-4 {
                                for inl in &mut inlines[inl_before..] {
                                    if let InlineIR::InlineImage(img) = inl {
                                        img.position_pt = rpr.position_pt;
                                    }
                                }
                            }
                            if (anchored_images.len() > img_before || anchored_textboxes.len() > tb_before)
                                && inlines.iter().any(|i| matches!(i, InlineIR::PageBreak))
                            {
                                for a in &mut anchored_images[img_before..] {
                                    a.after_page_break = true;
                                }
                                for t in &mut anchored_textboxes[tb_before..] {
                                    t.after_page_break = true;
                                }
                            }
                        }
                        "pict" | "object" => {
                            flush_run_text(text_buf, inlines, style);
                            let inl_before = inlines.len();
                            let img_before = anchored_images.len();
                            let tb_before = anchored_textboxes.len();
                            self.extract_vml_pict(
                                sub,
                                part_path,
                                rels,
                                avail_w,
                                inlines,
                                anchored_images,
                                anchored_textboxes,
                            );
                            if rpr.position_pt.abs() > 1e-4 {
                                for inl in &mut inlines[inl_before..] {
                                    if let InlineIR::InlineImage(img) = inl {
                                        img.position_pt = rpr.position_pt;
                                    }
                                }
                            }
                            if (anchored_images.len() > img_before || anchored_textboxes.len() > tb_before)
                                && inlines.iter().any(|i| matches!(i, InlineIR::PageBreak))
                            {
                                for a in &mut anchored_images[img_before..] {
                                    a.after_page_break = true;
                                }
                                for t in &mut anchored_textboxes[tb_before..] {
                                    t.after_page_break = true;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn try_extract_diagram_or_chart(
        &mut self,
        wp_frame: Node,
        part_path: &str,
        rels: &HashMap<String, RelEntry>,
        w_pt: f64,
        h_pt: f64,
        avail_w: f64,
    ) -> Option<(usize, f64, f64)> {
        // 1. SmartArt (`<dgm:relIds>`) -> vector SVG via `crate::smartart::render_fitted`.
        if desc_ns(wp_frame, DGM_NS, "relIds").is_some()
            || wp_frame
                .descendants()
                .any(|n| n.is_element() && n.tag_name().name() == "relIds")
        {
            let simple_rels: HashMap<String, String> = rels
                .iter()
                .filter(|(_, e)| !e.external)
                .map(|(k, e)| (k.clone(), format!("/{}", e.target.trim_start_matches('/'))))
                .collect();
            let avail_h = (self.current_page_h_pt
                - self.current_mar_top_pt
                - self.current_mar_bottom_pt)
                .max(120.0);
            if let Some(diagram) = crate::smartart::render_fitted(
                wp_frame,
                part_path,
                &simple_rels,
                self.parts,
                &self.styles.theme,
                (w_pt, h_pt),
                (avail_w.max(36.0), avail_h),
            ) {
                let id = self.intern_svg_bytes(diagram.svg.into_bytes());
                return Some((id, diagram.width.max(1.0), diagram.height.max(1.0)));
            }
        }

        // 2. Native DrawingML Charts (`<c:chart r:id="..."/>`) -> vector SVG via `crate::charts`.
        if let Some(chart_el) = desc_ns(wp_frame, C_NS, "chart") {
            if let Some(rid) = attr_ns(chart_el, R_NS, "id") {
                if let Some(entry) = rels.get(rid).filter(|e| !e.external) {
                    let target = entry.target.clone();
                    if let Some(raw_chart) = self.parts.get(&target).cloned() {
                        let avail_h = (self.current_page_h_pt
                            - self.current_mar_top_pt
                            - self.current_mar_bottom_pt)
                            .max(120.0);
                        let mut cw = if w_pt > 10.0 {
                            w_pt
                        } else {
                            avail_w.min(360.0)
                        };
                        let mut ch = if h_pt > 10.0 {
                            h_pt
                        } else {
                            220.0_f64.min(avail_h * 0.5)
                        };
                        if cw > avail_w && avail_w > 24.0 {
                            let sc = avail_w / cw;
                            cw *= sc;
                            ch *= sc;
                        }
                        if ch > (avail_h - 8.0).max(60.0) {
                            let sc = (avail_h - 8.0).max(60.0) / ch;
                            cw *= sc;
                            ch *= sc;
                        }
                        if let Some(svg_str) = crate::charts::render_chart_svg_in_package(
                            &raw_chart,
                            &self.styles.theme,
                            self.parts,
                            &target,
                            cw,
                            ch,
                        ) {
                            let id = self.intern_svg_bytes(svg_str.into_bytes());
                            return Some((id, cw.max(1.0), ch.max(1.0)));
                        }
                    }
                }
            }
        }
        None
    }

    fn try_render_wsp_vector_svg(
        &mut self,
        wsp: Node,
        w_pt: f64,
        h_pt: f64,
    ) -> Option<(usize, f64, f64, f64, f64)> {
        let sp_pr = wsp
            .children()
            .find(|c| c.is_element() && c.tag_name().name() == "spPr")
            .or_else(|| {
                wsp.descendants()
                    .find(|n| n.is_element() && n.tag_name().name() == "spPr")
            })?;
        let (fill_color, border) = parse_drawing_shape_appearance(wsp, &self.styles.theme.colors);
        let fill_hex = fill_color.map(|c| format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b));
        let stroke_hex = border.map(|b| format!("#{:02x}{:02x}{:02x}", b.color.r, b.color.g, b.color.b));
        let stroke_w = border.map_or(0.0, |b| b.width_pt);
        let dash_attr = match border.map(|b| b.dash) {
            Some(DashKind::Dashed) => " stroke-dasharray=\"4,2\"",
            Some(DashKind::Dotted) => " stroke-dasharray=\"1.5,1.5\"",
            _ => "",
        };

        // 1. Custom vector geometry (`<a:custGeom>`).
        if let Some(cg) = child_ns(sp_pr, A_NS, "custGeom") {
            if let Some(xf) = child_ns(sp_pr, A_NS, "xfrm") {
                let sw = w_pt.max(1.0);
                let sh = h_pt.max(1.0);
                if let Some(path) = crate::smartart::custom_group_shape(
                    cg,
                    xf,
                    (0.0, 0.0, sw, sh),
                    fill_hex.as_deref(),
                    stroke_hex.as_deref(),
                    stroke_w,
                    dash_attr,
                ) {
                    let svg = format!(
                        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{sw:.3}\" height=\"{sh:.3}\" viewBox=\"0 0 {sw:.3} {sh:.3}\">{path}</svg>"
                    );
                    let id = self.intern_svg_bytes(svg.into_bytes());
                    return Some((id, 0.0, 0.0, sw, sh));
                }
            }
        }

        // 2. Preset geometric shapes (`line`, `straightConnector1`, `ellipse`, `roundRect`).
        let prst = child_ns(sp_pr, A_NS, "prstGeom").and_then(|g| g.attribute("prst"))?;
        match prst {
            "line" | "straightConnector1" => {
                let stroke = stroke_hex.as_deref().unwrap_or("#000000");
                let sw = stroke_w.max(0.5);
                let xf = child_ns(sp_pr, A_NS, "xfrm");
                let flip_h = xf.is_some_and(|x| matches!(x.attribute("flipH"), Some("1" | "true")));
                let flip_v = xf.is_some_and(|x| matches!(x.attribute("flipV"), Some("1" | "true")));
                let pad = (sw * 0.5).max(0.5);
                let box_w = w_pt.max(sw).max(1.0);
                let box_h = h_pt.max(sw).max(1.0);
                let (x1, y1, x2, y2) = if h_pt <= 1.0 {
                    (0.0, box_h * 0.5, box_w, box_h * 0.5)
                } else if w_pt <= 1.0 {
                    (box_w * 0.5, 0.0, box_w * 0.5, box_h)
                } else {
                    let (ax, bx) = if flip_h { (box_w - pad, pad) } else { (pad, box_w - pad) };
                    let (ay, by) = if flip_v { (box_h - pad, pad) } else { (pad, box_h - pad) };
                    (ax, ay, bx, by)
                };
                let svg = format!(
                    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{box_w:.3}\" height=\"{box_h:.3}\" viewBox=\"0 0 {box_w:.3} {box_h:.3}\"><line x1=\"{x1:.3}\" y1=\"{y1:.3}\" x2=\"{x2:.3}\" y2=\"{y2:.3}\" stroke=\"{stroke}\" stroke-width=\"{sw:.3}\"{dash_attr}/></svg>"
                );
                let id = self.intern_svg_bytes(svg.into_bytes());
                Some((id, 0.0, 0.0, box_w, box_h))
            }
            "ellipse" => {
                if fill_hex.is_none() && stroke_hex.is_none() {
                    return None;
                }
                let sw = w_pt.max(1.0);
                let sh = h_pt.max(1.0);
                let cx = sw * 0.5;
                let cy = sh * 0.5;
                let rx = (cx - stroke_w * 0.5).max(0.25);
                let ry = (cy - stroke_w * 0.5).max(0.25);
                let fill_attr = fill_hex.as_deref().unwrap_or("none");
                let stroke_attr = stroke_hex
                    .as_deref()
                    .map(|c| format!(" stroke=\"{c}\" stroke-width=\"{stroke_w:.3}\"{dash_attr}"))
                    .unwrap_or_default();
                let svg = format!(
                    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{sw:.3}\" height=\"{sh:.3}\" viewBox=\"0 0 {sw:.3} {sh:.3}\"><ellipse cx=\"{cx:.3}\" cy=\"{cy:.3}\" rx=\"{rx:.3}\" ry=\"{ry:.3}\" fill=\"{fill_attr}\"{stroke_attr}/></svg>"
                );
                let id = self.intern_svg_bytes(svg.into_bytes());
                Some((id, 0.0, 0.0, sw, sh))
            }
            "roundRect" => {
                if fill_hex.is_none() && stroke_hex.is_none() {
                    return None;
                }
                let sw = w_pt.max(1.0);
                let sh = h_pt.max(1.0);
                let r = (sw.min(sh) * 0.16667).max(1.0);
                let inset = stroke_w * 0.5;
                let rw = (sw - stroke_w).max(0.5);
                let rh = (sh - stroke_w).max(0.5);
                let fill_attr = fill_hex.as_deref().unwrap_or("none");
                let stroke_attr = stroke_hex
                    .as_deref()
                    .map(|c| format!(" stroke=\"{c}\" stroke-width=\"{stroke_w:.3}\"{dash_attr}"))
                    .unwrap_or_default();
                let svg = format!(
                    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{sw:.3}\" height=\"{sh:.3}\" viewBox=\"0 0 {sw:.3} {sh:.3}\"><rect x=\"{inset:.3}\" y=\"{inset:.3}\" width=\"{rw:.3}\" height=\"{rh:.3}\" rx=\"{r:.3}\" ry=\"{r:.3}\" fill=\"{fill_attr}\"{stroke_attr}/></svg>"
                );
                let id = self.intern_svg_bytes(svg.into_bytes());
                Some((id, 0.0, 0.0, sw, sh))
            }
            _ => None,
        }
    }

    fn extract_drawing(
        &mut self,
        drawing: Node,
        part_path: &str,
        rels: &HashMap<String, RelEntry>,
        avail_w: f64,
        inlines: &mut Vec<InlineIR>,
        anchored_images: &mut Vec<AnchoredImageIR>,
        anchored_textboxes: &mut Vec<AnchoredTextBoxIR>,
    ) {
        if let Some(inline) = child_ns(drawing, WP_NS, "inline") {
            let (raw_w, raw_h) = child_ns(inline, WP_NS, "extent")
                .map(|ex| {
                    (
                        ex.attribute("cx")
                            .and_then(|s| s.parse::<f64>().ok())
                            .map(|v| (v / 12_700.0).max(1.0))
                            .unwrap_or(0.0),
                        ex.attribute("cy")
                            .and_then(|s| s.parse::<f64>().ok())
                            .map(|v| (v / 12_700.0).max(1.0))
                            .unwrap_or(0.0),
                    )
                })
                .unwrap_or((0.0, 0.0));

            // ECMA-376 §20.4.2.8: explicit `<wp:extent>` on `<wp:inline>` is rendered at its
            // authored physical size in MS Word even when wider than the column margin box.
            let inline_cap_w = if raw_w > 0.5 {
                self.current_page_w_pt.max(avail_w) * 1.05
            } else {
                avail_w
            };

            let inline_in_table = inline.ancestors().any(|n| is_w(n, "tc"));
            let inline_in_hf = part_path.contains("header") || part_path.contains("footer");
            // ECMA-376 §20.4.2.6: `<wp:effectExtent>` reserves vertical room for visible drawing
            // strokes (`<a:ln>`) and effects (`<a:effectLst>`). Plain inline pictures without a
            // stroke or effect list often carry stale non-zero `effectExtent` attributes that MS
            // Word does not expand the body line box for.
            let inline_has_visual_effect = inline_in_hf
                || inline.descendants().any(|d| {
                    d.tag_name().namespace() == Some(A_NS)
                        && ((d.tag_name().name() == "effectLst"
                            && d.children().any(|c| c.is_element()))
                            || (d.tag_name().name() == "ln"
                                && d.children().any(|c| {
                                    c.is_element()
                                        && !(c.tag_name().namespace() == Some(A_NS)
                                            && c.tag_name().name() == "noFill")
                                })))
                });
            let inline_eff = if inline_in_table || !inline_has_visual_effect {
                None
            } else {
                child_ns(inline, WP_NS, "effectExtent")
            };
            let inline_eff_t = inline_eff
                .and_then(|e| e.attribute("t"))
                .and_then(|s| s.parse::<f64>().ok())
                .map(|v| (v / 12700.0).clamp(0.0, 36.0))
                .unwrap_or(0.0);
            let inline_eff_b = inline_eff
                .and_then(|e| e.attribute("b"))
                .and_then(|s| s.parse::<f64>().ok())
                .map(|v| (v / 12700.0).clamp(0.0, 36.0))
                .unwrap_or(0.0);

            if let Some((image_id, mut w_pt, mut h_pt)) =
                self.try_extract_diagram_or_chart(inline, part_path, rels, raw_w, raw_h, avail_w)
            {
                if w_pt > inline_cap_w && inline_cap_w > 10.0 {
                    let scale = inline_cap_w / w_pt;
                    w_pt = inline_cap_w;
                    h_pt *= scale;
                }
                inlines.push(InlineIR::InlineImage(InlineImageIR {
                    image_id,
                    width_pt: w_pt,
                    height_pt: h_pt,
                    orig_width_pt: w_pt,
                    orig_height_pt: h_pt,
                    rotation_deg: 0.0,
                    crop: None,
                    effect_top_pt: inline_eff_t,
                    effect_bottom_pt: inline_eff_b,
                    position_pt: 0.0,
                }));
                return;
            }

            let wpg_node = desc_ns(inline, A_NS, "graphicData")
                .and_then(|gd| gd.children().find(|c| c.is_element() && c.tag_name().name() == "wgp"));
            if let Some(wpg) = wpg_node {
                let mut w_pt = if raw_w > 0.5 { raw_w } else { avail_w.min(240.0) };
                let mut h_pt = if raw_h > 0.5 { raw_h } else { 72.0 };
                if w_pt > inline_cap_w && inline_cap_w > 10.0 {
                    let scale = inline_cap_w / w_pt;
                    w_pt = inline_cap_w;
                    h_pt *= scale;
                }
                let mut sub_imgs = Vec::new();
                let mut sub_txbxs = Vec::new();
                self.extract_wpg_group(
                    wpg,
                    0.0,
                    inline_eff_t,
                    w_pt,
                    h_pt,
                    AnchorRelH::Column,
                    AnchorRelV::Paragraph,
                    false,
                    0,
                    true,
                    WrapMode::None,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    part_path,
                    rels,
                    &mut sub_imgs,
                    &mut sub_txbxs,
                    0,
                );
                if !sub_imgs.is_empty() || !sub_txbxs.is_empty() {
                    inlines.push(InlineIR::InlineComposite(InlineCompositeIR {
                        width_pt: w_pt,
                        height_pt: h_pt + inline_eff_t + inline_eff_b,
                        images: sub_imgs,
                        textboxes: sub_txbxs,
                    }));
                }
                return;
            }

            if let Some((image_id, mut orig_w, mut orig_h, crop, rot_deg)) =
                self.extract_wp_graphic(inline, rels)
            {
                let has_rot = rot_deg.abs() > 0.05 && (rot_deg - 360.0).abs() > 0.05;
                let (mut w_pt, mut h_pt) = if has_rot {
                    let rad = rot_deg.to_radians();
                    let c = rad.cos().abs();
                    let s = rad.sin().abs();
                    (orig_w * c + orig_h * s, orig_w * s + orig_h * c)
                } else {
                    (orig_w, orig_h)
                };
                if w_pt > inline_cap_w && inline_cap_w > 10.0 {
                    let scale = inline_cap_w / w_pt;
                    w_pt = inline_cap_w;
                    h_pt *= scale;
                    orig_w *= scale;
                    orig_h *= scale;
                }
                inlines.push(InlineIR::InlineImage(InlineImageIR {
                    image_id,
                    width_pt: w_pt,
                    height_pt: h_pt,
                    orig_width_pt: orig_w,
                    orig_height_pt: orig_h,
                    rotation_deg: if has_rot { rot_deg } else { 0.0 },
                    crop,
                    effect_top_pt: inline_eff_t,
                    effect_bottom_pt: inline_eff_b,
                    position_pt: 0.0,
                }));
                return;
            }

            if let Some(wsp) = desc_ns(inline, A_NS, "graphicData")
                .and_then(|gd| gd.children().find(|c| c.is_element() && c.tag_name().name() == "wsp"))
            {
                let mut w_pt = if raw_w > 0.5 { raw_w } else { avail_w.min(180.0) };
                let mut h_pt = if raw_h > 0.5 { raw_h } else { 24.0 };
                if w_pt > inline_cap_w && inline_cap_w > 10.0 {
                    let scale = inline_cap_w / w_pt;
                    w_pt = inline_cap_w;
                    h_pt *= scale;
                }
                let (fill_color, border) =
                    parse_drawing_shape_appearance(wsp, &self.styles.theme.colors);
                let (inset_left_pt, inset_right_pt, inset_top_pt, inset_bottom_pt, v_align) =
                    parse_txbx_body_pr(wsp);
                let blocks = if let Some(txbx_content) = desc_ns(wsp, W_NS, "txbxContent") {
                    let inner_w = (w_pt - inset_left_pt - inset_right_pt).max(12.0);
                    self.extract_txbx_blocks(txbx_content, part_path, inner_w, fill_color)
                } else {
                    Vec::new()
                };
                if blocks.is_empty() {
                    if let Some((image_id, _, _, vw, vh)) =
                        self.try_render_wsp_vector_svg(wsp, w_pt, h_pt)
                    {
                        inlines.push(InlineIR::InlineImage(InlineImageIR {
                            image_id,
                            width_pt: vw,
                            height_pt: vh,
                            orig_width_pt: vw,
                            orig_height_pt: vh,
                            rotation_deg: 0.0,
                            crop: None,
                            effect_top_pt: inline_eff_t,
                            effect_bottom_pt: inline_eff_b,
                            position_pt: 0.0,
                        }));
                        return;
                    }
                }
                if !blocks.is_empty() || fill_color.is_some() || border.is_some() {
                    let mut sub_imgs = Vec::new();
                    let mut tb_fill = fill_color;
                    let mut tb_border = border;
                    if let Some((image_id, ox, oy, vw, vh)) =
                        self.try_render_wsp_vector_svg(wsp, w_pt, h_pt)
                    {
                        sub_imgs.push(AnchoredImageIR {
                            image_id,
                            width_pt: vw,
                            height_pt: vh,
                            offset_x_pt: ox,
                            offset_y_pt: oy,
                            h_align: None,
                            v_align: None,
                            rel_h: AnchorRelH::Column,
                            rel_v: AnchorRelV::Paragraph,
                            behind_doc: false,
                            relative_height: 0,
                            allow_overlap: true,
                            wrap_mode: WrapMode::None,
                            dist_left_pt: 0.0,
                            dist_right_pt: 0.0,
                            dist_top_pt: 0.0,
                            dist_bottom_pt: 0.0,
                            wrap_polygon: Vec::new(),
                            crop: None,
                            rotation_deg: 0.0,
                            after_page_break: false,
                        });
                        tb_fill = None;
                        tb_border = None;
                    }
                    let tb = AnchoredTextBoxIR {
                        width_pt: w_pt,
                        height_pt: h_pt,
                        offset_x_pt: 0.0,
                        offset_y_pt: 0.0,
                        h_align: None,
                        v_anchor_align: None,
                        rel_h: AnchorRelH::Column,
                        rel_v: AnchorRelV::Paragraph,
                        behind_doc: false,
                        relative_height: 1,
                        allow_overlap: true,
                        wrap_mode: WrapMode::None,
                        dist_left_pt: 0.0,
                        dist_right_pt: 0.0,
                        dist_top_pt: 0.0,
                        dist_bottom_pt: 0.0,
                        wrap_polygon: Vec::new(),
                        inset_left_pt,
                        inset_right_pt,
                        inset_top_pt,
                        inset_bottom_pt,
                        v_align,
                        fill_color: tb_fill,
                        border: tb_border,
                        blocks,
                        after_page_break: false,
                    };
                    inlines.push(InlineIR::InlineComposite(InlineCompositeIR {
                        width_pt: w_pt,
                        height_pt: h_pt,
                        images: sub_imgs,
                        textboxes: vec![tb],
                    }));
                }
            }
        } else if let Some(anchor) = child_ns(drawing, WP_NS, "anchor") {
            if matches!(anchor.attribute("hidden"), Some("1" | "true")) {
                return;
            }
            let behind_doc = matches!(anchor.attribute("behindDoc"), Some("1" | "true"));
            let relative_height = anchor
                .attribute("relativeHeight")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            let allow_overlap = !matches!(anchor.attribute("allowOverlap"), Some("0" | "false"));
            let (
                wrap_mode,
                dist_left_pt,
                dist_right_pt,
                dist_top_pt,
                dist_bottom_pt,
                wrap_polygon,
            ) = parse_anchor_wrap(anchor);

            let (raw_w, raw_h) = child_ns(anchor, WP_NS, "extent")
                .map(|ex| {
                    (
                        ex.attribute("cx")
                            .and_then(|s| s.parse::<f64>().ok())
                            .map(|v| (v / 12_700.0).max(1.0))
                            .unwrap_or(144.0),
                        ex.attribute("cy")
                            .and_then(|s| s.parse::<f64>().ok())
                            .map(|v| (v / 12_700.0).max(1.0))
                            .unwrap_or(36.0),
                    )
                })
                .unwrap_or((144.0, 36.0));

            if let Some((image_id, w_pt, h_pt)) =
                self.try_extract_diagram_or_chart(anchor, part_path, rels, raw_w, raw_h, avail_w)
            {
                let (rel_h, offset_x_pt, h_align) =
                    parse_anchor_pos_h(anchor, avail_w, self.current_page_w_pt, w_pt);
                let (rel_v, offset_y_pt, v_align) = parse_anchor_pos_v(
                    anchor,
                    self.current_page_h_pt,
                    self.current_mar_top_pt,
                    self.current_mar_bottom_pt,
                    h_pt,
                );
                anchored_images.push(AnchoredImageIR {
                    image_id,
                    width_pt: w_pt,
                    height_pt: h_pt,
                    offset_x_pt,
                    offset_y_pt,
                    h_align,
                    v_align,
                    rel_h,
                    rel_v,
                    behind_doc,
                    relative_height,
                    allow_overlap,
                    wrap_mode,
                    dist_left_pt,
                    dist_right_pt,
                    dist_top_pt,
                    dist_bottom_pt,
                    wrap_polygon,
                    crop: None,
                    rotation_deg: 0.0,
                    after_page_break: false,
                });
                return;
            }

            let wpg_node = desc_ns(anchor, A_NS, "graphicData")
                .and_then(|gd| gd.children().find(|c| c.is_element() && c.tag_name().name() == "wgp"));

            if let Some(wpg) = wpg_node {
                if child_ns(anchor, WP_NS, "extent").is_some() {
                    let w_pt = raw_w;
                    let h_pt = raw_h;
                    let (rel_h, offset_x_pt, h_align) =
                        parse_anchor_pos_h(anchor, avail_w, self.current_page_w_pt, w_pt);
                    let (rel_v, offset_y_pt, v_align) = parse_anchor_pos_v(
                        anchor,
                        self.current_page_h_pt,
                        self.current_mar_top_pt,
                        self.current_mar_bottom_pt,
                        h_pt,
                    );
                    let ref_w = match rel_h {
                        AnchorRelH::Page => self.current_page_w_pt,
                        _ => avail_w,
                    };
                    let base_x_pt = match h_align {
                        Some(ParaAlign::Center) => (ref_w - w_pt) * 0.5,
                        Some(ParaAlign::Right) => ref_w - w_pt,
                        _ => offset_x_pt,
                    };
                    let ref_h = match rel_v {
                        AnchorRelV::Page => self.current_page_h_pt,
                        _ => (self.current_page_h_pt
                            - self.current_mar_top_pt
                            - self.current_mar_bottom_pt)
                            .max(36.0),
                    };
                    let base_y_pt = match v_align {
                        Some(CellVAlign::Center) => (ref_h - h_pt) * 0.5,
                        Some(CellVAlign::Bottom) => ref_h - h_pt,
                        _ => offset_y_pt,
                    };
                    self.extract_wpg_group(
                        wpg,
                        base_x_pt,
                        base_y_pt,
                        w_pt,
                        h_pt,
                        rel_h,
                        rel_v,
                        behind_doc,
                        relative_height,
                        allow_overlap,
                        wrap_mode,
                        dist_left_pt,
                        dist_right_pt,
                        dist_top_pt,
                        dist_bottom_pt,
                        part_path,
                        rels,
                        anchored_images,
                        anchored_textboxes,
                        0,
                    );
                }
            } else if let Some(txbx_content) = desc_ns(anchor, W_NS, "txbxContent") {
                if let Some(extent) = child_ns(anchor, WP_NS, "extent") {
                    let w_pt = extent
                        .attribute("cx")
                        .and_then(|s| s.parse::<f64>().ok())
                        .map(|v| (v / 12_700.0).max(16.0))
                        .unwrap_or(144.0);
                    let h_pt = extent
                        .attribute("cy")
                        .and_then(|s| s.parse::<f64>().ok())
                        .map(|v| (v / 12_700.0).max(12.0))
                        .unwrap_or(36.0);
                    let (rel_h, offset_x_pt, h_align) =
                        parse_anchor_pos_h(anchor, avail_w, self.current_page_w_pt, w_pt);
                    let (rel_v, offset_y_pt, v_anchor_align) = parse_anchor_pos_v(
                        anchor,
                        self.current_page_h_pt,
                        self.current_mar_top_pt,
                        self.current_mar_bottom_pt,
                        h_pt,
                    );
                    let (inset_left_pt, inset_right_pt, inset_top_pt, inset_bottom_pt, v_align) =
                        parse_txbx_body_pr(anchor);
                    let (mut fill_color, mut border) =
                        parse_drawing_shape_appearance(anchor, &self.styles.theme.colors);
                    let orig_fill_color = fill_color;
                    if let Some(wsp) = desc_ns(anchor, A_NS, "graphicData")
                        .and_then(|gd| gd.children().find(|c| c.is_element() && c.tag_name().name() == "wsp"))
                    {
                        if let Some((image_id, ox, oy, vw, vh)) =
                            self.try_render_wsp_vector_svg(wsp, w_pt, h_pt)
                        {
                            anchored_images.push(AnchoredImageIR {
                                image_id,
                                width_pt: vw,
                                height_pt: vh,
                                offset_x_pt: offset_x_pt + ox,
                                offset_y_pt: offset_y_pt + oy,
                                h_align,
                                v_align: v_anchor_align,
                                rel_h,
                                rel_v,
                                behind_doc,
                                relative_height,
                                allow_overlap,
                                wrap_mode,
                                dist_left_pt,
                                dist_right_pt,
                                dist_top_pt,
                                dist_bottom_pt,
                                wrap_polygon: wrap_polygon.clone(),
                                crop: None,
                                rotation_deg: 0.0,
                                after_page_break: false,
                            });
                            fill_color = None;
                            border = None;
                        }
                    }
                    let inner_w = (w_pt - inset_left_pt - inset_right_pt).max(12.0);
                    let blocks = self.extract_txbx_blocks(txbx_content, part_path, inner_w, orig_fill_color);
                    if !blocks.is_empty() || fill_color.is_some() || border.is_some() {
                        anchored_textboxes.push(AnchoredTextBoxIR {
                            width_pt: w_pt,
                            height_pt: h_pt,
                            offset_x_pt,
                            offset_y_pt,
                            h_align,
                            v_anchor_align,
                            rel_h,
                            rel_v,
                            behind_doc,
                            relative_height: relative_height.saturating_add(1),
                            allow_overlap,
                            wrap_mode,
                            dist_left_pt,
                            dist_right_pt,
                            dist_top_pt,
                            dist_bottom_pt,
                            wrap_polygon,
                            inset_left_pt,
                            inset_right_pt,
                            inset_top_pt,
                            inset_bottom_pt,
                            v_align,
                            fill_color,
                            border,
                            blocks,
                            after_page_break: false,
                        });
                    }
                }
            } else if let Some((image_id, w_pt, h_pt, crop, rotation_deg)) = self.extract_wp_graphic(anchor, rels) {
                let (rel_h, offset_x_pt, h_align) =
                    parse_anchor_pos_h(anchor, avail_w, self.current_page_w_pt, w_pt);
                let (rel_v, offset_y_pt, v_align) = parse_anchor_pos_v(
                    anchor,
                    self.current_page_h_pt,
                    self.current_mar_top_pt,
                    self.current_mar_bottom_pt,
                    h_pt,
                );

                anchored_images.push(AnchoredImageIR {
                    image_id,
                    width_pt: w_pt,
                    height_pt: h_pt,
                    offset_x_pt,
                    offset_y_pt,
                    h_align,
                    v_align,
                    rel_h,
                    rel_v,
                    behind_doc,
                    relative_height,
                    allow_overlap,
                    wrap_mode,
                    dist_left_pt,
                    dist_right_pt,
                    dist_top_pt,
                    dist_bottom_pt,
                    wrap_polygon,
                    crop,
                    rotation_deg,
                    after_page_break: false,
                });
            } else if let Some(wsp) = desc_ns(anchor, A_NS, "graphicData")
                .and_then(|gd| gd.children().find(|c| c.is_element() && c.tag_name().name() == "wsp"))
            {
                let (w_pt, h_pt) = (raw_w.max(0.5), raw_h.max(0.5));
                let (rel_h, offset_x_pt, h_align) =
                    parse_anchor_pos_h(anchor, avail_w, self.current_page_w_pt, w_pt);
                let (rel_v, offset_y_pt, v_anchor_align) = parse_anchor_pos_v(
                    anchor,
                    self.current_page_h_pt,
                    self.current_mar_top_pt,
                    self.current_mar_bottom_pt,
                    h_pt,
                );
                if let Some((image_id, ox, oy, vw, vh)) =
                    self.try_render_wsp_vector_svg(wsp, w_pt, h_pt)
                {
                    anchored_images.push(AnchoredImageIR {
                        image_id,
                        width_pt: vw,
                        height_pt: vh,
                        offset_x_pt: offset_x_pt + ox,
                        offset_y_pt: offset_y_pt + oy,
                        h_align,
                        v_align: v_anchor_align,
                        rel_h,
                        rel_v,
                        behind_doc,
                        relative_height,
                        allow_overlap,
                        wrap_mode,
                        dist_left_pt,
                        dist_right_pt,
                        dist_top_pt,
                        dist_bottom_pt,
                        wrap_polygon,
                        crop: None,
                        rotation_deg: 0.0,
                        after_page_break: false,
                    });
                } else {
                    let (fill_color, border) =
                        parse_drawing_shape_appearance(wsp, &self.styles.theme.colors);
                    if fill_color.is_some() || border.is_some() {
                        anchored_textboxes.push(AnchoredTextBoxIR {
                            width_pt: w_pt,
                            height_pt: h_pt,
                            offset_x_pt,
                            offset_y_pt,
                            h_align,
                            v_anchor_align,
                            rel_h,
                            rel_v,
                            behind_doc,
                            relative_height,
                            allow_overlap,
                            wrap_mode,
                            dist_left_pt,
                            dist_right_pt,
                            dist_top_pt,
                            dist_bottom_pt,
                            wrap_polygon,
                            inset_left_pt: 0.0,
                            inset_right_pt: 0.0,
                            inset_top_pt: 0.0,
                            inset_bottom_pt: 0.0,
                            v_align: CellVAlign::Top,
                            fill_color,
                            border,
                            blocks: Vec::new(),
                            after_page_break: false,
                        });
                    }
                }
            }
        }
    }

    fn extract_txbx_blocks(
        &mut self,
        txbx_content: Node,
        part_path: &str,
        inner_w: f64,
        fill_color: Option<RgbColor>,
    ) -> Vec<BlockIR> {
        let in_hf = part_path.contains("header") || part_path.contains("footer");
        let is_dark = fill_color.is_some_and(|c| {
            let luma = 0.2126 * f64::from(c.r) + 0.7152 * f64::from(c.g) + 0.0722 * f64::from(c.b);
            luma < 110.0
        });
        let prev_dark = self.dark_bg_auto_white;
        self.dark_bg_auto_white = is_dark;
        let mut nodes = Vec::new();
        collect_story_elements(txbx_content, &mut nodes);
        let mut blocks = Vec::new();
        for n in nodes {
            if is_w(n, "p") {
                blocks.push(BlockIR::Paragraph(self.extract_paragraph(
                    n,
                    part_path,
                    in_hf,
                    None,
                    None,
                    inner_w,
                )));
            } else if is_w(n, "tbl") {
                blocks.push(BlockIR::Table(self.extract_table(
                    n,
                    part_path,
                    in_hf,
                    inner_w,
                )));
            }
        }
        self.dark_bg_auto_white = prev_dark;
        blocks
    }

    fn extract_wp_graphic(
        &mut self,
        wp_frame: Node,
        rels: &HashMap<String, RelEntry>,
    ) -> Option<(usize, f64, f64, Option<ImageCropRect>, f64)> {
        let extent = child_ns(wp_frame, WP_NS, "extent")?;
        let cx = extent.attribute("cx")?.parse::<f64>().ok()?;
        let cy = extent.attribute("cy")?.parse::<f64>().ok()?;
        let w_pt = (cx / 12_700.0).max(1.0);
        let h_pt = (cy / 12_700.0).max(1.0);

        let blip = desc_ns(wp_frame, A_NS, "blip")?;
        // Prefer vector `<asvg:svgBlip r:embed="..."/>` when present inside `<a:extLst>`.
        let svg_rid = child_ns(blip, A_NS, "extLst")
            .and_then(|ext| {
                desc_ns(ext, SVG_NS, "svgBlip")
                    .or_else(|| ext.descendants().find(|n| n.is_element() && n.tag_name().name() == "svgBlip"))
            })
            .and_then(|svg| attr_ns(svg, R_NS, "embed"));
        let (blip_gain, blip_bl, blip_gs) = extract_blip_tone(blip);
        let image_id = svg_rid
            .and_then(|rid| rels.get(rid).filter(|e| !e.external))
            .and_then(|entry| self.intern_image(&entry.target))
            .or_else(|| {
                let rid = attr_ns(blip, R_NS, "embed")?;
                let entry = rels.get(rid).filter(|e| !e.external)?;
                self.intern_image_with_tone(&entry.target, blip_gain, blip_bl, blip_gs)
            })?;

        let crop = blip
            .parent()
            .and_then(|bf| child_ns(bf, A_NS, "srcRect"))
            .and_then(parse_src_rect);
        let rotation_deg = desc_ns(wp_frame, A_NS, "xfrm")
            .and_then(|xf| xf.attribute("rot"))
            .and_then(|s| s.parse::<f64>().ok())
            .map(|r| (r / 60_000.0).rem_euclid(360.0))
            .unwrap_or(0.0);
        Some((image_id, w_pt, h_pt, crop, rotation_deg))
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_wpg_group(
        &mut self,
        group: Node,
        dst_x_pt: f64,
        dst_y_pt: f64,
        dst_w_pt: f64,
        dst_h_pt: f64,
        rel_h: AnchorRelH,
        rel_v: AnchorRelV,
        behind_doc: bool,
        relative_height: u32,
        allow_overlap: bool,
        wrap_mode: WrapMode,
        dist_left_pt: f64,
        dist_right_pt: f64,
        dist_top_pt: f64,
        dist_bottom_pt: f64,
        part_path: &str,
        rels: &HashMap<String, RelEntry>,
        anchored_images: &mut Vec<AnchoredImageIR>,
        anchored_textboxes: &mut Vec<AnchoredTextBoxIR>,
        depth: usize,
    ) {
        if depth > 8 {
            return;
        }
        let grp_xfrm = group
            .children()
            .find(|c| c.is_element() && c.tag_name().name() == "grpSpPr")
            .and_then(|pr| child_ns(pr, A_NS, "xfrm"));
        let (ch_x, ch_y) = grp_xfrm
            .and_then(|xf| child_ns(xf, A_NS, "chOff"))
            .map(|o| {
                (
                    o.attribute("x").and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
                    o.attribute("y").and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
                )
            })
            .unwrap_or((0.0, 0.0));
        let (ch_cx, ch_cy) = grp_xfrm
            .and_then(|xf| child_ns(xf, A_NS, "chExt"))
            .map(|e| {
                (
                    e.attribute("cx").and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
                    e.attribute("cy").and_then(|s| s.parse::<f64>().ok()).unwrap_or(0.0),
                )
            })
            .unwrap_or((0.0, 0.0));
        let sx = if ch_cx > 1.0 {
            dst_w_pt / ch_cx
        } else {
            1.0 / 12_700.0
        };
        let sy = if ch_cy > 1.0 {
            dst_h_pt / ch_cy
        } else {
            1.0 / 12_700.0
        };

        let parse_child_rect = |node: Node, pr_name: &str| -> Option<(f64, f64, f64, f64)> {
            let xfrm = node
                .children()
                .find(|c| c.is_element() && c.tag_name().name() == pr_name)
                .and_then(|pr| child_ns(pr, A_NS, "xfrm"))?;
            let off = child_ns(xfrm, A_NS, "off")?;
            let ext = child_ns(xfrm, A_NS, "ext")?;
            let ox = off.attribute("x")?.parse::<f64>().ok()?;
            let oy = off.attribute("y")?.parse::<f64>().ok()?;
            let ecx = ext.attribute("cx")?.parse::<f64>().ok()?;
            let ecy = ext.attribute("cy")?.parse::<f64>().ok()?;
            Some((
                dst_x_pt + (ox - ch_x) * sx,
                dst_y_pt + (oy - ch_y) * sy,
                (ecx * sx).max(0.5),
                (ecy * sy).max(0.5),
            ))
        };

        for (child_idx, ch) in group.children().filter(|c| c.is_element()).enumerate() {
            let z_order = relative_height.saturating_add(child_idx as u32);
            match ch.tag_name().name() {
                "grpSp" | "wgp" => {
                    let (nx, ny, nw, nh) = parse_child_rect(ch, "grpSpPr")
                        .unwrap_or((dst_x_pt, dst_y_pt, dst_w_pt, dst_h_pt));
                    self.extract_wpg_group(
                        ch,
                        nx,
                        ny,
                        nw,
                        nh,
                        rel_h,
                        rel_v,
                        behind_doc,
                        z_order,
                        allow_overlap,
                        wrap_mode,
                        dist_left_pt,
                        dist_right_pt,
                        dist_top_pt,
                        dist_bottom_pt,
                        part_path,
                        rels,
                        anchored_images,
                        anchored_textboxes,
                        depth + 1,
                    );
                }
                "pic" => {
                    let Some((px, py, pw, ph)) = parse_child_rect(ch, "spPr") else {
                        continue;
                    };
                    let Some(blip) = desc_ns(ch, A_NS, "blip") else {
                        continue;
                    };
                    let svg_rid = child_ns(blip, A_NS, "extLst")
                        .and_then(|ext| {
                            desc_ns(ext, SVG_NS, "svgBlip")
                                .or_else(|| ext.descendants().find(|n| n.is_element() && n.tag_name().name() == "svgBlip"))
                        })
                        .and_then(|svg| attr_ns(svg, R_NS, "embed"));
                    let (blip_gain, blip_bl, blip_gs) = extract_blip_tone(blip);
                    let Some(image_id) = svg_rid
                        .and_then(|rid| rels.get(rid).filter(|e| !e.external))
                        .and_then(|entry| self.intern_image(&entry.target))
                        .or_else(|| {
                            let rid = attr_ns(blip, R_NS, "embed")?;
                            let entry = rels.get(rid).filter(|e| !e.external)?;
                            self.intern_image_with_tone(&entry.target, blip_gain, blip_bl, blip_gs)
                        })
                    else {
                        continue;
                    };
                    let crop = blip
                        .parent()
                        .and_then(|bf| child_ns(bf, A_NS, "srcRect"))
                        .and_then(parse_src_rect);
                    let rot_deg = desc_ns(ch, A_NS, "xfrm")
                        .and_then(|xf| xf.attribute("rot"))
                        .and_then(|s| s.parse::<f64>().ok())
                        .map(|r| (r / 60_000.0).rem_euclid(360.0))
                        .unwrap_or(0.0);
                    anchored_images.push(AnchoredImageIR {
                        image_id,
                        width_pt: pw,
                        height_pt: ph,
                        offset_x_pt: px,
                        offset_y_pt: py,
                        h_align: None,
                        v_align: None,
                        rel_h,
                        rel_v,
                        behind_doc,
                        relative_height: z_order,
                        allow_overlap,
                        wrap_mode,
                        dist_left_pt,
                        dist_right_pt,
                        dist_top_pt,
                        dist_bottom_pt,
                        wrap_polygon: Vec::new(),
                        crop,
                        rotation_deg: rot_deg,
                        after_page_break: false,
                    });
                }
                "wsp" => {
                    let Some((tx, ty, tw, th)) = parse_child_rect(ch, "spPr") else {
                        continue;
                    };
                    let (mut fill_color, mut border) =
                        parse_drawing_shape_appearance(ch, &self.styles.theme.colors);
                    let (inset_left_pt, inset_right_pt, inset_top_pt, inset_bottom_pt, v_align) =
                        parse_txbx_body_pr(ch);
                    let blocks = if let Some(txbx_content) = desc_ns(ch, W_NS, "txbxContent") {
                        let inner_w = (tw - inset_left_pt - inset_right_pt).max(12.0);
                        self.extract_txbx_blocks(txbx_content, part_path, inner_w, fill_color)
                    } else {
                        Vec::new()
                    };
                    if let Some((image_id, ox, oy, vw, vh)) =
                        self.try_render_wsp_vector_svg(ch, tw, th)
                    {
                        anchored_images.push(AnchoredImageIR {
                            image_id,
                            width_pt: vw,
                            height_pt: vh,
                            offset_x_pt: tx + ox,
                            offset_y_pt: ty + oy,
                            h_align: None,
                            v_align: None,
                            rel_h,
                            rel_v,
                            behind_doc,
                            relative_height: z_order,
                            allow_overlap,
                            wrap_mode,
                            dist_left_pt,
                            dist_right_pt,
                            dist_top_pt,
                            dist_bottom_pt,
                            wrap_polygon: Vec::new(),
                            crop: None,
                            rotation_deg: 0.0,
                            after_page_break: false,
                        });
                        fill_color = None;
                        border = None;
                    }
                    if !blocks.is_empty() || fill_color.is_some() || border.is_some() {
                        anchored_textboxes.push(AnchoredTextBoxIR {
                            width_pt: tw,
                            height_pt: th,
                            offset_x_pt: tx,
                            offset_y_pt: ty,
                            h_align: None,
                            v_anchor_align: None,
                            rel_h,
                            rel_v,
                            behind_doc,
                            relative_height: z_order.saturating_add(1),
                            allow_overlap,
                            wrap_mode,
                            dist_left_pt,
                            dist_right_pt,
                            dist_top_pt,
                            dist_bottom_pt,
                            wrap_polygon: Vec::new(),
                            inset_left_pt,
                            inset_right_pt,
                            inset_top_pt,
                            inset_bottom_pt,
                            v_align,
                            fill_color,
                            border,
                            blocks,
                            after_page_break: false,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_vml_pict(
        &mut self,
        pict: Node,
        part_path: &str,
        rels: &HashMap<String, RelEntry>,
        avail_w: f64,
        inlines: &mut Vec<InlineIR>,
        anchored_images: &mut Vec<AnchoredImageIR>,
        anchored_textboxes: &mut Vec<AnchoredTextBoxIR>,
    ) {
        let mut handled_any = false;
        for (idx, ch) in pict.children().filter(|c| c.is_element()).enumerate() {
            let tag = ch.tag_name().name();
            if matches!(
                tag,
                "group" | "shape" | "rect" | "roundrect" | "oval" | "line"
            ) {
                handled_any = true;
                self.extract_vml_node(
                    ch,
                    part_path,
                    rels,
                    avail_w,
                    None,
                    idx as u32,
                    inlines,
                    anchored_images,
                    anchored_textboxes,
                    0,
                );
            }
        }
        if handled_any {
            return;
        }
        // Fallback for nested shapes wrapped inside non-standard VML containers.
        if let Some(imagedata) = desc_ns(pict, V_NS, "imagedata") {
            let rid = attr_ns(imagedata, R_NS, "id")
                .or_else(|| imagedata.attribute("id"))
                .unwrap_or("");
            if let Some(entry) = rels.get(rid).filter(|e| !e.external) {
                let (v_gain, v_bl, v_gs) = extract_vml_imagedata_tone(imagedata);
                if let Some(image_id) = self.intern_image_with_tone(&entry.target, v_gain, v_bl, v_gs) {
                    let style_attr = imagedata
                        .parent()
                        .and_then(|sh| sh.attribute("style"))
                        .unwrap_or("");
                    let orig_w = int_attr(Some(pict), "dxaOrig")
                        .filter(|&v| v > 0)
                        .map(|v| v as f64 / 20.0);
                    let orig_h = int_attr(Some(pict), "dyaOrig")
                        .filter(|&v| v > 0)
                        .map(|v| v as f64 / 20.0);
                    let (mut w_pt, mut h_pt) = parse_vml_size(style_attr)
                        .or_else(|| Some((orig_w?, orig_h?)))
                        .unwrap_or((120.0, 90.0));
                    if w_pt > avail_w && avail_w > 10.0 {
                        let scale = avail_w / w_pt;
                        w_pt = avail_w;
                        h_pt *= scale;
                    }
                    inlines.push(InlineIR::InlineImage(InlineImageIR {
                        image_id,
                        width_pt: w_pt,
                        height_pt: h_pt,
                        orig_width_pt: w_pt,
                        orig_height_pt: h_pt,
                        rotation_deg: 0.0,
                        crop: None,
                        effect_top_pt: 0.0,
                        effect_bottom_pt: 0.0,
                        position_pt: 0.0,
                    }));
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_vml_node(
        &mut self,
        node: Node,
        part_path: &str,
        rels: &HashMap<String, RelEntry>,
        avail_w: f64,
        parent_group: Option<(f64, f64, f64, f64, f64, f64, AnchorRelH, AnchorRelV, bool, WrapMode)>,
        z_order: u32,
        inlines: &mut Vec<InlineIR>,
        anchored_images: &mut Vec<AnchoredImageIR>,
        anchored_textboxes: &mut Vec<AnchoredTextBoxIR>,
        depth: usize,
    ) {
        if depth > 8 {
            return;
        }
        let tag = node.tag_name().name();
        let style_attr = node.attribute("style").unwrap_or("");
        if style_attr.to_ascii_lowercase().contains("visibility:hidden")
            || style_attr.to_ascii_lowercase().contains("display:none")
        {
            return;
        }

        if tag == "group" {
            let (ox, oy) = parse_vml_coord_pair(node.attribute("coordorigin")).unwrap_or((0.0, 0.0));
            let (cw, ch) = parse_vml_coord_pair(node.attribute("coordsize")).unwrap_or((1000.0, 1000.0));
            let is_abs = style_attr.to_ascii_lowercase().contains("position:absolute");
            let (gx, gy, gw, gh, rel_h, rel_v, behind_doc, wrap_mode, inline_box) =
                if let Some((px, py, pox, poy, psx, psy, prh, prv, pbeh, pwrap)) = parent_group {
                    let lx = parse_vml_style_number(style_attr, "left")
                        .or_else(|| parse_vml_style_number(style_attr, "margin-left"))
                        .unwrap_or(pox);
                    let ly = parse_vml_style_number(style_attr, "top")
                        .or_else(|| parse_vml_style_number(style_attr, "margin-top"))
                        .unwrap_or(poy);
                    let lw = parse_vml_style_number(style_attr, "width").unwrap_or(cw);
                    let lh = parse_vml_style_number(style_attr, "height").unwrap_or(ch);
                    (
                        px + (lx - pox) * psx,
                        py + (ly - poy) * psy,
                        (lw * psx).max(1.0),
                        (lh * psy).max(1.0),
                        prh,
                        prv,
                        pbeh,
                        pwrap,
                        false,
                    )
                } else {
                    let (mut w_pt, mut h_pt) = parse_vml_size(style_attr).unwrap_or((avail_w.min(240.0), 72.0));
                    if !is_abs && w_pt > avail_w && avail_w > 10.0 {
                        let sc = avail_w / w_pt;
                        w_pt = avail_w;
                        h_pt *= sc;
                    }
                    let (rh, off_x, _ha, rv, off_y, _va) = parse_vml_position(style_attr, avail_w, w_pt);
                    let beh = style_attr.contains("z-index:-");
                    let wm = parse_vml_wrap_mode(node);
                    (
                        if is_abs { off_x } else { 0.0 },
                        if is_abs { off_y } else { 0.0 },
                        w_pt,
                        h_pt,
                        rh,
                        rv,
                        beh,
                        wm,
                        !is_abs,
                    )
                };
            let sx = if cw.abs() > 1e-3 { gw / cw } else { 1.0 };
            let sy = if ch.abs() > 1e-3 { gh / ch } else { 1.0 };
            let gctx = Some((gx, gy, ox, oy, sx, sy, rel_h, rel_v, behind_doc, wrap_mode));
            if inline_box {
                let mut sub_imgs = Vec::new();
                let mut sub_txbxs = Vec::new();
                let mut dummy_inlines = Vec::new();
                for (ci, child) in node.children().filter(|c| c.is_element()).enumerate() {
                    let ctag = child.tag_name().name();
                    if matches!(ctag, "group" | "shape" | "rect" | "roundrect" | "oval" | "line") {
                        self.extract_vml_node(
                            child,
                            part_path,
                            rels,
                            gw,
                            gctx,
                            z_order.saturating_add(ci as u32),
                            &mut dummy_inlines,
                            &mut sub_imgs,
                            &mut sub_txbxs,
                            depth + 1,
                        );
                    }
                }
                if !sub_imgs.is_empty() || !sub_txbxs.is_empty() {
                    inlines.push(InlineIR::InlineComposite(InlineCompositeIR {
                        width_pt: gw,
                        height_pt: gh,
                        images: sub_imgs,
                        textboxes: sub_txbxs,
                    }));
                }
            } else {
                for (ci, child) in node.children().filter(|c| c.is_element()).enumerate() {
                    let ctag = child.tag_name().name();
                    if matches!(ctag, "group" | "shape" | "rect" | "roundrect" | "oval" | "line") {
                        self.extract_vml_node(
                            child,
                            part_path,
                            rels,
                            avail_w,
                            gctx,
                            z_order.saturating_add(ci as u32),
                            inlines,
                            anchored_images,
                            anchored_textboxes,
                            depth + 1,
                        );
                    }
                }
            }
            return;
        }

        if tag == "line" {
            let (fx, fy) = parse_vml_point(node.attribute("from"), parent_group.is_some()).unwrap_or((0.0, 0.0));
            let (tx, ty) = parse_vml_point(node.attribute("to"), parent_group.is_some()).unwrap_or((72.0, 0.0));
            let (_, border) = parse_vml_shape_appearance(node);
            let stroke_col = border.map_or(RgbColor::BLACK, |b| b.color);
            let stroke_w = border.map_or(0.75, |b| b.width_pt).max(0.5);
            let dash_attr = match border.map(|b| b.dash) {
                Some(DashKind::Dashed) => " stroke-dasharray=\"4,2\"",
                Some(DashKind::Dotted) => " stroke-dasharray=\"1.5,1.5\"",
                _ => "",
            };
            let (x1, y1, x2, y2, rel_h, rel_v, behind_doc, wrap_mode, is_abs) =
                if let Some((px, py, pox, poy, psx, psy, prh, prv, pbeh, pwrap)) = parent_group {
                    (
                        px + (fx - pox) * psx,
                        py + (fy - poy) * psy,
                        px + (tx - pox) * psx,
                        py + (ty - poy) * psy,
                        prh,
                        prv,
                        pbeh,
                        pwrap,
                        true,
                    )
                } else {
                    let is_abs = style_attr.to_ascii_lowercase().contains("position:absolute");
                    let (rh, off_x, _ha, rv, off_y, _va) = parse_vml_position(style_attr, avail_w, (tx - fx).abs().max(1.0));
                    let beh = style_attr.contains("z-index:-");
                    let wm = parse_vml_wrap_mode(node);
                    (off_x + fx, off_y + fy, off_x + tx, off_y + ty, rh, rv, beh, wm, is_abs)
                };
            let min_x = x1.min(x2);
            let min_y = y1.min(y2);
            let pad = (stroke_w * 0.5).max(0.5);
            let bw = ((x2 - x1).abs() + stroke_w).max(1.0);
            let bh = ((y2 - y1).abs() + stroke_w).max(1.0);
            let lx1 = x1 - min_x + pad;
            let ly1 = y1 - min_y + pad;
            let lx2 = x2 - min_x + pad;
            let ly2 = y2 - min_y + pad;
            let stroke_hex = format!("#{:02x}{:02x}{:02x}", stroke_col.r, stroke_col.g, stroke_col.b);
            let svg = format!(
                "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{bw:.3}\" height=\"{bh:.3}\" viewBox=\"0 0 {bw:.3} {bh:.3}\"><line x1=\"{lx1:.3}\" y1=\"{ly1:.3}\" x2=\"{lx2:.3}\" y2=\"{ly2:.3}\" stroke=\"{stroke_hex}\" stroke-width=\"{stroke_w:.3}\"{dash_attr}/></svg>"
            );
            let image_id = self.intern_svg_bytes(svg.into_bytes());
            if is_abs {
                anchored_images.push(AnchoredImageIR {
                    image_id,
                    width_pt: bw,
                    height_pt: bh,
                    offset_x_pt: min_x - pad,
                    offset_y_pt: min_y - pad,
                    h_align: None,
                    v_align: None,
                    rel_h,
                    rel_v,
                    behind_doc,
                    relative_height: z_order,
                    allow_overlap: true,
                    wrap_mode,
                    dist_left_pt: 0.0,
                    dist_right_pt: 0.0,
                    dist_top_pt: 0.0,
                    dist_bottom_pt: 0.0,
                    wrap_polygon: Vec::new(),
                    crop: None,
                    rotation_deg: 0.0,
                    after_page_break: false,
                });
            } else {
                inlines.push(InlineIR::InlineImage(InlineImageIR {
                    image_id,
                    width_pt: bw,
                    height_pt: bh,
                    orig_width_pt: bw,
                    orig_height_pt: bh,
                    rotation_deg: 0.0,
                    crop: None,
                    effect_top_pt: 0.0,
                    effect_bottom_pt: 0.0,
                    position_pt: 0.0,
                }));
            }
            return;
        }

        // `shape` / `rect` / `roundrect` / `oval`: compute bounding box & positioning.
        let is_abs = parent_group.is_some()
            || style_attr.to_ascii_lowercase().contains("position:absolute");
        let (off_x, off_y, w_pt, h_pt, rel_h, rel_v, h_align, v_align, behind_doc, wrap_mode) =
            if let Some((px, py, pox, poy, psx, psy, prh, prv, pbeh, pwrap)) = parent_group {
                let lx = parse_vml_style_number(style_attr, "left")
                    .or_else(|| parse_vml_style_number(style_attr, "margin-left"))
                    .unwrap_or(pox);
                let ly = parse_vml_style_number(style_attr, "top")
                    .or_else(|| parse_vml_style_number(style_attr, "margin-top"))
                    .unwrap_or(poy);
                let lw = parse_vml_style_number(style_attr, "width").unwrap_or(100.0);
                let lh = parse_vml_style_number(style_attr, "height").unwrap_or(20.0);
                (
                    px + (lx - pox) * psx,
                    py + (ly - poy) * psy,
                    (lw * psx).max(1.0),
                    (lh * psy).max(1.0),
                    prh,
                    prv,
                    None,
                    None,
                    pbeh,
                    pwrap,
                )
            } else {
                let (w, h) = parse_vml_size(style_attr).unwrap_or((avail_w.min(240.0), 36.0));
                let (rh, ox, ha, rv, oy, va) = parse_vml_position(style_attr, avail_w, w);
                let beh = style_attr.contains("z-index:-");
                let wm = parse_vml_wrap_mode(node);
                (ox, oy, w, h, rh, rv, ha, va, beh, wm)
            };

        if let Some(txbx_content) = desc_ns(node, W_NS, "txbxContent") {
            let (fill_color, border) = parse_vml_shape_appearance(node);
            let (il, ir, it, ib) = parse_vml_textbox_inset(node);
            let blocks = self.extract_txbx_blocks(txbx_content, part_path, (w_pt - il - ir).max(12.0), fill_color);
            if !blocks.is_empty() || fill_color.is_some() || border.is_some() {
                let tb = AnchoredTextBoxIR {
                    width_pt: w_pt,
                    height_pt: h_pt,
                    offset_x_pt: if is_abs { off_x } else { 0.0 },
                    offset_y_pt: if is_abs { off_y } else { 0.0 },
                    h_align: if is_abs { h_align } else { None },
                    v_anchor_align: if is_abs { v_align } else { None },
                    rel_h,
                    rel_v,
                    behind_doc,
                    relative_height: z_order,
                    allow_overlap: true,
                    wrap_mode,
                    dist_left_pt: if parent_group.is_some() { 0.0 } else { 9.0 },
                    dist_right_pt: if parent_group.is_some() { 0.0 } else { 9.0 },
                    dist_top_pt: 0.0,
                    dist_bottom_pt: 0.0,
                    wrap_polygon: Vec::new(),
                    inset_left_pt: il,
                    inset_right_pt: ir,
                    inset_top_pt: it,
                    inset_bottom_pt: ib,
                    v_align: CellVAlign::Top,
                    fill_color,
                    border,
                    blocks,
                    after_page_break: false,
                };
                if is_abs {
                    anchored_textboxes.push(tb);
                } else {
                    inlines.push(InlineIR::InlineComposite(InlineCompositeIR {
                        width_pt: w_pt,
                        height_pt: h_pt,
                        images: Vec::new(),
                        textboxes: vec![tb],
                    }));
                }
            }
            return;
        }

        if let Some(textpath) = desc_ns(node, V_NS, "textpath") {
            let text_str = textpath.attribute("string").unwrap_or("").trim();
            if !text_str.is_empty() {
                if let Some((svg_bytes, box_w, box_h, v_align_opt, dx_center, dy_center, rot_deg)) =
                    build_vml_textpath_svg(node, textpath, style_attr, w_pt, h_pt)
                {
                    let image_id = self.intern_svg_bytes(svg_bytes);
                    let wm_behind = behind_doc
                        || style_attr.to_ascii_lowercase().contains("z-index:-")
                        || node.attribute("id").is_some_and(|id| {
                            id.to_ascii_lowercase().contains("watermark")
                        });
                    let eff_off_x = if h_align == Some(ParaAlign::Center) {
                        dx_center
                    } else {
                        off_x
                    };
                    let eff_off_y = if v_align_opt == Some(CellVAlign::Center) {
                        dy_center
                    } else {
                        off_y
                    };
                    if is_abs {
                        anchored_images.push(AnchoredImageIR {
                            image_id,
                            width_pt: box_w,
                            height_pt: box_h,
                            offset_x_pt: eff_off_x,
                            offset_y_pt: eff_off_y,
                            h_align,
                            v_align: v_align_opt,
                            rel_h,
                            rel_v,
                            behind_doc: wm_behind,
                            relative_height: z_order,
                            allow_overlap: true,
                            wrap_mode: WrapMode::None,
                            dist_left_pt: 0.0,
                            dist_right_pt: 0.0,
                            dist_top_pt: 0.0,
                            dist_bottom_pt: 0.0,
                            wrap_polygon: Vec::new(),
                            crop: None,
                            rotation_deg: rot_deg,
                            after_page_break: false,
                        });
                    } else {
                        inlines.push(InlineIR::InlineImage(InlineImageIR {
                            image_id,
                            width_pt: box_w,
                            height_pt: box_h,
                            orig_width_pt: box_w,
                            orig_height_pt: box_h,
                            rotation_deg: 0.0,
                            crop: None,
                            effect_top_pt: 0.0,
                            effect_bottom_pt: 0.0,
                            position_pt: 0.0,
                        }));
                    }
                    return;
                }
            }
        }

        if let Some(imagedata) = desc_ns(node, V_NS, "imagedata") {
            let rid = attr_ns(imagedata, R_NS, "id")
                .or_else(|| imagedata.attribute("id"))
                .unwrap_or("");
            if let Some(entry) = rels.get(rid).filter(|e| !e.external) {
                let (v_gain, v_bl, v_gs) = extract_vml_imagedata_tone(imagedata);
                if let Some(image_id) = self.intern_image_with_tone(&entry.target, v_gain, v_bl, v_gs) {
                    if is_abs {
                        anchored_images.push(AnchoredImageIR {
                            image_id,
                            width_pt: w_pt,
                            height_pt: h_pt,
                            offset_x_pt: off_x,
                            offset_y_pt: off_y,
                            h_align,
                            v_align,
                            rel_h,
                            rel_v,
                            behind_doc,
                            relative_height: z_order,
                            allow_overlap: true,
                            wrap_mode,
                            dist_left_pt: 0.0,
                            dist_right_pt: 0.0,
                            dist_top_pt: 0.0,
                            dist_bottom_pt: 0.0,
                            wrap_polygon: Vec::new(),
                            crop: None,
                            rotation_deg: 0.0,
                            after_page_break: false,
                        });
                    } else {
                        let (mut iw, mut ih) = (w_pt, h_pt);
                        if iw > avail_w && avail_w > 10.0 {
                            let scale = avail_w / iw;
                            iw = avail_w;
                            ih *= scale;
                        }
                        inlines.push(InlineIR::InlineImage(InlineImageIR {
                            image_id,
                            width_pt: iw,
                            height_pt: ih,
                            orig_width_pt: iw,
                            orig_height_pt: ih,
                            rotation_deg: 0.0,
                            crop: None,
                            effect_top_pt: 0.0,
                            effect_bottom_pt: 0.0,
                            position_pt: 0.0,
                        }));
                    }
                }
            }
            return;
        }

        // Pure filled/stroked VML graphic (`rect`, `roundrect`, `oval`, `shape`).
        let (fill_color, border) = parse_vml_shape_appearance(node);
        if fill_color.is_some() || border.is_some() {
            if tag == "oval" || tag == "roundrect" {
                let fill_attr = fill_color
                    .map(|c| format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b))
                    .unwrap_or_else(|| "none".to_string());
                let stroke_w = border.map_or(0.0, |b| b.width_pt);
                let stroke_attr = border
                    .map(|b| {
                        format!(
                            " stroke=\"#{:02x}{:02x}{:02x}\" stroke-width=\"{:.3}\"",
                            b.color.r, b.color.g, b.color.b, b.width_pt
                        )
                    })
                    .unwrap_or_default();
                let elem = if tag == "oval" {
                    let cx = w_pt * 0.5;
                    let cy = h_pt * 0.5;
                    let rx = (cx - stroke_w * 0.5).max(0.25);
                    let ry = (cy - stroke_w * 0.5).max(0.25);
                    format!(
                        "<ellipse cx=\"{cx:.3}\" cy=\"{cy:.3}\" rx=\"{rx:.3}\" ry=\"{ry:.3}\" fill=\"{fill_attr}\"{stroke_attr}/>"
                    )
                } else {
                    let r = (w_pt.min(h_pt) * 0.16667).max(1.0);
                    let ins = stroke_w * 0.5;
                    let rw = (w_pt - stroke_w).max(0.5);
                    let rh = (h_pt - stroke_w).max(0.5);
                    format!(
                        "<rect x=\"{ins:.3}\" y=\"{ins:.3}\" width=\"{rw:.3}\" height=\"{rh:.3}\" rx=\"{r:.3}\" ry=\"{r:.3}\" fill=\"{fill_attr}\"{stroke_attr}/>"
                    )
                };
                let svg = format!(
                    "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w_pt:.3}\" height=\"{h_pt:.3}\" viewBox=\"0 0 {w_pt:.3} {h_pt:.3}\">{elem}</svg>"
                );
                let image_id = self.intern_svg_bytes(svg.into_bytes());
                if is_abs {
                    anchored_images.push(AnchoredImageIR {
                        image_id,
                        width_pt: w_pt,
                        height_pt: h_pt,
                        offset_x_pt: off_x,
                        offset_y_pt: off_y,
                        h_align,
                        v_align: None,
                        rel_h,
                        rel_v,
                        behind_doc,
                        relative_height: z_order,
                        allow_overlap: true,
                        wrap_mode,
                        dist_left_pt: 0.0,
                        dist_right_pt: 0.0,
                        dist_top_pt: 0.0,
                        dist_bottom_pt: 0.0,
                        wrap_polygon: Vec::new(),
                        crop: None,
                        rotation_deg: 0.0,
                        after_page_break: false,
                    });
                } else {
                    inlines.push(InlineIR::InlineImage(InlineImageIR {
                        image_id,
                        width_pt: w_pt,
                        height_pt: h_pt,
                        orig_width_pt: w_pt,
                        orig_height_pt: h_pt,
                        rotation_deg: 0.0,
                        crop: None,
                        effect_top_pt: 0.0,
                        effect_bottom_pt: 0.0,
                        position_pt: 0.0,
                    }));
                }
            } else {
                let tb = AnchoredTextBoxIR {
                    width_pt: w_pt,
                    height_pt: h_pt,
                    offset_x_pt: if is_abs { off_x } else { 0.0 },
                    offset_y_pt: if is_abs { off_y } else { 0.0 },
                    h_align: if is_abs { h_align } else { None },
                    v_anchor_align: if is_abs { v_align } else { None },
                    rel_h,
                    rel_v,
                    behind_doc,
                    relative_height: z_order,
                    allow_overlap: true,
                    wrap_mode,
                    dist_left_pt: 0.0,
                    dist_right_pt: 0.0,
                    dist_top_pt: 0.0,
                    dist_bottom_pt: 0.0,
                    wrap_polygon: Vec::new(),
                    inset_left_pt: 0.0,
                    inset_right_pt: 0.0,
                    inset_top_pt: 0.0,
                    inset_bottom_pt: 0.0,
                    v_align: CellVAlign::Top,
                    fill_color,
                    border,
                    blocks: Vec::new(),
                    after_page_break: false,
                };
                if is_abs {
                    anchored_textboxes.push(tb);
                } else {
                    inlines.push(InlineIR::InlineComposite(InlineCompositeIR {
                        width_pt: w_pt,
                        height_pt: h_pt,
                        images: Vec::new(),
                        textboxes: vec![tb],
                    }));
                }
            }
        }
    }

    fn extract_table(
        &mut self,
        tbl_el: Node,
        part_path: &str,
        in_hf: bool,
        avail_w: f64,
    ) -> TableIR {
        let tbl_pr = child_w(tbl_el, "tblPr");
        let cell_frame_pr = tbl_el
            .descendants()
            .find(|n| is_w(*n, "framePr") && !n.ancestors().any(|a| is_w(a, "pPrChange")))
            .map(parse_frame_pr_node);
        let has_cell_frame_pr = cell_frame_pr.is_some();
        let bidi_visual = tbl_pr
            .and_then(|pr| child_w(pr, "bidiVisual"))
            .is_some_and(|el| onoff(Some(el), true));
        let (tbl_style_id, style_chain) = self.styles.resolve_table_style_chain(tbl_el);

        // Resolve table-level borders and cell margins from style chain + direct `tblPr`.
        let default_side_margin = if self.styles.uses_template_defaults
            || (tbl_style_id.is_none() && !self.styles.styles_by_id.is_empty())
        {
            0.0
        } else {
            5.4
        };
        let mut tbl_borders: HashMap<String, BorderDef> = HashMap::new();
        let mut tbl_mar_map: HashMap<String, f64> = HashMap::from([
            ("top".to_string(), 0.0),
            ("bottom".to_string(), 0.0),
            ("left".to_string(), default_side_margin),
            ("right".to_string(), default_side_margin),
        ]);
        let mut tbl_align_str: Option<String> = None;
        for st in &style_chain {
            for (k, v) in &st.tbl_borders {
                tbl_borders.insert(k.clone(), v.clone());
            }
            for (k, v) in &st.tbl_mar {
                tbl_mar_map.insert(k.clone(), *v);
            }
            if let Some(ref al) = st.tbl_align {
                tbl_align_str = Some(al.clone());
            }
        }
        let mut has_explicit_tbl_v_mar = false;
        let mut has_direct_tbl_left_mar = false;
        if let Some(pr) = tbl_pr {
            for (k, v) in extract_borders(child_w(pr, "tblBorders"), &self.styles.theme.colors) {
                tbl_borders.insert(k, v);
            }
            if let Some(tm_node) = child_w(pr, "tblCellMar") {
                has_direct_tbl_left_mar =
                    child_w(tm_node, "left").is_some() || child_w(tm_node, "start").is_some();
            }
            let direct_tbl_mar = extract_cell_mar(child_w(pr, "tblCellMar"));
            if direct_tbl_mar.contains_key("top") || direct_tbl_mar.contains_key("bottom") {
                has_explicit_tbl_v_mar = true;
            }
            for (k, v) in direct_tbl_mar {
                tbl_mar_map.insert(k, v);
            }
            if let Some(jc) = child_w(pr, "jc").and_then(|n| attr_w(n, "val")) {
                tbl_align_str = Some(jc.to_string());
            }
        }
        for st in &style_chain {
            if st.tc_mar.contains_key("top") || st.tc_mar.contains_key("bottom") {
                has_explicit_tbl_v_mar = true;
            }
            for (k, v) in &st.tc_mar {
                tbl_mar_map.insert(k.clone(), *v);
            }
        }

        let default_cell_margins = CellMargins {
            top_pt: tbl_mar_map.get("top").copied().unwrap_or(0.0),
            bottom_pt: tbl_mar_map.get("bottom").copied().unwrap_or(0.0),
            left_pt: tbl_mar_map.get("left").copied().unwrap_or(default_side_margin),
            right_pt: tbl_mar_map.get("right").copied().unwrap_or(default_side_margin),
        };

        let align = parse_table_align(tbl_align_str.as_deref());

        let indent_pt = tbl_pr
            .and_then(|pr| child_w(pr, "tblInd"))
            .and_then(|ind| parse_signed_table_measure_pt(ind, avail_w))
            .unwrap_or(0.0);

        let floating = parse_floating_table_pr(tbl_pr);

        let tbl_cell_spacing_el = tbl_pr.and_then(|pr| child_w(pr, "tblCellSpacing"));
        let has_explicit_cell_spacing = tbl_cell_spacing_el.is_some();
        let cell_spacing_pt = tbl_cell_spacing_el
            .and_then(|cs| parse_table_width_spec(Some(cs)).resolve(avail_w))
            .unwrap_or(0.0);

        let mut tr_nodes = Vec::new();
        collect_table_rows(tbl_el, &mut tr_nodes);

        let first_tbl_pr_ex = tr_nodes.first().and_then(|r| child_w(*r, "tblPrEx"));
        let is_fixed_layout = tbl_pr
            .and_then(|pr| child_w(pr, "tblLayout"))
            .and_then(|n| attr_w(n, "type"))
            .is_some_and(|t| t.eq_ignore_ascii_case("fixed"))
            || first_tbl_pr_ex
                .and_then(|pr| child_w(pr, "tblLayout"))
                .and_then(|n| attr_w(n, "type"))
                .is_some_and(|t| t.eq_ignore_ascii_case("fixed"));

        let tbl_w_node = first_tbl_pr_ex
            .and_then(|pr| child_w(pr, "tblW"))
            .or_else(|| tbl_pr.and_then(|pr| child_w(pr, "tblW")));
        let tbl_width = parse_table_width_spec(tbl_w_node);
        let explicit_tbl_w_pt = tbl_width.resolve(avail_w);

        let mut raw_grid_cols: Vec<f64> = child_w(tbl_el, "tblGrid")
            .map(|g| {
                g.children()
                    .filter(|c| is_w(*c, "gridCol"))
                    .map(|c| parse_ooxml_measure_pt(c, "w").unwrap_or(0.0).max(0.0))
                    .collect()
            })
            .unwrap_or_default();

        let cached_cols = raw_grid_cols.len();
        let max_cols = count_max_table_columns(&tr_nodes, cached_cols).max(cached_cols);
        // In All Markup, deleted columns (`<w:cellDel/>`) remain visible in rows while the
        // current `<w:tblGrid>` lists only surviving columns; fall back to `<w:tblGridChange>`
        // when it matches the expanded row column count.
        if max_cols > raw_grid_cols.len() {
            if let Some(prev_cols) = child_w(tbl_el, "tblGrid")
                .and_then(|g| child_w(g, "tblGridChange"))
                .and_then(|chg| child_w(chg, "tblGrid"))
                .map(|g| {
                    g.children()
                        .filter(|c| is_w(*c, "gridCol"))
                        .map(|c| parse_ooxml_measure_pt(c, "w").unwrap_or(0.0).max(0.0))
                        .collect::<Vec<f64>>()
                })
                .filter(|cols| cols.len() == max_cols)
            {
                raw_grid_cols = prev_cols;
            }
        }

        let tbl_box_borders = BoxBorders {
            top: tbl_borders.get("top").and_then(convert_border_def),
            bottom: tbl_borders.get("bottom").and_then(convert_border_def),
            left: tbl_borders.get("left").and_then(convert_border_def),
            right: tbl_borders.get("right").and_then(convert_border_def),
            between: None,
        };
        let inside_h = tbl_borders.get("insideH").and_then(convert_border_def);
        let inside_v = tbl_borders.get("insideV").and_then(convert_border_def);

        if max_cols == 0 || tr_nodes.is_empty() {
            return TableIR {
                align,
                bidi_visual,
                indent_pt,
                floating,
                has_cell_frame_pr,
                cell_frame_pr,
                tbl_width,
                grid_cols_pt: raw_grid_cols,
                col_widths_pt: Vec::new(),
                is_fixed_layout,
                legacy_start_only_left_overhang: false,
                cell_spacing_pt,
                has_explicit_cell_spacing,
                default_cell_margins,
                tbl_borders: tbl_box_borders,
                inside_h,
                inside_v,
                rows: Vec::new(),
            };
        }

        let mut grid_cols = raw_grid_cols.clone();
        if grid_cols.len() < max_cols {
            grid_cols.resize(max_cols, 0.0);
        }

        // Compute preliminary column widths for nested inline extraction; final Word AutoFit
        // re-resolves all column widths with exact font shaping metrics in `table_layout.rs`.
        fill_column_widths_from_cells(&tr_nodes, &mut grid_cols, explicit_tbl_w_pt, avail_w);

        let is_body_story_table = part_path == "word/document.xml"
            && !in_hf
            && !self.in_endnote_body
            && !tbl_el
                .ancestors()
                .any(|n| is_w(n, "txbxContent") || is_w(n, "tc"));
        let num_rows = tr_nodes.len();
        let tbl_look = parse_tbl_look(tbl_pr);
        let mut rows = Vec::with_capacity(num_rows);
        let mut revised_cont_rows: Vec<Vec<bool>> = Vec::with_capacity(num_rows);

        for (row_idx, &tr) in tr_nodes.iter().enumerate() {
            let tr_pr = child_w(tr, "trPr");
            let row_tbl_pr_ex = child_w(tr, "tblPrEx");
            let is_header = tr_pr
                .and_then(|pr| child_w(pr, "tblHeader"))
                .is_some_and(|n| onoff(Some(n), true));
            let cant_split = tr_pr
                .and_then(|pr| child_w(pr, "cantSplit"))
                .is_some_and(|n| onoff(Some(n), true));
            let height_rule = tr_pr
                .and_then(|pr| child_w(pr, "trHeight"))
                .and_then(|h| {
                    let val_pt = parse_ooxml_measure_pt(h, "val")?.max(0.0);
                    match attr_w(h, "hRule").unwrap_or("atLeast") {
                        "exact" => Some(RowHeightRule::Exact(val_pt)),
                        "auto" => Some(RowHeightRule::Auto),
                        _ => Some(RowHeightRule::AtLeast(val_pt)),
                    }
                })
                .unwrap_or(RowHeightRule::Auto);

            let row_cell_spacing_pt = tr_pr
                .and_then(|pr| child_w(pr, "tblCellSpacing"))
                .or_else(|| row_tbl_pr_ex.and_then(|pr| child_w(pr, "tblCellSpacing")))
                .and_then(|cs| parse_table_width_spec(Some(cs)).resolve(avail_w));
            let row_align = tr_pr
                .and_then(|pr| child_w(pr, "jc"))
                .or_else(|| row_tbl_pr_ex.and_then(|pr| child_w(pr, "jc")))
                .and_then(|n| attr_w(n, "val"))
                .map(|v| parse_table_align(Some(v)));

            // Apply row-level `<w:tblPrEx>` property exceptions (ECMA-376 §17.4.60).
            let mut row_default_margins = default_cell_margins;
            let mut row_has_explicit_v_mar = has_explicit_tbl_v_mar;
            let mut row_tbl_borders_override: Option<HashMap<String, BorderDef>> = None;
            if let Some(ex) = row_tbl_pr_ex {
                let ex_mar = extract_cell_mar(child_w(ex, "tblCellMar"));
                if !ex_mar.is_empty() {
                    if let Some(&v) = ex_mar.get("top") {
                        row_default_margins.top_pt = v;
                        row_has_explicit_v_mar = true;
                    }
                    if let Some(&v) = ex_mar.get("bottom") {
                        row_default_margins.bottom_pt = v;
                        row_has_explicit_v_mar = true;
                    }
                    if let Some(&v) = ex_mar.get("left") {
                        row_default_margins.left_pt = v;
                    }
                    if let Some(&v) = ex_mar.get("right") {
                        row_default_margins.right_pt = v;
                    }
                }
                let ex_bdrs = extract_borders(child_w(ex, "tblBorders"), &self.styles.theme.colors);
                if !ex_bdrs.is_empty() {
                    let mut merged = tbl_borders.clone();
                    for (k, v) in ex_bdrs {
                        merged.insert(k, v);
                    }
                    row_tbl_borders_override = Some(merged);
                }
            }
            let eff_tbl_borders = row_tbl_borders_override.as_ref().unwrap_or(&tbl_borders);

            let mut tc_nodes = Vec::new();
            collect_row_cells(tr, &mut tc_nodes);

            let raw_grid_before = tr_pr
                .and_then(|pr| child_w(pr, "gridBefore"))
                .and_then(|n| int_attr(Some(n), "val"))
                .unwrap_or(0)
                .max(0) as usize;
            let grid_before = if raw_grid_before < max_cols {
                raw_grid_before
            } else {
                0
            };
            let w_before = parse_table_width_spec(tr_pr.and_then(|pr| child_w(pr, "wBefore")));
            let w_after = parse_table_width_spec(tr_pr.and_then(|pr| child_w(pr, "wAfter")));

            let mut col_cursor = grid_before.min(max_cols);
            let mut cells = Vec::with_capacity(tc_nodes.len());
            let mut row_revised_cont: Vec<bool> = Vec::with_capacity(tc_nodes.len());

            for &tc in &tc_nodes {
                if col_cursor >= max_cols {
                    break;
                }
                let tc_pr = child_w(tc, "tcPr");
                let span = tc_pr
                    .and_then(|pr| child_w(pr, "gridSpan"))
                    .and_then(|n| int_attr(Some(n), "val"))
                    .unwrap_or(1)
                    .max(1) as usize;
                let eff_span = span.min(max_cols - col_cursor);
                let cell_w: f64 = grid_cols[col_cursor..col_cursor + eff_span].iter().sum();

                let tc_width = parse_table_width_spec(tc_pr.and_then(|pr| last_child_w(pr, "tcW")));
                let no_wrap = tc_pr
                    .and_then(|pr| child_w(pr, "noWrap"))
                    .is_some_and(|n| onoff(Some(n), true));
                let hide_mark = tc_pr
                    .and_then(|pr| child_w(pr, "hideMark"))
                    .is_some_and(|n| onoff(Some(n), true));
                let text_direction = parse_cell_text_direction(tc_pr);

                let v_merge = match tc_pr.and_then(|pr| child_w(pr, "vMerge")) {
                    None => VMergeKind::None,
                    Some(vm) => match attr_w(vm, "val") {
                        Some(v) if v.eq_ignore_ascii_case("restart") => VMergeKind::Restart,
                        Some(v) if v.eq_ignore_ascii_case("continue") => VMergeKind::Continue,
                        None => VMergeKind::Continue,
                        _ => VMergeKind::None,
                    },
                };

                let cnf = build_cell_cnf_map(
                    tr_pr,
                    tc_pr,
                    row_idx,
                    num_rows,
                    col_cursor,
                    col_cursor + eff_span,
                    max_cols,
                    &tbl_look,
                );

                let cell_mar_map = extract_cell_mar(tc_pr.and_then(|pr| child_w(pr, "tcMar")));
                let has_direct_tc_top_mar = cell_mar_map.contains_key("top");
                let has_direct_tc_bottom_mar = cell_mar_map.contains_key("bottom");
                let has_direct_tc_v_mar = has_direct_tc_top_mar || has_direct_tc_bottom_mar;
                let has_explicit_v_mar = row_has_explicit_v_mar || has_direct_tc_v_mar;
                let margins = CellMargins {
                    top_pt: cell_mar_map
                        .get("top")
                        .copied()
                        .unwrap_or(row_default_margins.top_pt),
                    bottom_pt: cell_mar_map
                        .get("bottom")
                        .copied()
                        .unwrap_or(row_default_margins.bottom_pt),
                    left_pt: cell_mar_map
                        .get("left")
                        .copied()
                        .unwrap_or(row_default_margins.left_pt),
                    right_pt: cell_mar_map
                        .get("right")
                        .copied()
                        .unwrap_or(row_default_margins.right_pt),
                };

                let v_align = resolve_cell_valign(tc_pr, &style_chain, &cnf);

                let bg_color =
                    resolve_cell_background(tc_pr, &style_chain, &cnf, &self.styles.theme.colors);
                let borders = resolve_cell_borders(
                    tc_pr,
                    eff_tbl_borders,
                    &style_chain,
                    &cnf,
                    &self.styles.theme.colors,
                    row_idx == 0,
                    row_idx + 1 == num_rows,
                    col_cursor == grid_before,
                    col_cursor + eff_span == max_cols,
                );

                let inner_w = (cell_w - margins.left_pt - margins.right_pt).max(8.0);
                let para_avail_w = if is_fixed_layout {
                    inner_w
                } else {
                    (avail_w - margins.left_pt - margins.right_pt).max(inner_w)
                };
                let mut cell_nodes = Vec::new();
                collect_story_elements(tc, &mut cell_nodes);
                let mut cell_blocks = Vec::with_capacity(cell_nodes.len());
                for cn in cell_nodes {
                    if is_w(cn, "p") {
                        cell_blocks.push(BlockIR::Paragraph(self.extract_paragraph(
                            cn,
                            part_path,
                            in_hf,
                            tbl_style_id.as_deref(),
                            Some(&cnf),
                            para_avail_w,
                        )));
                    } else if is_w(cn, "tbl") {
                        cell_blocks.push(BlockIR::Table(self.extract_table(
                            cn,
                            part_path,
                            in_hf,
                            inner_w,
                        )));
                    }
                }

                let has_visible_or_anchor_blocks = cell_blocks.iter().any(|b| match b {
                    BlockIR::Paragraph(p) => {
                        !p.inlines.is_empty()
                            || !p.anchored_images.is_empty()
                            || !p.anchored_textboxes.is_empty()
                    }
                    BlockIR::Table(_) => true,
                });
                let is_revised_cont = v_merge == VMergeKind::Continue
                    && has_visible_or_anchor_blocks
                    && (crate::xml_util::structural_children(tc)
                        .any(crate::revisions::has_change_bar)
                        || (tc_pr.and_then(|pr| child_w(pr, "cellMerge")).is_some()
                            && !iter_text(tc).trim().is_empty())
                        || cell_blocks.iter().any(|b| match b {
                            BlockIR::Paragraph(p) => p
                                .inlines
                                .iter()
                                .any(|inl| matches!(inl, InlineIR::ReviewAnchor(_))),
                            BlockIR::Table(_) => false,
                        }));
                row_revised_cont.push(is_revised_cont);
                cells.push(TableCellIR {
                    grid_col: col_cursor,
                    col_span: eff_span,
                    v_merge,
                    tc_width,
                    width_pt: cell_w,
                    no_wrap,
                    hide_mark,
                    has_explicit_v_mar,
                    has_direct_tc_v_mar,
                    has_direct_tc_top_mar,
                    has_direct_tc_bottom_mar,
                    text_direction,
                    margins,
                    v_align,
                    bg_color,
                    own_bottom_border_pt: borders.bottom.map_or(0.0, |b| b.width_pt),
                    borders,
                    blocks: cell_blocks,
                });
                col_cursor += eff_span;
            }

            let raw_grid_after = tr_pr
                .and_then(|pr| child_w(pr, "gridAfter"))
                .and_then(|n| int_attr(Some(n), "val"))
                .unwrap_or(0)
                .max(0) as usize;
            let grid_after = raw_grid_after.min(max_cols.saturating_sub(col_cursor));
            // When trailing columns are omitted via `gridAfter`, the last explicit cell in this row
            // forms the right border of this row unless overridden by cell-level borders.
            if grid_after > 0 {
                if let Some(last_cell) = cells.last_mut() {
                    if last_cell.borders.right.is_none() {
                        last_cell.borders.right = tbl_box_borders.right;
                    }
                }
            }

            revised_cont_rows.push(row_revised_cont);
            rows.push(TableRowIR {
                is_header,
                cant_split,
                height_rule,
                grid_before,
                grid_after,
                w_before,
                w_after,
                cell_spacing_pt: row_cell_spacing_pt,
                row_align,
                has_change_bar: is_body_story_table && crate::revisions::has_change_bar(tr),
                has_row_level_change_bar: is_body_story_table
                    && crate::revisions::has_row_level_change_bar(tr),
                cells,
            });
        }

        // Propagate the bottom border of the final `Continue` cell in each `vMerge` group
        // back to its owning `Restart` cell so vertical spans on the bottom row of a table
        // inherit the outer table bottom stroke rather than `insideH`. Also merge tracked
        // continuation content (e.g. `<w:cellMerge>` or revised paragraphs/anchors) into
        // the owning `Restart` cell so All Markup revisions in merged cells are preserved.
        let n_rows = rows.len();
        for r in 0..n_rows {
            let n_cells = rows[r].cells.len();
            for c_idx in 0..n_cells {
                if rows[r].cells[c_idx].v_merge != VMergeKind::Restart {
                    continue;
                }
                let col = rows[r].cells[c_idx].grid_col;
                let span = rows[r].cells[c_idx].col_span;
                let mut last_cont_bottom = None;
                let mut merged_extra_blocks: Vec<BlockIR> = Vec::new();
                let mut r2 = r + 1;
                while r2 < n_rows {
                    if let Some(cc_idx) = rows[r2].cells.iter().position(|cc| {
                        cc.grid_col == col && cc.col_span == span && cc.v_merge == VMergeKind::Continue
                    }) {
                        last_cont_bottom = Some(rows[r2].cells[cc_idx].borders.bottom);
                        if revised_cont_rows
                            .get(r2)
                            .and_then(|rv| rv.get(cc_idx))
                            .copied()
                            .unwrap_or(false)
                        {
                            merged_extra_blocks.extend(std::mem::take(
                                &mut rows[r2].cells[cc_idx].blocks,
                            ));
                        }
                        r2 += 1;
                    } else {
                        break;
                    }
                }
                if let Some(bot) = last_cont_bottom {
                    rows[r].cells[c_idx].borders.bottom = bot;
                }
                if !merged_extra_blocks.is_empty() {
                    rows[r].cells[c_idx].blocks.extend(merged_extra_blocks);
                }
            }
        }

        let legacy_start_only_left_overhang = !in_hf
            && !has_direct_tbl_left_mar
            && tr_nodes.first().is_some_and(|&first_tr| {
                crate::xml_util::structural_children(first_tr)
                    .find(|n| is_w(*n, "tc"))
                    .and_then(|tc| child_w(tc, "tcPr"))
                    .and_then(|pr| child_w(pr, "tcMar"))
                    .is_some_and(|mar| {
                        child_w(mar, "start").is_some() && child_w(mar, "left").is_none()
                    })
            });

        TableIR {
            align,
            bidi_visual,
            indent_pt,
            floating,
            has_cell_frame_pr,
            cell_frame_pr,
            tbl_width,
            grid_cols_pt: raw_grid_cols,
            col_widths_pt: grid_cols,
            is_fixed_layout,
            legacy_start_only_left_overhang,
            cell_spacing_pt,
            has_explicit_cell_spacing,
            default_cell_margins,
            tbl_borders: tbl_box_borders,
            inside_h,
            inside_v,
            rows,
        }
    }
}

fn flush_run_text_with_cs(
    buf: &mut String,
    out: &mut Vec<InlineIR>,
    latin_st: &ResolvedRunStyle,
    cs_st: Option<&ResolvedRunStyle>,
) {
    if buf.is_empty() {
        return;
    }
    let Some(cs) = cs_st else {
        flush_run_text(buf, out, latin_st);
        return;
    };
    if !buf.chars().any(is_complex_script_char) {
        flush_run_text(buf, out, latin_st);
        return;
    }
    let full = std::mem::take(buf);
    let mut seg = String::new();
    let mut cur_cs = false;
    for ch in full.chars() {
        let ch_cs = if is_complex_script_char(ch) {
            true
        } else if ch.is_ascii_alphabetic() {
            false
        } else {
            cur_cs
        };
        if !seg.is_empty() && ch_cs != cur_cs {
            flush_run_text(&mut seg, out, if cur_cs { cs } else { latin_st });
        }
        cur_cs = ch_cs;
        seg.push(ch);
    }
    flush_run_text(&mut seg, out, if cur_cs { cs } else { latin_st });
}

fn is_complex_script_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0590..=0x05FF
            | 0x0600..=0x06FF
            | 0x0700..=0x077F
            | 0x0780..=0x07BF
            | 0x08A0..=0x08FF
            | 0xFB1D..=0xFDFF
            | 0xFE70..=0xFEFF
    )
}

fn has_distinct_complex_style(rpr: &RPr) -> bool {
    rpr.complex
        .font
        .as_deref()
        .is_some_and(|f| !f.eq_ignore_ascii_case(&rpr.font))
        || rpr
            .complex
            .size_pt
            .is_some_and(|sz| (sz - rpr.size_pt).abs() > 0.05)
        || rpr.complex.bold.is_some_and(|b| b != rpr.bold)
        || rpr.complex.italic.is_some_and(|i| i != rpr.italic)
}

fn flush_run_text(buf: &mut String, out: &mut Vec<InlineIR>, st: &ResolvedRunStyle) {
    if !buf.is_empty() {
        let text = if st.caps {
            buf.to_uppercase()
        } else {
            std::mem::take(buf)
        };
        buf.clear();
        // Coalesce adjacent text runs with identical rendering style.
        if let Some(InlineIR::Text(prev)) = out.last_mut() {
            if styles_coalescible(&prev.style, st) {
                prev.text.push_str(&text);
                return;
            }
        }
        out.push(InlineIR::Text(TextRunIR {
            text,
            style: st.clone(),
        }));
    }
}

fn parse_frame_pr(ppr_node: Option<Node>) -> Option<FramePrIR> {
    let fp = ppr_node.and_then(|p| child_w(p, "framePr"))?;
    Some(parse_frame_pr_node(fp))
}

fn parse_frame_pr_node(fp: Node) -> FramePrIR {
    let width_pt = int_attr(Some(fp), "w")
        .filter(|&v| v > 0)
        .map(|v| v as f64 / 20.0);
    let height_pt = int_attr(Some(fp), "h")
        .filter(|&v| v > 0)
        .map(|v| v as f64 / 20.0);
    let x_pt = int_attr(Some(fp), "x").map(|v| v as f64 / 20.0);
    let y_pt = int_attr(Some(fp), "y").map(|v| v as f64 / 20.0);
    let x_align = attr_w(fp, "xAlign").and_then(|v| match v.to_ascii_lowercase().as_str() {
        "center" => Some(ParaAlign::Center),
        "right" | "outside" => Some(ParaAlign::Right),
        "left" | "inside" => Some(ParaAlign::Left),
        _ => None,
    });
    let y_align = attr_w(fp, "yAlign").and_then(|v| match v.to_ascii_lowercase().as_str() {
        "top" => Some(CellVAlign::Top),
        "center" => Some(CellVAlign::Center),
        "bottom" => Some(CellVAlign::Bottom),
        _ => None,
    });
    let h_anchor = match attr_w(fp, "hAnchor").unwrap_or("text") {
        "page" => AnchorRelH::Page,
        "margin" => AnchorRelH::Margin,
        _ => AnchorRelH::Column,
    };
    // ECMA-376 §17.3.1.11: omitted `vAnchor` with an explicit `yAlign` (`top`/`center`/`bottom`)
    // anchors vertically to the margin box rather than to the paragraph flow cursor.
    let v_anchor = match attr_w(fp, "vAnchor") {
        Some("page") => AnchorRelV::Page,
        Some("margin") => AnchorRelV::Margin,
        None if y_align.is_some() => AnchorRelV::Margin,
        _ => AnchorRelV::Paragraph,
    };
    let drop_cap = match attr_w(fp, "dropCap")
        .unwrap_or("none")
        .to_ascii_lowercase()
        .as_str()
    {
        "drop" => DropCapKind::Drop,
        "margin" => DropCapKind::Margin,
        _ => DropCapKind::None,
    };
    let drop_cap_lines = int_attr(Some(fp), "lines")
        .filter(|&v| v > 0)
        .map_or(3, |v| v as u32);
    let h_space_pt = parse_ooxml_measure_pt(fp, "hSpace")
        .filter(|&v| v >= 0.0)
        .unwrap_or(0.0);
    let v_space_pt = parse_ooxml_measure_pt(fp, "vSpace")
        .filter(|&v| v >= 0.0)
        .unwrap_or(0.0);
    let wrap_none = attr_w(fp, "wrap").is_some_and(|w| w.eq_ignore_ascii_case("none"));
    FramePrIR {
        width_pt,
        height_pt,
        x_pt,
        y_pt,
        x_align,
        y_align,
        h_anchor,
        v_anchor,
        drop_cap,
        drop_cap_lines,
        h_space_pt,
        v_space_pt,
        wrap_none,
    }
}

fn last_child_w<'a, 'input>(parent: Node<'a, 'input>, local: &str) -> Option<Node<'a, 'input>> {
    parent.children().filter(|c| is_w(*c, local)).last()
}

fn parse_table_align(val: Option<&str>) -> TableAlign {
    match val.unwrap_or("left").to_ascii_lowercase().as_str() {
        "center" => TableAlign::Center,
        "right" | "end" => TableAlign::Right,
        _ => TableAlign::Left,
    }
}

fn parse_table_width_spec(node: Option<Node>) -> TableWidthSpec {
    let Some(n) = node else {
        return TableWidthSpec::Auto;
    };
    let raw_w = match attr_w(n, "w") {
        Some(s) => s.trim(),
        None => return TableWidthSpec::Auto,
    };
    let wtype = attr_w(n, "type").unwrap_or("dxa").to_ascii_lowercase();
    match wtype.as_str() {
        "dxa" => parse_ooxml_measure_pt(n, "w")
            .filter(|&v| v.is_finite() && v > 0.0)
            .map_or(TableWidthSpec::Auto, TableWidthSpec::Dxa),
        "pct" => {
            if let Some(pct_str) = raw_w.strip_suffix('%') {
                pct_str
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|&v| v.is_finite() && v > 0.0)
                    .map_or(TableWidthSpec::Auto, |p| TableWidthSpec::Pct(p / 100.0))
            } else {
                raw_w
                    .parse::<f64>()
                    .ok()
                    .filter(|&v| v.is_finite() && v > 0.0)
                    .map_or(TableWidthSpec::Auto, |u| TableWidthSpec::Pct(u / 5000.0))
            }
        }
        _ => TableWidthSpec::Auto,
    }
}

fn parse_signed_table_measure_pt(node: Node, ref_width_pt: f64) -> Option<f64> {
    let raw_w = attr_w(node, "w")?.trim();
    let wtype = attr_w(node, "type").unwrap_or("dxa").to_ascii_lowercase();
    match wtype.as_str() {
        "dxa" => parse_ooxml_measure_pt(node, "w").filter(|v| v.is_finite()),
        "pct" => {
            if let Some(pct_str) = raw_w.strip_suffix('%') {
                pct_str
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .map(|p| ref_width_pt * (p / 100.0))
            } else {
                raw_w
                    .parse::<f64>()
                    .ok()
                    .filter(|v| v.is_finite())
                    .map(|u| ref_width_pt * (u / 5000.0))
            }
        }
        _ => None,
    }
}

fn parse_cell_text_direction(tc_pr: Option<Node>) -> CellTextDirection {
    let Some(val) = tc_pr
        .and_then(|pr| child_w(pr, "textDirection"))
        .and_then(|n| attr_w(n, "val"))
    else {
        return CellTextDirection::LrTb;
    };
    match val.to_ascii_lowercase().as_str() {
        "btlr" => CellTextDirection::BtLr,
        "tbrl" | "tbrlv" | "rlv" => CellTextDirection::TbRl,
        _ => CellTextDirection::LrTb,
    }
}

struct FieldState {
    in_instr: bool,
    instr: String,
    dynamic_kind: Option<DynamicFieldKind>,
    dynamic_emitted: bool,
    saw_result_content: bool,
    form_checkbox: Option<(bool, f64)>,
    form_dropdown: Option<String>,
    style: ResolvedRunStyle,
}

fn classify_dynamic_field(instr: &str) -> Option<DynamicFieldKind> {
    let first_token = instr
        .trim()
        .trim_start_matches('\\')
        .split_whitespace()
        .next()?
        .to_ascii_uppercase();
    match first_token.as_str() {
        "PAGE" => Some(DynamicFieldKind::PageNumber),
        "NUMPAGES" | "SECTIONPAGES" => Some(DynamicFieldKind::NumPages),
        _ => None,
    }
}

fn collect_story_elements<'a, 'input>(parent: Node<'a, 'input>, out: &mut Vec<Node<'a, 'input>>) {
    for ch in parent.children().filter(|c| c.is_element()) {
        if ch.tag_name().name() == "AlternateContent" {
            if let Some(branch) = alternate_content_branch(ch) {
                collect_story_elements(branch, out);
            }
            continue;
        }
        match ch.tag_name().name() {
            "p" | "tbl" => out.push(ch),
            "sdt" => {
                if let Some(sc) = child_w(ch, "sdtContent") {
                    collect_story_elements(sc, out);
                }
            }
            "ins" | "moveTo" | "customXml" => collect_story_elements(ch, out),
            _ => {}
        }
    }
}

fn collect_table_rows<'a, 'input>(parent: Node<'a, 'input>, out: &mut Vec<Node<'a, 'input>>) {
    for ch in parent.children().filter(|c| c.is_element()) {
        if ch.tag_name().name() == "AlternateContent" {
            if let Some(branch) = alternate_content_branch(ch) {
                collect_table_rows(branch, out);
            }
            continue;
        }
        match ch.tag_name().name() {
            "tr" => out.push(ch),
            "sdt" => {
                if let Some(sc) = child_w(ch, "sdtContent") {
                    collect_table_rows(sc, out);
                }
            }
            "ins" | "moveTo" | "customXml" => collect_table_rows(ch, out),
            _ => {}
        }
    }
}

fn collect_row_cells<'a, 'input>(parent: Node<'a, 'input>, out: &mut Vec<Node<'a, 'input>>) {
    for ch in parent.children().filter(|c| c.is_element()) {
        if ch.tag_name().name() == "AlternateContent" {
            if let Some(branch) = alternate_content_branch(ch) {
                collect_row_cells(branch, out);
            }
            continue;
        }
        match ch.tag_name().name() {
            "tc" => out.push(ch),
            "sdt" => {
                if let Some(sc) = child_w(ch, "sdtContent") {
                    collect_row_cells(sc, out);
                }
            }
            "ins" | "moveTo" | "customXml" => collect_row_cells(ch, out),
            _ => {}
        }
    }
}

fn paragraph_has_content_or_break(p: Node) -> bool {
    let has_visible_shd = ppr_child_last(p, "shd")
        .and_then(|s| attr_w(s, "fill"))
        .is_some_and(|f| {
            let low = f.trim().to_ascii_lowercase();
            !low.is_empty() && low != "auto" && low != "ffffff" && low != "none"
        });
    let has_visible_bdr = ppr_child_last(p, "pBdr").is_some_and(|pb| {
        pb.children().any(|b| {
            attr_w(b, "val").is_some_and(|v| {
                let low = v.to_ascii_lowercase();
                !low.is_empty() && low != "none" && low != "nil"
            })
        })
    });
    has_visible_shd
        || has_visible_bdr
        || !iter_text(p).is_empty()
        || p.descendants().any(|n| {
            is_w(n, "drawing")
                || is_w(n, "pict")
                || is_w(n, "object")
                || is_w(n, "br")
                || is_w(n, "sym")
                || is_w(n, "fldSimple")
                || is_w(n, "fldChar")
                || is_w(n, "ruby")
                || is_ns(n, M_NS, "oMath")
        })
}

fn parse_ooxml_measure_pt(node: Node, attr_name: &str) -> Option<f64> {
    let raw = attr_w(node, attr_name)?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(twips) = raw.parse::<f64>() {
        return Some(twips / 20.0);
    }
    let low = raw.to_ascii_lowercase();
    let (num, mult) = if let Some(s) = low.strip_suffix("pt") {
        (s, 1.0)
    } else if let Some(s) = low.strip_suffix("in") {
        (s, 72.0)
    } else if let Some(s) = low.strip_suffix("cm") {
        (s, 72.0 / 2.54)
    } else if let Some(s) = low.strip_suffix("mm") {
        (s, 72.0 / 25.4)
    } else if let Some(s) = low.strip_suffix("pc").or_else(|| low.strip_suffix("pi")) {
        (s, 12.0)
    } else {
        return None;
    };
    num.trim().parse::<f64>().ok().map(|v| v * mult)
}

fn parse_raw_sect_pr(
    sect_pr: Option<Node>,
    prev: Option<&RawSectRefs>,
    doc_rels: &HashMap<String, RelEntry>,
    normal_font_size_pt: f64,
) -> RawSectRefs {
    let mut cfg = RawSectRefs {
        width_pt: prev.map_or(612.0, |p| p.width_pt),
        height_pt: prev.map_or(792.0, |p| p.height_pt),
        margins: PageMargins {
            top_pt: 56.7,
            bottom_pt: 56.7,
            left_pt: 85.05,
            right_pt: 42.55,
            gutter_pt: 0.0,
            header_dist_pt: 35.4,
            footer_dist_pt: 35.4,
            fixed_top: false,
            fixed_bottom: false,
        },
        break_kind: SectionBreakKind::NextPage,
        title_pg: false,
        page_num_start: None,
        page_num_format: "decimal".to_string(),
        cols_num: 1,
        cols_space_pt: 35.4,
        cols_sep: false,
        cols_equal_width: true,
        col_widths_pt: Vec::new(),
        doc_grid_line_pitch_pt: None,
        doc_grid_char_delta_pt: None,
        doc_grid_char_pitch_pt: None,
        line_num_raw: None,
        headers: prev.map(|p| p.headers.clone()).unwrap_or_default(),
        footers: prev.map(|p| p.footers.clone()).unwrap_or_default(),
    };

    let Some(sp) = sect_pr else {
        return cfg;
    };

    if let Some(pg_sz) = child_w(sp, "pgSz") {
        if let Some(w) = parse_ooxml_measure_pt(pg_sz, "w").filter(|&v| v > 0.0) {
            cfg.width_pt = w;
        }
        if let Some(h) = parse_ooxml_measure_pt(pg_sz, "h").filter(|&v| v > 0.0) {
            cfg.height_pt = h;
        }
        let orient = attr_w(pg_sz, "orient").unwrap_or("");
        if (orient.eq_ignore_ascii_case("landscape") && cfg.width_pt < cfg.height_pt)
            || (orient.eq_ignore_ascii_case("portrait") && cfg.width_pt > cfg.height_pt)
        {
            std::mem::swap(&mut cfg.width_pt, &mut cfg.height_pt);
        }
    }

    if let Some(pg_mar) = child_w(sp, "pgMar") {
        if let Some(v) = parse_ooxml_measure_pt(pg_mar, "top") {
            cfg.margins.top_pt = v.abs();
            cfg.margins.fixed_top = v < 0.0;
        }
        if let Some(v) = parse_ooxml_measure_pt(pg_mar, "bottom") {
            cfg.margins.bottom_pt = v.abs();
            cfg.margins.fixed_bottom = v < 0.0;
        }
        if let Some(v) = parse_ooxml_measure_pt(pg_mar, "left") {
            cfg.margins.left_pt = v.abs();
        }
        if let Some(v) = parse_ooxml_measure_pt(pg_mar, "right") {
            cfg.margins.right_pt = v.abs();
        }
        if let Some(v) = parse_ooxml_measure_pt(pg_mar, "header") {
            cfg.margins.header_dist_pt = v.abs();
        }
        if let Some(v) = parse_ooxml_measure_pt(pg_mar, "footer") {
            cfg.margins.footer_dist_pt = v.abs();
        }
        if let Some(g) = parse_ooxml_measure_pt(pg_mar, "gutter").filter(|&g| g > 0.0) {
            cfg.margins.gutter_pt = g;
            cfg.margins.left_pt += g;
        }
    }

    if let Some(tp) = child_w(sp, "type").and_then(|n| attr_w(n, "val")) {
        cfg.break_kind = match tp {
            "continuous" => SectionBreakKind::Continuous,
            "evenPage" => SectionBreakKind::EvenPage,
            "oddPage" => SectionBreakKind::OddPage,
            _ => SectionBreakKind::NextPage,
        };
    }

    if let Some(tpg) = child_w(sp, "titlePg") {
        cfg.title_pg = onoff(Some(tpg), true);
    }

    if let Some(pg_num) = child_w(sp, "pgNumType") {
        cfg.page_num_start = int_attr(Some(pg_num), "start");
        if let Some(fmt) = attr_w(pg_num, "fmt") {
            cfg.page_num_format = fmt.to_string();
        }
    }

    if let Some(ln) = child_w(sp, "lnNumType") {
        let count_by = int_attr(Some(ln), "countBy")
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(1);
        if count_by > 0 {
            let start = int_attr(Some(ln), "start")
                .and_then(|n| u32::try_from(n).ok())
                .unwrap_or(0)
                .saturating_add(1);
            let distance_pt = int_attr(Some(ln), "distance")
                .and_then(|n| u32::try_from(n).ok())
                .map(|tw| f64::from(tw) / 20.0);
            let restart = match attr_w(ln, "restart") {
                Some("newSection") => LineNumberRestart::Section,
                Some("continuous") => LineNumberRestart::Continuous,
                _ => LineNumberRestart::Page,
            };
            cfg.line_num_raw = Some((count_by, start, distance_pt, restart));
        }
    }

    if let Some(dg) = child_w(sp, "docGrid") {
        let dgt = attr_w(dg, "type").unwrap_or("").to_ascii_lowercase();
        if matches!(dgt.as_str(), "lines" | "linesandchars" | "snaptochars") {
            if let Some(lp) = int_attr(Some(dg), "linePitch").filter(|&v| v > 0) {
                cfg.doc_grid_line_pitch_pt = Some(lp as f64 / 20.0);
            }
        }
        if matches!(dgt.as_str(), "linesandchars" | "snaptochars") {
            let delta = int_attr(Some(dg), "charSpace")
                .and_then(|v| i32::try_from(v).ok())
                .map_or(0.0, |raw| f64::from(raw) / 4096.0);
            let pitch = normal_font_size_pt + delta;
            if pitch >= 1.0 {
                cfg.doc_grid_char_pitch_pt = Some(pitch);
            }
            if dgt == "linesandchars" && delta != 0.0 {
                cfg.doc_grid_char_delta_pt = Some(delta);
            }
        }
    }

    if let Some(cols) = child_w(sp, "cols") {
        cfg.cols_num = int_attr(Some(cols), "num").unwrap_or(1).max(1) as usize;
        cfg.cols_sep = attr_w(cols, "sep")
            .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "on"));
        if let Some(sp_pt) = parse_ooxml_measure_pt(cols, "space") {
            cfg.cols_space_pt = sp_pt.max(0.0);
        }
        let equal_width = attr_w(cols, "equalWidth")
            .map(|v| !matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off"))
            .unwrap_or(true);
        cfg.cols_equal_width = equal_width;
        if !equal_width {
            let col_nodes: Vec<Node> = cols.children().filter(|c| is_w(*c, "col")).collect();
            let last_idx = col_nodes.len().saturating_sub(1);
            for (ci, col) in col_nodes.into_iter().enumerate() {
                let w = parse_ooxml_measure_pt(col, "w").unwrap_or(0.0);
                let default_sp = if ci == last_idx { 0.0 } else { cfg.cols_space_pt };
                let s = parse_ooxml_measure_pt(col, "space").unwrap_or(default_sp).max(0.0);
                if w > 0.0 {
                    cfg.col_widths_pt.push((w, s));
                }
            }
            if !cfg.col_widths_pt.is_empty() {
                cfg.cols_num = cfg.col_widths_pt.len();
            }
        }
    }

    if cfg.break_kind == SectionBreakKind::Continuous
        && prev.is_some_and(|old| {
            (old.width_pt - cfg.width_pt).abs() > 0.5 || (old.height_pt - cfg.height_pt).abs() > 0.5
        })
    {
        cfg.break_kind = SectionBreakKind::NextPage;
    }

    for ch in sp.children().filter(|c| c.is_element()) {
        if is_w(ch, "headerReference") {
            let htype = attr_w(ch, "type").unwrap_or("default").to_ascii_lowercase();
            if let Some(rid) = attr_ns(ch, R_NS, "id") {
                if let Some(rel) = doc_rels.get(rid).filter(|r| !r.external) {
                    cfg.headers.insert(htype, rel.target.clone());
                }
            }
        } else if is_w(ch, "footerReference") {
            let ftype = attr_w(ch, "type").unwrap_or("default").to_ascii_lowercase();
            if let Some(rid) = attr_ns(ch, R_NS, "id") {
                if let Some(rel) = doc_rels.get(rid).filter(|r| !r.external) {
                    cfg.footers.insert(ftype, rel.target.clone());
                }
            }
        }
    }

    cfg
}

fn is_toc_style_id(style_id: Option<&str>) -> bool {
    let Some(sid) = style_id else {
        return false;
    };
    let low = sid.to_ascii_lowercase();
    if let Some(rest) = low.strip_prefix("toc") {
        return !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit());
    }
    false
}

impl<'a> ExtractCtx<'a> {
    fn extract_ruby_node(&self, ruby_node: Node, parent_rpr: &RPr) -> Option<InlineIR> {
        let ruby = crate::bidi::Ruby::parse(ruby_node, &self.styles, parent_rpr)?;
        let lang_tag = ruby.language.as_deref().map(|l| match l {
            "ja" => "ja-JP",
            "ko" => "ko-KR",
            "zh" => "zh-CN",
            other => other,
        });
        let convert_runs = |runs: Vec<crate::bidi::RubyRun>| -> Vec<TextRunIR> {
            runs.into_iter()
                .map(|mut r| {
                    if r.style.east_asia_language.is_none() {
                        if let Some(lt) = lang_tag {
                            r.style.east_asia_language = Some(lt.to_string());
                        }
                    }
                    TextRunIR {
                        text: r.text,
                        style: self.resolve_run_style(&r.style, None),
                    }
                })
                .collect()
        };
        let align = match (ruby.distribute, ruby.alignment) {
            (Some(false), _) => RubyAlignKind::DistributeLetter,
            (Some(true), _) => RubyAlignKind::DistributeSpace,
            (None, "left") => RubyAlignKind::Left,
            (None, "right") => RubyAlignKind::Right,
            _ => RubyAlignKind::Center,
        };
        Some(InlineIR::Ruby(RubyInlineIR {
            base: convert_runs(ruby.base),
            guide: convert_runs(ruby.guide),
            raise_pt: ruby.raise_pt,
            align,
        }))
    }

    fn resolve_run_style(&self, rpr: &RPr, link_url: Option<String>) -> ResolvedRunStyle {
        self.resolve_run_style_for_cs(rpr, rpr.rtl, link_url)
    }

    fn resolve_run_style_for_cs(
        &self,
        rpr: &RPr,
        use_cs: bool,
        link_url: Option<String>,
    ) -> ResolvedRunStyle {
        let mut style = resolve_run_style_for_cs(rpr, use_cs, link_url);
        if self.dark_bg_auto_white
            && rpr.color.as_deref().and_then(RgbColor::parse_hex).is_none()
            && style.bg_color.is_none()
            && style.highlight.is_none()
        {
            style.color = RgbColor::WHITE;
        }
        if style.kern_pt == 0.0 && self.default_template_kerning {
            style.kern_pt = 1.0;
        }
        if style.east_asia_family.is_none() {
            if let Some(theme_ea) = self
                .styles
                .theme
                .resolve_minor_east_asia_for_lang(rpr.east_asia_language.as_deref())
            {
                if !theme_ea.trim().is_empty() {
                    style.east_asia_family = Some(theme_ea.to_string());
                }
            }
        }
        // Under `<w:balanceSingleByteDoubleByteWidth/>` in Japanese typography, MS Word applies
        // explicit `<w:spacing>` symmetrically on both sides of full-width CJK glyphs (`2x` total)
        // even when `<w:snapToGrid w:val="0"/>` or `docGrid type="lines"` does not trigger
        // `expands_japanese_grid_tracking`.
        if self.styles.settings.balance_single_byte_double_byte_width
            && rpr.tracking_pt.abs() > 1e-6
            && !rpr.grid_tracking_doubled
            && !rpr.rtl
        {
            let ea_lang = rpr
                .east_asia_language
                .as_deref()
                .or(self.styles.settings.theme_east_asia_language.as_deref());
            if ea_lang.is_some_and(|l| l.to_ascii_lowercase().starts_with("ja")) {
                style.cjk_extra_tracking_pt = rpr.tracking_pt;
            }
        }
        style
    }
}

fn resolve_run_style_for_cs(
    rpr: &RPr,
    use_cs: bool,
    link_url: Option<String>,
) -> ResolvedRunStyle {
    let eff_font = if use_cs {
        rpr.complex.font.as_deref().unwrap_or(&rpr.font)
    } else {
        &rpr.font
    };
    let eff_size = if use_cs {
        rpr.complex.size_pt.unwrap_or(rpr.size_pt)
    } else {
        rpr.size_pt
    };
    let eff_bold = if use_cs {
        rpr.complex.bold.unwrap_or(rpr.bold)
    } else {
        rpr.bold
    };
    let eff_italic = if use_cs {
        rpr.complex.italic.unwrap_or(rpr.italic)
    } else {
        rpr.italic
    };
    // PostScript-hyphenated `"MS-PGothic"` is absent from Windows GDI font tables; Word falls
    // back to the default modern Japanese sans (`Yu Gothic`) rather than `"MS PGothic"`.
    let is_hyphen_pgothic = eff_font.trim().eq_ignore_ascii_case("ms-pgothic");
    let font_alt = crate::metrics::font_table_alternate(Some(eff_font));
    let eff_for_ea = font_alt.as_deref().unwrap_or(eff_font);
    let requested_family = if is_hyphen_pgothic {
        "MS-PGothic".to_string()
    } else {
        super::linebreak::canonical_east_asian_declared_font(eff_for_ea)
            .map(str::to_string)
            .unwrap_or_else(|| canonical_ms_family(Some(eff_font)))
    };
    let resolved_family = if is_hyphen_pgothic {
        "Yu Gothic".to_string()
    } else {
        normalize_font_name(Some(eff_font))
    };
    let east_asia_family = rpr.east_asia_font.as_ref().map(|f| {
        if f.trim().eq_ignore_ascii_case("ms-pgothic") {
            "Yu Gothic".to_string()
        } else if let Some(alt) = crate::metrics::font_table_alternate(Some(f)) {
            alt
        } else {
            f.clone()
        }
    });
    let fm = get_font_metrics(Some(eff_font), eff_bold, eff_italic);
    let fm_reg = if eff_bold || eff_italic {
        get_font_metrics(Some(eff_font), false, false)
    } else {
        fm.clone()
    };
    let vert_align = match rpr.vert_align.as_deref().unwrap_or("").to_ascii_lowercase().as_str() {
        "superscript" => VertAlignKind::Superscript,
        "subscript" => VertAlignKind::Subscript,
        _ => VertAlignKind::Baseline,
    };
    let color = rpr
        .color
        .as_deref()
        .and_then(RgbColor::parse_hex)
        .unwrap_or(RgbColor::BLACK);
    let highlight = rpr
        .highlight
        .as_deref()
        .and_then(RgbColor::parse_highlight_name);
    let bg_color = rpr.bg.as_deref().and_then(RgbColor::parse_hex);

    ResolvedRunStyle {
        requested_family,
        resolved_family,
        east_asia_family,
        size_pt: eff_size.max(1.0),
        bold: eff_bold,
        italic: eff_italic,
        underline: rpr.underline,
        double_underline: rpr.double_underline,
        strike: rpr.strike,
        double_strike: rpr.double_strike,
        caps: rpr.caps,
        small_caps: rpr.small_caps,
        vert_align,
        color,
        highlight,
        bg_color,
        tracking_pt: rpr.tracking_pt,
        cjk_extra_tracking_pt: 0.0,
        skip_doc_grid_char_delta: false,
        position_pt: rpr.position_pt,
        text_scale_pct: rpr.text_scale_pct,
        kern_pt: rpr.kern_pt,
        ligatures_mask: rpr.ligatures.mask(),
        rtl: rpr.rtl,
        lang: rpr.language.clone(),
        east_asia_lang: rpr.east_asia_language.clone(),
        link_url,
        has_revision: false,
        win_ascent_ratio: fm.win_ascent_ratio,
        win_descent_ratio: fm.win_descent_ratio,
        word_single_ratio: fm.word_single_ratio.max(fm_reg.word_single_ratio),
        typo_ascent_ratio: fm.ascent_ratio,
        typo_descent_ratio: fm.descent_ratio,
    }
}

fn styles_coalescible(a: &ResolvedRunStyle, b: &ResolvedRunStyle) -> bool {
    a.requested_family == b.requested_family
        && a.resolved_family == b.resolved_family
        && a.east_asia_family == b.east_asia_family
        && (a.size_pt - b.size_pt).abs() < 1e-4
        && a.bold == b.bold
        && a.italic == b.italic
        && a.underline == b.underline
        && a.double_underline == b.double_underline
        && a.strike == b.strike
        && a.double_strike == b.double_strike
        && a.caps == b.caps
        && a.small_caps == b.small_caps
        && a.has_revision == b.has_revision
        && a.vert_align == b.vert_align
        && a.color == b.color
        && a.highlight == b.highlight
        && a.bg_color == b.bg_color
        && (a.tracking_pt - b.tracking_pt).abs() < 1e-4
        && (a.cjk_extra_tracking_pt - b.cjk_extra_tracking_pt).abs() < 1e-4
        && a.skip_doc_grid_char_delta == b.skip_doc_grid_char_delta
        && (a.position_pt - b.position_pt).abs() < 1e-4
        && a.text_scale_pct == b.text_scale_pct
        && (a.kern_pt - b.kern_pt).abs() < 1e-4
        && a.ligatures_mask == b.ligatures_mask
        && a.rtl == b.rtl
        && a.east_asia_lang == b.east_asia_lang
        && a.lang == b.lang
        && a.link_url == b.link_url
}

fn ppr_child_last<'a, 'input>(p_el: Node<'a, 'input>, tag: &str) -> Option<Node<'a, 'input>> {
    p_el.children()
        .rev()
        .filter(|c| is_w(*c, "pPr"))
        .find_map(|pr| pr.children().rev().find(|n| is_w(*n, tag)))
}

fn resolve_outline_level(pp: &PPr, p_el: Node, in_hf: bool) -> Option<u8> {
    if in_hf {
        return None;
    }
    if let Some(ol) = pp.outline_lvl {
        if (0..=8).contains(&ol) {
            return Some((ol + 1) as u8);
        }
    }
    if let Some(sid) = ppr_child_last(p_el, "pStyle")
        .and_then(|n| attr_w(n, "val"))
        .or(pp.style_id.as_deref())
    {
        let low = sid.to_ascii_lowercase();
        for prefix in ["heading", "заголовок"] {
            if let Some(rest) = low.strip_prefix(prefix) {
                if let Ok(n) = rest.trim().parse::<u8>() {
                    if (1..=9).contains(&n) {
                        return Some(n);
                    }
                }
            }
        }
    }
    None
}

fn convert_para_borders(map: &HashMap<String, ParaBorder>) -> BoxBorders {
    let conv = |b: &ParaBorder| -> Option<BorderStroke> {
        if b.style == "none" || b.style == "nil" || b.pt <= 0.0 {
            return None;
        }
        let dash = if b.style.contains("dash") {
            DashKind::Dashed
        } else if b.style.contains("dot") {
            DashKind::Dotted
        } else {
            DashKind::Solid
        };
        Some(BorderStroke {
            width_pt: b.pt,
            color: RgbColor::parse_hex(&b.color).unwrap_or(RgbColor::BLACK),
            dash,
            space_pt: b.space_pt,
        })
    };
    BoxBorders {
        top: map.get("top").and_then(conv),
        bottom: map.get("bottom").and_then(conv),
        left: map.get("left").and_then(conv),
        right: map.get("right").and_then(conv),
        between: map.get("between").and_then(conv),
    }
}

fn convert_border_def(b: &BorderDef) -> Option<BorderStroke> {
    if b.none || b.eff_pt <= 0.0 {
        return None;
    }
    let dash = match b.dash.as_deref() {
        Some("dashed") => DashKind::Dashed,
        Some("dotted") => DashKind::Dotted,
        _ => DashKind::Solid,
    };
    Some(BorderStroke {
        width_pt: b.eff_pt,
        color: RgbColor::parse_hex(&b.color).unwrap_or(RgbColor::BLACK),
        dash,
        space_pt: 0.0,
    })
}

fn decode_symbol_codepoint(code: u32, sym_font: &str) -> char {
    let low = sym_font.to_ascii_lowercase();
    let is_sym = low.contains("symbol") || low.contains("wingdings") || low.contains("webdings");
    if is_sym && (0xF020..=0xF0FF).contains(&code) {
        match code {
            0xF0B7 | 0xF0A7 => '•',
            0xF02D => '–',
            0xF0BE => '—',
            0xF0B0 => '°',
            0xF0D8 => '➢',
            0xF0FC => '✓',
            0xF0A8 => '□',
            _ => char::from_u32(code).unwrap_or('•'),
        }
    } else {
        char::from_u32(code).unwrap_or('•')
    }
}

fn parse_src_rect(node: Node) -> Option<ImageCropRect> {
    let pct = |attr: &str| -> f64 {
        node.attribute(attr)
            .and_then(|s| s.parse::<f64>().ok())
            .map(|v| (v / 100_000.0).clamp(0.0, 0.95))
            .unwrap_or(0.0)
    };
    let rect = ImageCropRect {
        left: pct("l"),
        top: pct("t"),
        right: pct("r"),
        bottom: pct("b"),
    };
    if rect.left + rect.right >= 0.95 || rect.top + rect.bottom >= 0.95 {
        return None;
    }
    (rect.left > 1e-4 || rect.top > 1e-4 || rect.right > 1e-4 || rect.bottom > 1e-4).then_some(rect)
}

fn parse_wrap_side(node: Node) -> WrapSide {
    match node
        .attribute("wrapText")
        .unwrap_or("bothSides")
        .to_ascii_lowercase()
        .as_str()
    {
        "left" => WrapSide::Left,
        "right" => WrapSide::Right,
        "largest" => WrapSide::Largest,
        _ => WrapSide::BothSides,
    }
}

fn parse_wrap_polygon(wrap_node: Node) -> Vec<(f64, f64)> {
    let Some(poly) = child_ns(wrap_node, WP_NS, "wrapPolygon") else {
        return Vec::new();
    };
    let mut pts: Vec<(f64, f64)> = Vec::new();
    for ch in poly.children().filter(|c| c.is_element()) {
        if ch.tag_name().namespace() != Some(WP_NS) {
            continue;
        }
        let name = ch.tag_name().name();
        if name != "start" && name != "lineTo" {
            continue;
        }
        let (Some(x), Some(y)) = (
            ch.attribute("x").and_then(|s| s.parse::<f64>().ok()),
            ch.attribute("y").and_then(|s| s.parse::<f64>().ok()),
        ) else {
            continue;
        };
        let ux = (x / 21_600.0).clamp(-0.5, 1.5);
        let uy = (y / 21_600.0).clamp(-0.5, 1.5);
        if pts
            .last()
            .is_some_and(|&(px, py)| (px - ux).abs() < 1e-4 && (py - uy).abs() < 1e-4)
        {
            continue;
        }
        pts.push((ux, uy));
    }
    if pts.len() >= 2
        && (pts[0].0 - pts[pts.len() - 1].0).abs() < 1e-4
        && (pts[0].1 - pts[pts.len() - 1].1).abs() < 1e-4
    {
        pts.pop();
    }
    if pts.len() < 3 {
        return Vec::new();
    }
    // Skip trivial unit-square polygons (`[0, 1] x [0, 1]`) so they use the fast bbox path.
    let is_unit_box = pts.len() == 4
        && pts.iter().all(|&(ux, uy)| {
            ((ux).abs() <= 0.015 || (ux - 1.0).abs() <= 0.015)
                && ((uy).abs() <= 0.015 || (uy - 1.0).abs() <= 0.015)
        });
    if is_unit_box {
        return Vec::new();
    }
    pts
}

fn parse_anchor_wrap(anchor: Node) -> (WrapMode, f64, f64, f64, f64, Vec<(f64, f64)>) {
    let mut wrap_node: Option<Node> = None;
    let mode = if let Some(n) = child_ns(anchor, WP_NS, "wrapSquare") {
        wrap_node = Some(n);
        WrapMode::Square(parse_wrap_side(n))
    } else if let Some(n) = child_ns(anchor, WP_NS, "wrapTight") {
        wrap_node = Some(n);
        WrapMode::Tight(parse_wrap_side(n))
    } else if let Some(n) = child_ns(anchor, WP_NS, "wrapThrough") {
        wrap_node = Some(n);
        WrapMode::Through(parse_wrap_side(n))
    } else if let Some(n) = child_ns(anchor, WP_NS, "wrapTopAndBottom") {
        wrap_node = Some(n);
        WrapMode::TopAndBottom
    } else {
        WrapMode::None
    };

    // ECMA-376 §20.4.2.15/18: `<wp:wrapTight>` and `<wp:wrapThrough>` wrap around `<wp:wrapPolygon>`
    // rather than adding the outer `<wp:anchor>`'s `<wp:effectExtent>` padding onto `distL`/`distR`.
    let eff_ext = wrap_node
        .and_then(|wn| child_ns(wn, WP_NS, "effectExtent"))
        .or_else(|| {
            if matches!(mode, WrapMode::Tight(_) | WrapMode::Through(_)) {
                None
            } else {
                child_ns(anchor, WP_NS, "effectExtent")
            }
        });

    let read_dist = |attr: &str, eff_attr: &str| -> f64 {
        let base_raw = wrap_node
            .and_then(|wn| wn.attribute(attr))
            .or_else(|| anchor.attribute(attr))
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(0);
        // Word occasionally serializes negative wrap distances as unsigned 32-bit values
        // (e.g. `4294967294` for `-2` EMU). Interpret values above `i32::MAX` as signed 32-bit.
        let base = if base_raw > i64::from(i32::MAX) {
            f64::from(base_raw as i32)
        } else {
            base_raw as f64
        }
        .clamp(0.0, 72.0 * 12_700.0);
        let eff = eff_ext
            .and_then(|e| e.attribute(eff_attr))
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0)
            .clamp(0.0, 36.0 * 12_700.0);
        ((base + eff) / 12_700.0).max(0.0)
    };

    let wrap_polygon = if matches!(mode, WrapMode::Tight(_) | WrapMode::Through(_)) {
        wrap_node.map(parse_wrap_polygon).unwrap_or_default()
    } else {
        Vec::new()
    };

    (
        mode,
        read_dist("distL", "l"),
        read_dist("distR", "r"),
        read_dist("distT", "t"),
        read_dist("distB", "b"),
        wrap_polygon,
    )
}

fn parse_anchor_pos_h(
    anchor: Node,
    avail_w: f64,
    page_w: f64,
    obj_w: f64,
) -> (AnchorRelH, f64, Option<ParaAlign>) {
    if matches!(anchor.attribute("simplePos"), Some("1" | "true")) {
        if let Some(sp) = child_ns(anchor, WP_NS, "simplePos") {
            let x = sp
                .attribute("x")
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0)
                / 12_700.0;
            return (AnchorRelH::Page, x, None);
        }
    }
    let Some(pos_h) = child_ns(anchor, WP_NS, "positionH") else {
        return (AnchorRelH::Column, 0.0, None);
    };
    let rel = match pos_h.attribute("relativeFrom").unwrap_or("column") {
        "page" => AnchorRelH::Page,
        "margin" => AnchorRelH::Margin,
        "leftMargin" | "insideMargin" => AnchorRelH::LeftMargin,
        "rightMargin" | "outsideMargin" => AnchorRelH::RightMargin,
        _ => AnchorRelH::Column,
    };
    if let Some(off) = child_ns(pos_h, WP_NS, "posOffset")
        .and_then(|n| n.text())
        .and_then(|t| t.trim().parse::<f64>().ok())
    {
        return (rel, off / 12_700.0, None);
    }
    if let Some(al) = child_ns(pos_h, WP_NS, "align").and_then(|n| n.text()) {
        let ref_w = if rel == AnchorRelH::Page {
            page_w
        } else {
            avail_w
        };
        let (align_kind, x) = match al.trim().to_ascii_lowercase().as_str() {
            "center" => (ParaAlign::Center, ((ref_w - obj_w) * 0.5).max(0.0)),
            "right" | "outside" => (ParaAlign::Right, (ref_w - obj_w).max(0.0)),
            _ => (ParaAlign::Left, 0.0),
        };
        return (rel, x, Some(align_kind));
    }
    (rel, 0.0, None)
}

fn parse_anchor_pos_v(
    anchor: Node,
    page_h: f64,
    mar_top: f64,
    mar_bottom: f64,
    obj_h: f64,
) -> (AnchorRelV, f64, Option<CellVAlign>) {
    if matches!(anchor.attribute("simplePos"), Some("1" | "true")) {
        if let Some(sp) = child_ns(anchor, WP_NS, "simplePos") {
            let y = sp
                .attribute("y")
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(0.0)
                / 12_700.0;
            return (AnchorRelV::Page, y, None);
        }
    }
    let Some(pos_v) = child_ns(anchor, WP_NS, "positionV") else {
        return (AnchorRelV::Paragraph, 0.0, None);
    };
    let rel = match pos_v.attribute("relativeFrom").unwrap_or("paragraph") {
        "page" => AnchorRelV::Page,
        "topMargin" => AnchorRelV::TopMargin,
        "bottomMargin" => AnchorRelV::BottomMargin,
        "margin" => AnchorRelV::Margin,
        "line" => AnchorRelV::Line,
        _ => AnchorRelV::Paragraph,
    };
    if let Some(off_pt) = child_ns(pos_v, WP_NS, "posOffset")
        .and_then(|n| n.text())
        .and_then(|t| t.trim().parse::<f64>().ok())
        .map(|v| v / 12_700.0)
    {
        return (rel, off_pt, None);
    }
    if let Some(al) = child_ns(pos_v, WP_NS, "align").and_then(|n| n.text()) {
        let ref_h = match rel {
            AnchorRelV::Page => page_h,
            AnchorRelV::TopMargin => mar_top,
            AnchorRelV::BottomMargin => mar_bottom,
            AnchorRelV::Margin | AnchorRelV::Paragraph | AnchorRelV::Line => {
                (page_h - mar_top - mar_bottom).max(36.0)
            }
        };
        let (align_kind, y) = match al.trim().to_ascii_lowercase().as_str() {
            "center" => (CellVAlign::Center, ((ref_h - obj_h) * 0.5).max(0.0)),
            "bottom" | "outside" => (CellVAlign::Bottom, (ref_h - obj_h).max(0.0)),
            _ => (CellVAlign::Top, 0.0),
        };
        return (rel, y, Some(align_kind));
    }
    (rel, 0.0, None)
}

fn apply_drawing_color_transforms(base: RgbColor, clr_node: Node) -> RgbColor {
    let mut r = f64::from(base.r) / 255.0;
    let mut g = f64::from(base.g) / 255.0;
    let mut b = f64::from(base.b) / 255.0;
    let mut alpha = 1.0f64;

    let read_pct = |n: Node| -> Option<f64> {
        n.attribute("val")
            .and_then(|s| s.parse::<f64>().ok())
            .map(|v| v / 100_000.0)
    };

    let mut lum_mod: Option<f64> = None;
    let mut lum_off: Option<f64> = None;
    let mut tint: Option<f64> = None;
    let mut shade: Option<f64> = None;

    for ch in clr_node.children().filter(|c| c.is_element()) {
        match ch.tag_name().name() {
            "lumMod" => lum_mod = read_pct(ch),
            "lumOff" => lum_off = read_pct(ch),
            "tint" => tint = read_pct(ch),
            "shade" => shade = read_pct(ch),
            "alpha" => {
                if let Some(a) = read_pct(ch) {
                    alpha = a.clamp(0.0, 1.0);
                }
            }
            _ => {}
        }
    }

    if let Some(t) = tint {
        let t = t.clamp(0.0, 1.0);
        r = r * t + (1.0 - t);
        g = g * t + (1.0 - t);
        b = b * t + (1.0 - t);
    }
    if let Some(s) = shade {
        let s = s.clamp(0.0, 1.0);
        r *= s;
        g *= s;
        b *= s;
    }
    if lum_mod.is_some() || lum_off.is_some() {
        let (h, s, mut l) = rgb_to_hsl(r, g, b);
        if let Some(lm) = lum_mod {
            l *= lm;
        }
        if let Some(lo) = lum_off {
            l += lo;
        }
        l = l.clamp(0.0, 1.0);
        let (nr, ng, nb) = hsl_to_rgb(h, s, l);
        r = nr;
        g = ng;
        b = nb;
    }
    if alpha < 0.999 {
        // Composite translucent fills against white paper background.
        r = r * alpha + (1.0 - alpha);
        g = g * alpha + (1.0 - alpha);
        b = b * alpha + (1.0 - alpha);
    }

    RgbColor {
        r: (r.clamp(0.0, 1.0) * 255.0).round() as u8,
        g: (g.clamp(0.0, 1.0) * 255.0).round() as u8,
        b: (b.clamp(0.0, 1.0) * 255.0).round() as u8,
    }
}

fn rgb_to_hsl(r: f64, g: f64, b: f64) -> (f64, f64, f64) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d < 1e-7 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let h = if (max - r).abs() < 1e-7 {
        ((g - b) / d + if g < b { 6.0 } else { 0.0 }) / 6.0
    } else if (max - g).abs() < 1e-7 {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    (h, s, l)
}

fn hsl_to_rgb(h: f64, s: f64, l: f64) -> (f64, f64, f64) {
    if s < 1e-7 {
        return (l, l, l);
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let hue2rgb = |mut t: f64| -> f64 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    (hue2rgb(h + 1.0 / 3.0), hue2rgb(h), hue2rgb(h - 1.0 / 3.0))
}

fn parse_color_node(container: Node, theme_colors: &HashMap<String, String>) -> Option<RgbColor> {
    if let Some(srgb) = child_ns(container, A_NS, "srgbClr") {
        let base = srgb.attribute("val").and_then(RgbColor::parse_hex)?;
        return Some(apply_drawing_color_transforms(base, srgb));
    }
    if let Some(scheme) = child_ns(container, A_NS, "schemeClr") {
        let val = scheme.attribute("val")?;
        let key = match val {
            "tx1" => "dk1",
            "bg1" => "lt1",
            "tx2" => "dk2",
            "bg2" => "lt2",
            other => other,
        };
        let base = theme_colors
            .get(key)
            .and_then(|hex| RgbColor::parse_hex(hex))
            .or_else(|| match key {
                "dk1" => Some(RgbColor::BLACK),
                "lt1" => Some(RgbColor::WHITE),
                _ => None,
            })?;
        return Some(apply_drawing_color_transforms(base, scheme));
    }
    if let Some(sys) = child_ns(container, A_NS, "sysClr") {
        let base = sys
            .attribute("lastClr")
            .and_then(RgbColor::parse_hex)
            .or_else(|| match sys.attribute("val") {
                Some("windowText" | "btnText" | "captionText" | "infoText" | "menuText") => {
                    Some(RgbColor::BLACK)
                }
                Some("window" | "btnFace" | "btnHighlight" | "infoBk" | "menu") => {
                    Some(RgbColor::WHITE)
                }
                _ => None,
            })?;
        return Some(apply_drawing_color_transforms(base, sys));
    }
    None
}

fn parse_drawing_color(parent: Node, theme_colors: &HashMap<String, String>) -> Option<RgbColor> {
    if let Some(solid) = child_ns(parent, A_NS, "solidFill") {
        return parse_color_node(solid, theme_colors);
    }
    if let Some(grad) = child_ns(parent, A_NS, "gradFill") {
        if let Some(gs_lst) = child_ns(grad, A_NS, "gsLst") {
            let mut stops: Vec<RgbColor> = gs_lst
                .children()
                .filter(|c| c.is_element() && c.tag_name().name() == "gs")
                .filter_map(|gs| parse_color_node(gs, theme_colors))
                .collect();
            if !stops.is_empty() {
                return Some(stops.remove(stops.len() / 2));
            }
        }
    }
    None
}

/// Applies ECMA-376 `<w:fitText w:val="..." w:id="..."/>` character expansion across contiguous
/// runs in a paragraph sharing the same `fitText` target width.
fn apply_fit_text_groups(p_el: Node, inlines: &mut [InlineIR]) {
    let mut fit_groups: Vec<(f64, String)> = Vec::new();
    let mut cur_id: Option<(f64, Option<String>)> = None;
    let mut cur_text = String::new();

    for ch in p_el.children().filter(|c| is_w(*c, "r")) {
        let ft = child_w(ch, "rPr")
            .and_then(|rpr| child_w(rpr, "fitText"))
            .and_then(|f| {
                let w = int_attr(Some(f), "val").filter(|&v| v > 0)? as f64 / 20.0;
                let id = attr_w(f, "id").map(str::to_owned);
                Some((w, id))
            });
        let rtxt = iter_text(ch);
        match ft {
            Some((w, id)) => {
                let same_group = cur_id.as_ref().is_some_and(|(cw, cid)| {
                    (*cw - w).abs() < 0.05 && cid.is_some() && cid == &id
                });
                if !same_group {
                    if let Some((pw, _)) = cur_id.take() {
                        if !cur_text.is_empty() {
                            fit_groups.push((pw, std::mem::take(&mut cur_text)));
                        }
                    }
                    cur_id = Some((w, id));
                }
                cur_text.push_str(&rtxt);
            }
            None => {
                if let Some((pw, _)) = cur_id.take() {
                    if !cur_text.is_empty() {
                        fit_groups.push((pw, std::mem::take(&mut cur_text)));
                    }
                }
            }
        }
    }
    if let Some((pw, _)) = cur_id {
        if !cur_text.is_empty() {
            fit_groups.push((pw, cur_text));
        }
    }
    if fit_groups.is_empty() {
        return;
    }

    // Match each fitText group's concatenated text against contiguous `InlineIR::Text` runs.
    let mut search_from = 0usize;
    for (target_w, full_txt) in fit_groups {
        let total_chars = full_txt.chars().count();
        if total_chars < 2 {
            continue;
        }
        let mut matched_span: Option<(usize, usize)> = None;
        for start in search_from..inlines.len() {
            let mut acc = String::new();
            for end in start..inlines.len() {
                if let InlineIR::Text(tr) = &inlines[end] {
                    acc.push_str(&tr.text);
                    if acc == full_txt {
                        matched_span = Some((start, end));
                        break;
                    }
                    if !full_txt.starts_with(&acc) {
                        break;
                    }
                } else {
                    break;
                }
            }
            if matched_span.is_some() {
                break;
            }
        }
        let Some((s, e)) = matched_span else {
            continue;
        };
        search_from = e + 1;
        // When Word already pre-scaled the run (`w:w < 100`) alongside `<w:fitText>`, preserve
        // its authored horizontal condensation instead of overriding it with estimated tracking.
        let has_pre_scale = inlines[s..=e].iter().any(|item| {
            matches!(item, InlineIR::Text(tr) if tr.style.text_scale_pct < 100)
        });
        if has_pre_scale {
            for item in &mut inlines[s..=e] {
                if let InlineIR::Text(tr) = item {
                    tr.style.cjk_extra_tracking_pt = 0.0;
                    tr.style.skip_doc_grid_char_delta = true;
                }
            }
            continue;
        }
        // Estimate natural glyph sum (1.0em for East Asian fullwidth scalars, ~0.55em otherwise).
        let mut nat_w = 0.0f64;
        for item in &inlines[s..=e] {
            if let InlineIR::Text(tr) = item {
                let sz = tr.style.size_pt;
                for c in tr.text.chars() {
                    let cp = c as u32;
                    nat_w += if cp >= 0x2E80 { sz } else { sz * 0.55 };
                }
            }
        }
        // MS-OI29500 §17.3.2.14: `<w:fitText>` overrides explicit run `w:spacing` and
        // `<w:docGrid w:charSpace>`, scaling down when natural text exceeds `w:val` or
        // distributing extra character spacing when natural text is narrower than `w:val`.
        if nat_w > target_w + 0.5 && nat_w > 0.1 {
            let ratio = target_w / nat_w;
            for item in &mut inlines[s..=e] {
                if let InlineIR::Text(tr) = item {
                    let orig = tr.style.text_scale_pct;
                    let scaled = (f64::from(orig) * ratio).floor().clamp(10.0, f64::from(orig)) as u16;
                    tr.style.tracking_pt = 0.0;
                    tr.style.cjk_extra_tracking_pt = 0.0;
                    tr.style.text_scale_pct = scaled;
                    tr.style.skip_doc_grid_char_delta = true;
                }
            }
            continue;
        }
        if target_w <= nat_w + 0.5 {
            for item in &mut inlines[s..=e] {
                if let InlineIR::Text(tr) = item {
                    tr.style.tracking_pt = 0.0;
                    tr.style.cjk_extra_tracking_pt = 0.0;
                    tr.style.skip_doc_grid_char_delta = true;
                }
            }
            continue;
        }
        let gap_per_char = (target_w - nat_w) / (total_chars as f64 - 1.0);
        // Apply `gap_per_char` to all chars except the very last char of the group.
        let mut seen = 0usize;
        for item in &mut inlines[s..=e] {
            if let InlineIR::Text(tr) = item {
                tr.style.skip_doc_grid_char_delta = true;
                tr.style.cjk_extra_tracking_pt = 0.0;
                let n = tr.text.chars().count();
                if seen + n < total_chars {
                    tr.style.tracking_pt = gap_per_char;
                } else if n == 1 {
                    tr.style.tracking_pt = 0.0;
                } else {
                    // Multi-char final run: distribute slightly conservatively.
                    tr.style.tracking_pt = gap_per_char * ((n - 1) as f64 / n as f64);
                }
                seen += n;
            }
        }
    }
}

fn parse_drawing_shape_appearance(
    anchor: Node,
    theme_colors: &HashMap<String, String>,
) -> (Option<RgbColor>, Option<BorderStroke>) {
    let Some(sp_pr) = anchor
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "spPr")
    else {
        return (None, None);
    };

    let shape_style = anchor
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "style");

    let fill_color = if child_ns(sp_pr, A_NS, "noFill").is_some() {
        None
    } else {
        parse_drawing_color(sp_pr, theme_colors).or_else(|| {
            let fref = shape_style.and_then(|st| child_ns(st, A_NS, "fillRef"))?;
            let idx: u32 = fref.attribute("idx").and_then(|v| v.parse().ok()).unwrap_or(0);
            if idx == 0 {
                return None;
            }
            parse_color_node(fref, theme_colors)
        })
    };

    let ln_node = child_ns(sp_pr, A_NS, "ln");
    let ln_has_nofill = ln_node.is_some_and(|ln| child_ns(ln, A_NS, "noFill").is_some());
    let border = if ln_has_nofill {
        None
    } else {
        let explicit_color = ln_node.and_then(|ln| parse_drawing_color(ln, theme_colors));
        let style_ln_color = if explicit_color.is_some() {
            None
        } else {
            shape_style
                .and_then(|st| child_ns(st, A_NS, "lnRef"))
                .and_then(|lref| {
                    let idx: u32 = lref.attribute("idx").and_then(|v| v.parse().ok()).unwrap_or(0);
                    if idx == 0 {
                        None
                    } else {
                        parse_color_node(lref, theme_colors)
                    }
                })
        };
        explicit_color.or(style_ln_color).map(|color| {
            let width_pt = ln_node
                .and_then(|ln| ln.attribute("w"))
                .and_then(|s| s.parse::<f64>().ok())
                .map(|v| (v / 12_700.0).clamp(0.25, 12.0))
                .unwrap_or(0.75);
            let dash = ln_node
                .and_then(|ln| child_ns(ln, A_NS, "prstDash"))
                .and_then(|d| d.attribute("val"))
                .map(|v| {
                    let low = v.to_ascii_lowercase();
                    if low.contains("dot") && !low.contains("dash") {
                        DashKind::Dotted
                    } else if low.contains("dash") {
                        DashKind::Dashed
                    } else {
                        DashKind::Solid
                    }
                })
                .unwrap_or(DashKind::Solid);
            BorderStroke {
                width_pt,
                color,
                dash,
                space_pt: 0.0,
            }
        })
    };

    (fill_color, border)
}

fn parse_floating_table_pr(tbl_pr: Option<Node>) -> Option<FloatingTablePrIR> {
    let tblp = tbl_pr.and_then(|pr| child_w(pr, "tblpPr"))?;
    let tblp_x_pt = parse_ooxml_measure_pt(tblp, "tblpX");
    let tblp_y_pt = parse_ooxml_measure_pt(tblp, "tblpY");
    let x_spec = attr_w(tblp, "tblpXSpec").and_then(|v| match v.to_ascii_lowercase().as_str() {
        "left" | "inside" => Some(ParaAlign::Left),
        "center" => Some(ParaAlign::Center),
        "right" | "outside" => Some(ParaAlign::Right),
        _ => None,
    });
    let y_spec = attr_w(tblp, "tblpYSpec").and_then(|v| match v.to_ascii_lowercase().as_str() {
        "top" | "inside" => Some(CellVAlign::Top),
        "center" => Some(CellVAlign::Center),
        "bottom" | "outside" => Some(CellVAlign::Bottom),
        _ => None,
    });
    // ECMA-376 §17.4.57: when `horzAnchor`/`vertAnchor` is omitted alongside a relative
    // placement spec (`tblpXSpec`/`tblpYSpec`, e.g. `tblpYSpec="bottom"`), Word anchors to `margin`.
    let horz_anchor = match attr_w(tblp, "horzAnchor") {
        Some("page") => AnchorRelH::Page,
        Some("margin") => AnchorRelH::Margin,
        Some(_) => AnchorRelH::Column,
        None if x_spec.is_some() => AnchorRelH::Margin,
        None => AnchorRelH::Column,
    };
    let vert_anchor = match attr_w(tblp, "vertAnchor") {
        Some("page") => AnchorRelV::Page,
        Some("margin") => AnchorRelV::Margin,
        Some(_) => AnchorRelV::Paragraph,
        None if y_spec.is_some() => AnchorRelV::Margin,
        None => AnchorRelV::Paragraph,
    };
    let left_from_text_pt = parse_ooxml_measure_pt(tblp, "leftFromText")
        .unwrap_or(0.0)
        .max(0.0);
    let right_from_text_pt = parse_ooxml_measure_pt(tblp, "rightFromText")
        .unwrap_or(0.0)
        .max(0.0);
    let top_from_text_pt = parse_ooxml_measure_pt(tblp, "topFromText")
        .unwrap_or(0.0)
        .max(0.0);
    let bottom_from_text_pt = parse_ooxml_measure_pt(tblp, "bottomFromText")
        .unwrap_or(0.0)
        .max(0.0);

    Some(FloatingTablePrIR {
        horz_anchor,
        vert_anchor,
        tblp_x_pt,
        tblp_y_pt,
        x_spec,
        y_spec,
        left_from_text_pt,
        right_from_text_pt,
        top_from_text_pt,
        bottom_from_text_pt,
    })
}

fn parse_vml_wrap_mode(shape_node: Node) -> WrapMode {
    let Some(wrap) = shape_node
        .children()
        .find(|c| c.is_element() && c.tag_name().name() == "wrap")
    else {
        return WrapMode::None;
    };
    let wtype = wrap.attribute("type").unwrap_or("none").to_ascii_lowercase();
    let side = match wrap.attribute("side").unwrap_or("both").to_ascii_lowercase().as_str() {
        "left" => WrapSide::Left,
        "right" => WrapSide::Right,
        "largest" => WrapSide::Largest,
        _ => WrapSide::BothSides,
    };
    match wtype.as_str() {
        "square" => WrapMode::Square(side),
        "tight" => WrapMode::Tight(side),
        "through" => WrapMode::Through(side),
        "topandbottom" => WrapMode::TopAndBottom,
        _ => WrapMode::None,
    }
}

fn parse_vml_color(raw: &str) -> Option<RgbColor> {
    let trimmed = raw.split('[').next().unwrap_or(raw).trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    if let Some(hex) = trimmed.strip_prefix('#') {
        if hex.len() == 6 {
            return RgbColor::parse_hex(hex);
        }
        if hex.len() == 3 {
            let bytes = hex.as_bytes();
            let expanded = format!(
                "{0}{0}{1}{1}{2}{2}",
                bytes[0] as char, bytes[1] as char, bytes[2] as char
            );
            return RgbColor::parse_hex(&expanded);
        }
    }
    if let Some(c) = RgbColor::parse_highlight_name(trimmed) {
        return Some(c);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "silver" => Some(RgbColor { r: 192, g: 192, b: 192 }),
        "gray" | "grey" => Some(RgbColor { r: 128, g: 128, b: 128 }),
        "maroon" => Some(RgbColor { r: 128, g: 0, b: 0 }),
        "purple" => Some(RgbColor { r: 128, g: 0, b: 128 }),
        "fuchsia" => Some(RgbColor { r: 255, g: 0, b: 255 }),
        "lime" => Some(RgbColor { r: 0, g: 255, b: 0 }),
        "olive" => Some(RgbColor { r: 128, g: 128, b: 0 }),
        "navy" => Some(RgbColor { r: 0, g: 0, b: 128 }),
        "teal" => Some(RgbColor { r: 0, g: 128, b: 128 }),
        "aqua" => Some(RgbColor { r: 0, g: 255, b: 255 }),
        "orange" => Some(RgbColor { r: 255, g: 165, b: 0 }),
        _ => RgbColor::parse_hex(trimmed),
    }
}

fn parse_vml_shape_appearance(shape_node: Node) -> (Option<RgbColor>, Option<BorderStroke>) {
    let filled = !matches!(shape_node.attribute("filled"), Some("f" | "false" | "0"))
        && !shape_node
            .children()
            .find(|c| c.is_element() && c.tag_name().name() == "fill")
            .is_some_and(|f| matches!(f.attribute("on"), Some("f" | "false" | "0")));
    let fill_color = if filled {
        shape_node
            .attribute("fillcolor")
            .and_then(parse_vml_color)
            .or_else(|| {
                shape_node
                    .children()
                    .find(|c| c.is_element() && c.tag_name().name() == "fill")
                    .and_then(|f| f.attribute("color"))
                    .and_then(parse_vml_color)
            })
    } else {
        None
    };
    let stroke_el = shape_node
        .children()
        .find(|c| c.is_element() && c.tag_name().name() == "stroke");
    let stroked = !matches!(shape_node.attribute("stroked"), Some("f" | "false" | "0"))
        && !stroke_el.is_some_and(|s| matches!(s.attribute("on"), Some("f" | "false" | "0")));
    let border = if stroked {
        let color = shape_node
            .attribute("strokecolor")
            .and_then(parse_vml_color)
            .or_else(|| stroke_el.and_then(|s| s.attribute("color")).and_then(parse_vml_color))
            .or_else(|| {
                if shape_node.tag_name().name() == "line"
                    || shape_node.attribute("strokeweight").is_some()
                {
                    Some(RgbColor::BLACK)
                } else {
                    None
                }
            });
        color.map(|c| {
            let width_pt = shape_node
                .attribute("strokeweight")
                .or_else(|| stroke_el.and_then(|s| s.attribute("weight")))
                .and_then(parse_css_pt)
                .unwrap_or(0.75)
                .clamp(0.25, 12.0);
            let dash = stroke_el
                .and_then(|s| s.attribute("dashstyle"))
                .map(|d| {
                    let low = d.to_ascii_lowercase();
                    if low.contains("dot") && !low.contains("dash") {
                        DashKind::Dotted
                    } else if low.contains("dash") {
                        DashKind::Dashed
                    } else {
                        DashKind::Solid
                    }
                })
                .unwrap_or(DashKind::Solid);
            BorderStroke {
                width_pt,
                color: c,
                dash,
                space_pt: 0.0,
            }
        })
    } else {
        None
    };
    (fill_color, border)
}

fn parse_vml_coord_pair(raw: Option<&str>) -> Option<(f64, f64)> {
    let s = raw?.trim();
    let (a, b) = s.split_once(',')?;
    Some((a.trim().parse::<f64>().ok()?, b.trim().parse::<f64>().ok()?))
}

fn parse_vml_point(raw: Option<&str>, in_group: bool) -> Option<(f64, f64)> {
    let s = raw?.trim();
    let (a, b) = s.split_once(',')?;
    if in_group {
        Some((
            a.trim().parse::<f64>().ok().or_else(|| parse_css_pt(a.trim()))?,
            b.trim().parse::<f64>().ok().or_else(|| parse_css_pt(b.trim()))?,
        ))
    } else {
        Some((parse_css_pt(a.trim())?, parse_css_pt(b.trim())?))
    }
}

fn parse_vml_style_number(style: &str, target_key: &str) -> Option<f64> {
    for item in style.split(';') {
        let Some((k, v)) = item.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(target_key) {
            let val = v.trim();
            if let Ok(num) = val.parse::<f64>() {
                return Some(num);
            }
            if let Some(pt) = parse_css_pt(val) {
                return Some(pt);
            }
        }
    }
    None
}

fn parse_vml_textbox_inset(shape_node: Node) -> (f64, f64, f64, f64) {
    let Some(tb) = shape_node
        .children()
        .find(|c| c.is_element() && c.tag_name().name() == "textbox")
    else {
        return (7.2, 7.2, 3.6, 3.6);
    };
    let Some(inset) = tb.attribute("inset") else {
        return (7.2, 7.2, 3.6, 3.6);
    };
    let parts: Vec<f64> = inset
        .split(',')
        .filter_map(|p| parse_css_pt(p.trim()))
        .collect();
    if parts.len() == 4 {
        (parts[0].max(0.0), parts[2].max(0.0), parts[1].max(0.0), parts[3].max(0.0))
    } else {
        (7.2, 7.2, 3.6, 3.6)
    }
}

fn extract_empty_sdt_checkbox<'a>(sdt: Node<'a, '_>) -> Option<(char, Option<&'a str>)> {
    let props = child_w(sdt, "sdtPr")?;
    let checkbox = child_ns(props, W14_NS, "checkbox")?;
    if child_w(sdt, "sdtContent").is_some_and(|content| {
        !iter_text(content).trim().is_empty() || desc_ns(content, W_NS, "sym").is_some()
    }) {
        return None;
    }
    let checked = child_ns(checkbox, W14_NS, "checked")
        .and_then(|state| attr_ns(state, W14_NS, "val"))
        .is_some_and(|value| matches!(value, "1" | "true" | "on"));
    let symbol = child_ns(
        checkbox,
        W14_NS,
        if checked { "checkedState" } else { "uncheckedState" },
    );
    let custom = symbol.and_then(|state| {
        let value = u32::from_str_radix(attr_ns(state, W14_NS, "val")?, 16).ok()?;
        Some((char::from_u32(value)?, attr_ns(state, W14_NS, "font")))
    });
    Some(custom.unwrap_or((if checked { '\u{2612}' } else { '\u{2610}' }, None)))
}

fn parse_ff_data(fld_char: Node, default_size_pt: f64) -> (Option<(bool, f64)>, Option<String>) {
    let Some(data) = child_w(fld_char, "ffData") else {
        return (None, None);
    };
    if let Some(cb) = child_w(data, "checkBox") {
        let selected = child_w(cb, "checked").or_else(|| child_w(cb, "default"));
        let checked = onoff(selected, false);
        let sz_pt = int_attr(child_w(cb, "size"), "val")
            .filter(|&s| s > 0)
            .map(|s| (s as f64 / 2.0).clamp(6.0, 36.0))
            .unwrap_or_else(|| (default_size_pt * 0.85).clamp(7.0, 24.0));
        return (Some((checked, sz_pt)), None);
    }
    if let Some(dd) = child_w(data, "ddList") {
        let idx = int_attr(child_w(dd, "result").or_else(|| child_w(dd, "default")), "val")
            .unwrap_or(0)
            .max(0) as usize;
        if let Some(entry) = dd
            .children()
            .filter(|n| is_w(*n, "listEntry"))
            .nth(idx)
            .and_then(|n| attr_w(n, "val"))
        {
            return (None, Some(entry.to_string()));
        }
    }
    (None, None)
}

fn build_form_checkbox_svg(size_pt: f64, checked: bool, color: RgbColor) -> String {
    let s = size_pt.clamp(6.0, 36.0);
    let sw = (s * 0.08).clamp(0.5, 1.5);
    let ins = sw * 0.5;
    let rw = (s - sw).max(1.0);
    let hex = format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b);
    let cross = if checked {
        let p0 = s * 0.18;
        let p1 = s * 0.82;
        let csw = (s * 0.11).clamp(0.65, 1.8);
        format!(
            "<line x1=\"{p0:.3}\" y1=\"{p0:.3}\" x2=\"{p1:.3}\" y2=\"{p1:.3}\" stroke=\"{hex}\" stroke-width=\"{csw:.3}\"/><line x1=\"{p1:.3}\" y1=\"{p0:.3}\" x2=\"{p0:.3}\" y2=\"{p1:.3}\" stroke=\"{hex}\" stroke-width=\"{csw:.3}\"/>"
        )
    } else {
        String::new()
    };
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{s:.3}\" height=\"{s:.3}\" viewBox=\"0 0 {s:.3} {s:.3}\"><rect x=\"{ins:.3}\" y=\"{ins:.3}\" width=\"{rw:.3}\" height=\"{rw:.3}\" fill=\"none\" stroke=\"{hex}\" stroke-width=\"{sw:.3}\"/>{cross}</svg>"
    )
}

fn parse_vml_size(style: &str) -> Option<(f64, f64)> {
    let mut w = None;
    let mut h = None;
    for item in style.split(';') {
        let Some((k, v)) = item.split_once(':') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = parse_css_pt(v.trim());
        if key == "width" {
            w = val;
        } else if key == "height" {
            h = val;
        }
    }
    Some((w?.max(1.0), h?.max(1.0)))
}

fn parse_vml_position(
    style: &str,
    avail_w: f64,
    obj_w: f64,
) -> (AnchorRelH, f64, Option<ParaAlign>, AnchorRelV, f64, Option<CellVAlign>) {
    let mut left_pt = 0.0f64;
    let mut top_pt = 0.0f64;
    let mut rel_h = AnchorRelH::Column;
    let mut rel_v = AnchorRelV::Paragraph;
    let mut h_align: Option<ParaAlign> = None;
    let mut v_align: Option<CellVAlign> = None;

    for item in style.split(';') {
        let Some((k, v)) = item.split_once(':') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        match key.as_str() {
            "margin-left" | "left" => {
                if let Some(p) = parse_css_pt(val) {
                    left_pt = p;
                }
            }
            "margin-top" | "top" => {
                if let Some(p) = parse_css_pt(val) {
                    top_pt = p;
                }
            }
            "mso-position-horizontal-relative" => {
                if val.eq_ignore_ascii_case("page") {
                    rel_h = AnchorRelH::Page;
                } else if val.contains("margin") {
                    rel_h = AnchorRelH::Margin;
                }
            }
            "mso-position-vertical-relative" => {
                if val.eq_ignore_ascii_case("page") {
                    rel_v = AnchorRelV::Page;
                } else if val.contains("margin") {
                    rel_v = AnchorRelV::Margin;
                }
            }
            "mso-position-horizontal" => {
                match val.to_ascii_lowercase().as_str() {
                    "right" | "outside" => h_align = Some(ParaAlign::Right),
                    "center" => h_align = Some(ParaAlign::Center),
                    "left" | "inside" => h_align = Some(ParaAlign::Left),
                    _ => {}
                }
            }
            "mso-position-vertical" => {
                match val.to_ascii_lowercase().as_str() {
                    "top" | "inside" => v_align = Some(CellVAlign::Top),
                    "center" => v_align = Some(CellVAlign::Center),
                    "bottom" | "outside" => v_align = Some(CellVAlign::Bottom),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if let Some(al) = h_align {
        match al {
            ParaAlign::Right => left_pt = (avail_w - obj_w).max(0.0),
            ParaAlign::Center => left_pt = ((avail_w - obj_w) * 0.5).max(0.0),
            _ => left_pt = 0.0,
        }
    }
    (rel_h, left_pt, h_align, rel_v, top_pt, v_align)
}

fn parse_vml_fixed_fraction(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if let Some(f) = s.strip_suffix('f').or_else(|| s.strip_suffix('F')) {
        f.trim().parse::<f64>().ok().map(|v| v / 65_536.0)
    } else if let Some(p) = s.strip_suffix('%') {
        p.trim().parse::<f64>().ok().map(|v| v / 100.0)
    } else {
        s.parse::<f64>().ok()
    }
}

fn extract_vml_imagedata_tone(imagedata: Node) -> (f64, f64, bool) {
    let gain = imagedata
        .attribute("gain")
        .and_then(parse_vml_fixed_fraction)
        .unwrap_or(1.0);
    let blacklevel = imagedata
        .attribute("blacklevel")
        .and_then(parse_vml_fixed_fraction)
        .unwrap_or(0.0);
    let grayscale = imagedata
        .attribute("grayscale")
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "t" | "true" | "1"));
    (gain, blacklevel, grayscale)
}

fn extract_blip_tone(blip: Node) -> (f64, f64, bool) {
    let mut gain = 1.0f64;
    let mut blacklevel = 0.0f64;
    let mut grayscale = false;
    for ch in blip.children().filter(Node::is_element) {
        if is_ns(ch, A_NS, "lum") {
            let bright = ch
                .attribute("bright")
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.0)
                / 100_000.0;
            let contrast = ch
                .attribute("contrast")
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.0)
                / 100_000.0;
            gain = (1.0 + contrast).clamp(0.0, 4.0);
            blacklevel = (bright * 0.5).clamp(-1.0, 1.0);
        } else if is_ns(ch, A_NS, "grayscl") {
            grayscale = true;
        }
    }
    (gain, blacklevel, grayscale)
}

fn apply_image_tone_transform(
    raw: &[u8],
    gain: f64,
    blacklevel: f64,
    grayscale: bool,
) -> Option<Vec<u8>> {
    let mut rgba = image::load_from_memory(raw).ok()?.to_rgba8();
    let washout = gain < 1.0 && blacklevel > 0.0;
    for px in rgba.pixels_mut() {
        if px[3] == 0 {
            continue;
        }
        let mut rgb = [
            f64::from(px[0]) / 255.0,
            f64::from(px[1]) / 255.0,
            f64::from(px[2]) / 255.0,
        ];
        if grayscale {
            let lum = 0.299 * rgb[0] + 0.587 * rgb[1] + 0.114 * rgb[2];
            rgb = [lum, lum, lum];
        }
        for (i, v) in rgb.into_iter().enumerate() {
            let out = if washout {
                ((v + blacklevel) * gain + (1.0 - gain)).clamp(0.0, 1.0)
            } else {
                ((v - 0.5) * gain + 0.5 + blacklevel).clamp(0.0, 1.0)
            };
            px[i] = (out * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    let mut out_bytes = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut out_bytes);
    image::DynamicImage::ImageRgba8(rgba)
        .write_to(&mut cursor, image::ImageFormat::Png)
        .ok()?;
    Some(out_bytes)
}

fn parse_css_pt(raw: &str) -> Option<f64> {
    let low = raw.trim().to_ascii_lowercase();
    let (num, mult) = if let Some(s) = low.strip_suffix("pt") {
        (s, 1.0)
    } else if let Some(s) = low.strip_suffix("in") {
        (s, 72.0)
    } else if let Some(s) = low.strip_suffix("cm") {
        (s, 72.0 / 2.54)
    } else if let Some(s) = low.strip_suffix("mm") {
        (s, 72.0 / 25.4)
    } else if let Some(s) = low.strip_suffix("px") {
        (s, 0.75)
    } else {
        (low.as_str(), 1.0)
    };
    num.trim().parse::<f64>().ok().map(|v| v * mult)
}

fn count_max_table_columns(rows: &[Node], cached_grid_len: usize) -> usize {
    let mut max_cols = 0usize;
    let before_limit = if cached_grid_len == 0 {
        4096
    } else {
        cached_grid_len
    };
    for &tr in rows {
        let tr_pr = child_w(tr, "trPr");
        let raw_before = tr_pr
            .and_then(|pr| child_w(pr, "gridBefore"))
            .and_then(|n| int_attr(Some(n), "val"))
            .unwrap_or(0)
            .max(0) as usize;
        let grid_before = if raw_before < before_limit {
            raw_before
        } else {
            0
        };
        let mut cells = Vec::new();
        collect_row_cells(tr, &mut cells);
        let cell_end: usize = grid_before
            + cells
                .into_iter()
                .map(|tc| {
                    child_w(tc, "tcPr")
                        .and_then(|pr| child_w(pr, "gridSpan"))
                        .and_then(|n| int_attr(Some(n), "val"))
                        .unwrap_or(1)
                        .max(1) as usize
                })
                .sum::<usize>();
        let raw_after = tr_pr
            .and_then(|pr| child_w(pr, "gridAfter"))
            .and_then(|n| int_attr(Some(n), "val"))
            .unwrap_or(0)
            .max(0) as usize;
        let grid_after = if cached_grid_len == 0 || raw_after == cached_grid_len.saturating_sub(cell_end) {
            raw_after
        } else {
            0
        };
        max_cols = max_cols.max(cell_end + grid_after);
    }
    max_cols
}

fn fill_column_widths_from_cells(
    rows: &[Node],
    grid_cols: &mut [f64],
    explicit_tbl_w_pt: Option<f64>,
    avail_w: f64,
) {
    let n_cols = grid_cols.len();
    if n_cols == 0 {
        return;
    }
    let target_total = explicit_tbl_w_pt.unwrap_or(avail_w).max(36.0);

    // Gather explicit single-column cell widths when `tblGrid` entries are missing or zero.
    for &tr in rows {
        let mut col = child_w(tr, "trPr")
            .and_then(|pr| child_w(pr, "gridBefore"))
            .and_then(|n| int_attr(Some(n), "val"))
            .unwrap_or(0)
            .max(0) as usize;
        let mut cells = Vec::new();
        collect_row_cells(tr, &mut cells);
        for tc in cells {
            if col >= n_cols {
                break;
            }
            let tc_pr = child_w(tc, "tcPr");
            let span = tc_pr
                .and_then(|pr| child_w(pr, "gridSpan"))
                .and_then(|n| int_attr(Some(n), "val"))
                .unwrap_or(1)
                .max(1) as usize;
            if span == 1 && grid_cols[col] <= 0.5 {
                if let Some(tc_w) = tc_pr.and_then(|pr| child_w(pr, "tcW")) {
                    let wtype = attr_w(tc_w, "type").unwrap_or("dxa");
                    if let Some(val) = int_attr(Some(tc_w), "w").filter(|&v| v > 0) {
                        if wtype.eq_ignore_ascii_case("dxa") {
                            grid_cols[col] = (val as f64 / 20.0).max(grid_cols[col]);
                        } else if wtype.eq_ignore_ascii_case("pct") {
                            grid_cols[col] = ((val as f64 / 5000.0) * target_total).max(grid_cols[col]);
                        }
                    }
                }
            }
            col += span;
        }
    }

    let known_sum: f64 = grid_cols.iter().copied().filter(|&w| w > 0.5).sum();
    let missing_indices: Vec<usize> = grid_cols
        .iter()
        .enumerate()
        .filter_map(|(i, &w)| (w <= 0.5).then_some(i))
        .collect();

    if !missing_indices.is_empty() {
        // Estimate relative weights of missing columns by longest text token / character count.
        let mut weights = vec![1.0f64; missing_indices.len()];
        for (wi, &col_idx) in missing_indices.iter().enumerate() {
            let mut max_chars = 2usize;
            for &tr in rows {
                let mut c = 0usize;
                let mut cells = Vec::new();
                collect_row_cells(tr, &mut cells);
                for tc in cells {
                    let span = child_w(tc, "tcPr")
                        .and_then(|pr| child_w(pr, "gridSpan"))
                        .and_then(|n| int_attr(Some(n), "val"))
                        .unwrap_or(1)
                        .max(1) as usize;
                    if span == 1 && c == col_idx {
                        let len = iter_text(tc).trim().chars().count().min(48);
                        max_chars = max_chars.max(len);
                    }
                    c += span;
                }
            }
            weights[wi] = (max_chars as f64).sqrt().max(1.0);
        }
        let rem_w = (target_total - known_sum).max(missing_indices.len() as f64 * 24.0);
        let w_sum: f64 = weights.iter().sum();
        for (wi, &col_idx) in missing_indices.iter().enumerate() {
            grid_cols[col_idx] = rem_w * (weights[wi] / w_sum);
        }
    }

    // Scale down proportionally if total exceeds explicit table width or available page width significantly.
    let total: f64 = grid_cols.iter().sum();
    let cap = explicit_tbl_w_pt.unwrap_or(avail_w);
    if total > cap * 1.02 && cap > 36.0 {
        let scale = cap / total;
        for w in grid_cols.iter_mut() {
            *w *= scale;
        }
    }
}

#[derive(Default)]
struct TblLookFlags {
    first_row: bool,
    last_row: bool,
    first_col: bool,
    last_col: bool,
    no_hband: bool,
}

fn parse_tbl_look(tbl_pr: Option<Node>) -> TblLookFlags {
    let Some(look) = tbl_pr.and_then(|pr| child_w(pr, "tblLook")) else {
        return TblLookFlags {
            first_row: true,
            last_row: false,
            first_col: true,
            last_col: false,
            no_hband: false,
        };
    };
    let bit = |attr: &str, mask: u16| -> bool {
        if let Some(v) = attr_w(look, attr) {
            return !matches!(v, "0" | "false" | "off");
        }
        attr_w(look, "val")
            .and_then(|hex| u16::from_str_radix(hex, 16).ok())
            .is_some_and(|bits| (bits & mask) != 0)
    };
    TblLookFlags {
        first_row: bit("firstRow", 0x0020),
        last_row: bit("lastRow", 0x0040),
        first_col: bit("firstColumn", 0x0080),
        last_col: bit("lastColumn", 0x0100),
        no_hband: bit("noHBand", 0x0200),
    }
}

#[allow(clippy::too_many_arguments)]
fn build_cell_cnf_map(
    tr_pr: Option<Node>,
    tc_pr: Option<Node>,
    row_idx: usize,
    num_rows: usize,
    col_start: usize,
    col_end: usize,
    max_cols: usize,
    look: &TblLookFlags,
) -> HashMap<String, bool> {
    let mut map = HashMap::new();
    let mut parse_bits = |node_opt: Option<Node>| {
        if let Some(cnf) = node_opt.and_then(|pr| child_w(pr, "cnfStyle")) {
            if let Some(val) = attr_w(cnf, "val") {
                let names = [
                    "firstRow",
                    "lastRow",
                    "firstCol",
                    "lastCol",
                    "band1Vert",
                    "band2Vert",
                    "band1Horz",
                    "band2Horz",
                    "neCell",
                    "nwCell",
                    "seCell",
                    "swCell",
                ];
                for (idx, ch) in val.chars().take(names.len()).enumerate() {
                    if ch == '1' {
                        map.insert(names[idx].to_string(), true);
                    }
                }
            }
        }
    };
    parse_bits(tr_pr);
    parse_bits(tc_pr);

    if map.is_empty() {
        if look.first_row && row_idx == 0 {
            map.insert("firstRow".to_string(), true);
        } else if look.last_row && row_idx + 1 == num_rows && num_rows > 1 {
            map.insert("lastRow".to_string(), true);
        } else if !look.no_hband {
            let body_idx = if look.first_row {
                row_idx.saturating_sub(1)
            } else {
                row_idx
            };
            if body_idx % 2 == 0 {
                map.insert("band1Horz".to_string(), true);
            } else {
                map.insert("band2Horz".to_string(), true);
            }
        }
        if look.first_col && col_start == 0 {
            map.insert("firstCol".to_string(), true);
        }
        if look.last_col && col_end == max_cols && max_cols > 1 {
            map.insert("lastCol".to_string(), true);
        }
    }
    map
}

fn resolve_cell_valign(
    tc_pr: Option<Node>,
    style_chain: &[&crate::styles::StyleDef],
    cnf: &HashMap<String, bool>,
) -> CellVAlign {
    let parse_va = |v: &str| match v.to_ascii_lowercase().as_str() {
        "center" | "horizon" => CellVAlign::Center,
        "bottom" => CellVAlign::Bottom,
        _ => CellVAlign::Top,
    };
    if let Some(val) = tc_pr
        .and_then(|pr| child_w(pr, "vAlign"))
        .and_then(|n| attr_w(n, "val"))
    {
        return parse_va(val);
    }
    let mut resolved = CellVAlign::Top;
    for st in style_chain {
        for cond in [
            "band1Horz",
            "band2Horz",
            "band1Vert",
            "band2Vert",
            "firstCol",
            "lastCol",
            "firstRow",
            "lastRow",
            "neCell",
            "nwCell",
            "seCell",
            "swCell",
        ] {
            if cnf.get(cond).copied().unwrap_or(false) {
                for sp in &st.tbl_style_prs {
                    if sp.ttype == cond {
                        if let Some(ref va) = sp.tc_valign {
                            resolved = parse_va(va);
                        }
                    }
                }
            }
        }
    }
    resolved
}

fn resolve_cell_background(
    tc_pr: Option<Node>,
    style_chain: &[&crate::styles::StyleDef],
    cnf: &HashMap<String, bool>,
    theme_colors: &HashMap<String, String>,
) -> Option<RgbColor> {
    if let Some(shd) = tc_pr.and_then(|pr| child_w(pr, "shd")) {
        if let Some(hex) = shading_fill(shd, theme_colors) {
            return RgbColor::parse_hex(&hex);
        }
    }
    let mut bg: Option<&str> = None;
    for st in style_chain {
        if let Some(ref tbg) = st.tbl_bg {
            bg = Some(tbg.as_str());
        }
        for cond in [
            "band1Horz",
            "band2Horz",
            "band1Vert",
            "band2Vert",
            "firstCol",
            "lastCol",
            "firstRow",
            "lastRow",
            "neCell",
            "nwCell",
            "seCell",
            "swCell",
        ] {
            if cnf.get(cond).copied().unwrap_or(false) {
                for sp in &st.tbl_style_prs {
                    if sp.ttype == cond {
                        if let Some(ref cbg) = sp.tc_bg {
                            bg = Some(cbg.as_str());
                        }
                    }
                }
            }
        }
    }
    bg.and_then(RgbColor::parse_hex)
}

#[allow(clippy::too_many_arguments)]
fn resolve_cell_borders(
    tc_pr: Option<Node>,
    tbl_borders: &HashMap<String, BorderDef>,
    style_chain: &[&crate::styles::StyleDef],
    cnf: &HashMap<String, bool>,
    theme_colors: &HashMap<String, String>,
    is_top_edge: bool,
    is_bottom_edge: bool,
    is_left_edge: bool,
    is_right_edge: bool,
) -> BoxBorders {
    let pick_tbl = |edge: &str, inside: &str, at_outer: bool| -> Option<BorderDef> {
        let key = if at_outer { edge } else { inside };
        tbl_borders.get(key).cloned()
    };

    let mut top = pick_tbl("top", "insideH", is_top_edge);
    let mut bottom = pick_tbl("bottom", "insideH", is_bottom_edge);
    let mut left = pick_tbl("left", "insideV", is_left_edge);
    let mut right = pick_tbl("right", "insideV", is_right_edge);

    for st in style_chain {
        for cond in [
            "band1Horz",
            "band2Horz",
            "firstCol",
            "lastCol",
            "firstRow",
            "lastRow",
            "neCell",
            "nwCell",
            "seCell",
            "swCell",
        ] {
            if cnf.get(cond).copied().unwrap_or(false) {
                for sp in &st.tbl_style_prs {
                    if sp.ttype == cond {
                        if let Some(b) = sp.tc_borders.get("top") {
                            top = Some(b.clone());
                        }
                        if let Some(b) = sp.tc_borders.get("bottom") {
                            bottom = Some(b.clone());
                        }
                        if let Some(b) = sp.tc_borders.get("left") {
                            left = Some(b.clone());
                        }
                        if let Some(b) = sp.tc_borders.get("right") {
                            right = Some(b.clone());
                        }
                    }
                }
            }
        }
    }

    if let Some(direct) = tc_pr.map(|pr| extract_borders(child_w(pr, "tcBorders"), theme_colors)) {
        if let Some(b) = direct.get("top") {
            top = Some(b.clone());
        }
        if let Some(b) = direct.get("bottom") {
            bottom = Some(b.clone());
        }
        if let Some(b) = direct.get("left") {
            left = Some(b.clone());
        }
        if let Some(b) = direct.get("right") {
            right = Some(b.clone());
        }
    }

    BoxBorders {
        top: top.as_ref().and_then(convert_border_def),
        bottom: bottom.as_ref().and_then(convert_border_def),
        left: left.as_ref().and_then(convert_border_def),
        right: right.as_ref().and_then(convert_border_def),
        between: None,
    }
}

/// Parses DrawingML `<wps:bodyPr>` / `<a:bodyPr>` text insets (`lIns`/`rIns`/`tIns`/`bIns` in EMU)
/// and vertical anchor (`t`/`ctr`/`b`), falling back to OOXML defaults (`7.2pt` H / `3.6pt` V).
fn parse_txbx_body_pr(anchor: Node) -> (f64, f64, f64, f64, CellVAlign) {
    let mut l_ins = 7.2;
    let mut r_ins = 7.2;
    let mut t_ins = 3.6;
    let mut b_ins = 3.6;
    let mut v_align = CellVAlign::Top;

    if let Some(body_pr) = anchor
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "bodyPr")
    {
        if let Some(v) = body_pr.attribute("lIns").and_then(|s| s.parse::<f64>().ok()) {
            l_ins = (v / 12_700.0).max(0.0);
        }
        if let Some(v) = body_pr.attribute("rIns").and_then(|s| s.parse::<f64>().ok()) {
            r_ins = (v / 12_700.0).max(0.0);
        }
        if let Some(v) = body_pr.attribute("tIns").and_then(|s| s.parse::<f64>().ok()) {
            t_ins = (v / 12_700.0).max(0.0);
        }
        if let Some(v) = body_pr.attribute("bIns").and_then(|s| s.parse::<f64>().ok()) {
            b_ins = (v / 12_700.0).max(0.0);
        }
        if let Some(anc) = body_pr.attribute("anchor") {
            v_align = match anc.to_ascii_lowercase().as_str() {
                "ctr" | "center" => CellVAlign::Center,
                "b" | "bottom" => CellVAlign::Bottom,
                _ => CellVAlign::Top,
            };
        }
    }

    (l_ins, r_ins, t_ins, b_ins, v_align)
}

/// Builds an SVG vector rendering for VML WordArt / watermark `<v:textpath>` shapes.
fn build_vml_textpath_svg(
    shape: Node,
    textpath: Node,
    shape_style: &str,
    w_pt: f64,
    h_pt: f64,
) -> Option<(Vec<u8>, f64, f64, Option<CellVAlign>, f64, f64, f64)> {
    let raw_text = textpath.attribute("string")?.trim();
    if raw_text.is_empty() || w_pt <= 1.0 || h_pt <= 1.0 {
        return None;
    }

    let mut rot_deg = 0.0f64;
    let mut v_align: Option<CellVAlign> = None;
    for item in shape_style.split(';') {
        let Some((k, v)) = item.split_once(':') else {
            continue;
        };
        let key = k.trim().to_ascii_lowercase();
        let val = v.trim();
        match key.as_str() {
            "rotation" => {
                if let Some(d) = parse_vml_rotation_deg(val) {
                    rot_deg = d;
                }
            }
            "mso-position-vertical" => {
                v_align = match val.to_ascii_lowercase().as_str() {
                    "center" => Some(CellVAlign::Center),
                    "bottom" | "outside" => Some(CellVAlign::Bottom),
                    "top" | "inside" => Some(CellVAlign::Top),
                    _ => v_align,
                };
            }
            _ => {}
        }
    }

    let mut font_family = "Calibri".to_string();
    let mut bold = false;
    let mut italic = false;
    if let Some(tp_style) = textpath.attribute("style") {
        for item in tp_style.split(';') {
            let Some((k, v)) = item.split_once(':') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches(|c| c == '"' || c == '\'');
            match key.as_str() {
                "font-family" if !val.is_empty() => {
                    font_family = val.to_string();
                }
                "font-weight" if val.eq_ignore_ascii_case("bold") || val == "700" => {
                    bold = true;
                }
                "font-style" if val.eq_ignore_ascii_case("italic") => {
                    italic = true;
                }
                _ => {}
            }
        }
    }

    let fill_hex = shape
        .attribute("fillcolor")
        .and_then(parse_vml_color_hex)
        .unwrap_or_else(|| "C0C0C0".to_string());
    let mut opacity = 1.0f64;
    if let Some(fill_el) = child_ns(shape, V_NS, "fill") {
        if let Some(op_s) = fill_el.attribute("opacity") {
            let s = op_s.trim();
            if let Some(f) = s.strip_suffix('f').and_then(|n| n.parse::<f64>().ok()) {
                opacity = (f / 65536.0).clamp(0.05, 1.0);
            } else if let Some(p) = s.strip_suffix('%').and_then(|n| n.parse::<f64>().ok()) {
                opacity = (p / 100.0).clamp(0.05, 1.0);
            } else if let Ok(v) = s.parse::<f64>() {
                opacity = v.clamp(0.05, 1.0);
            }
        }
    }

    let angle_norm = rot_deg.rem_euclid(360.0);
    if !bold && !italic {
        if let Some((svg, dx_center, dy_center)) = crate::wordart::svg(
            raw_text,
            &font_family,
            &fill_hex,
            opacity,
            w_pt,
            h_pt,
            angle_norm,
        ) {
            return Some((
                svg.into_bytes(),
                w_pt,
                h_pt,
                v_align,
                dx_center,
                dy_center,
                angle_norm,
            ));
        }
    }

    let rad = rot_deg.to_radians();
    let cos_a = rad.cos().abs();
    let sin_a = rad.sin().abs();
    let bw = (w_pt * cos_a + h_pt * sin_a).max(8.0);
    let bh = (w_pt * sin_a + h_pt * cos_a).max(8.0);
    let cx = bw * 0.5;
    let cy = bh * 0.5;

    let char_count = raw_text.chars().count().max(1) as f64;
    let font_size = (h_pt * 1.18)
        .min(w_pt / (char_count * 0.58).max(0.6))
        .clamp(6.0, 400.0);

    let escaped_text = raw_text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let escaped_font = font_family
        .replace('&', "&amp;")
        .replace('"', "&quot;");
    let weight_attr = if bold { " font-weight=\"bold\"" } else { "" };
    let style_attr = if italic { " font-style=\"italic\"" } else { "" };

    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{bw:.2}\" height=\"{bh:.2}\" viewBox=\"0 0 {bw:.2} {bh:.2}\">\
         <g transform=\"translate({cx:.2},{cy:.2}) rotate({rot_deg:.2})\">\
         <text x=\"0\" y=\"0\" text-anchor=\"middle\" dominant-baseline=\"central\" \
         font-family=\"{escaped_font}, Arial, sans-serif\" font-size=\"{font_size:.2}\"{weight_attr}{style_attr} \
         fill=\"#{fill_hex}\" fill-opacity=\"{opacity:.3}\">{escaped_text}</text>\
         </g></svg>"
    );

    Some((svg.into_bytes(), bw, bh, v_align, 0.0, 0.0, 0.0))
}

fn parse_vml_rotation_deg(val: &str) -> Option<f64> {
    let s = val.trim();
    if let Some(fd) = s.strip_suffix("fd").and_then(|n| n.parse::<f64>().ok()) {
        return Some(fd / 65536.0);
    }
    s.trim_end_matches("deg").parse::<f64>().ok()
}

fn parse_vml_color_hex(raw: &str) -> Option<String> {
    let token = raw.split_whitespace().next()?.trim();
    if let Some(hex) = parse_color(Some(token), None) {
        return Some(hex);
    }
    let named = match token.to_ascii_lowercase().as_str() {
        "silver" => "C0C0C0",
        "gray" | "grey" => "808080",
        "black" => "000000",
        "white" => "FFFFFF",
        "red" => "FF0000",
        "blue" => "0000FF",
        "navy" => "000080",
        "green" => "008000",
        "maroon" => "800000",
        "purple" => "800080",
        "teal" => "008080",
        "yellow" => "FFFF00",
        _ => return None,
    };
    Some(named.to_string())
}

/// Computes MS Word's horizontal boundary padding (in ems) around an inline `<m:oMath>`
/// when immediately flanked by spaces in neighboring text runs (ECMA-376 / MS Word math zones).
fn inline_math_boundary_pad_em(el: Node) -> (f64, f64) {
    let is_meta = |n: Node| {
        n.tag_name().namespace() == Some(W_NS)
            && matches!(
                n.tag_name().name(),
                "pPr"
                    | "proofErr"
                    | "bookmarkStart"
                    | "bookmarkEnd"
                    | "permStart"
                    | "permEnd"
                    | "commentRangeStart"
                    | "commentRangeEnd"
                    | "del"
                    | "moveFrom"
            )
    };
    let text_only_run_str = |n: Node| -> Option<String> {
        if !is_w(n, "r") {
            return None;
        }
        if !n
            .children()
            .all(|c| !c.is_element() || is_w(c, "rPr") || is_w(c, "t"))
        {
            return None;
        }
        let mut s = String::new();
        for t in n.children().filter(|c| is_w(*c, "t")) {
            if let Some(txt) = t.text() {
                s.push_str(txt);
            }
        }
        Some(s)
    };
    let is_pure_multi_space = |s: &str| s.len() >= 2 && s.bytes().all(|b| b == b' ');

    let prev = el
        .prev_siblings()
        .skip(1)
        .find(|n| n.is_element() && !is_meta(*n));
    let lead_sp = if let Some(p) = prev {
        if let Some(txt) = text_only_run_str(p) {
            if is_pure_multi_space(&txt) {
                0
            } else if txt == " " {
                let before_p = p
                    .prev_siblings()
                    .skip(1)
                    .find(|n| n.is_element() && !is_meta(*n));
                if before_p.is_some_and(|b| is_ns(b, M_NS, "oMath")) {
                    0
                } else {
                    1
                }
            } else {
                txt.bytes().rev().take_while(|&b| b == b' ').count().min(8)
            }
        } else {
            0
        }
    } else {
        0
    };

    let next = el
        .next_siblings()
        .skip(1)
        .find(|n| n.is_element() && !is_meta(*n));
    let trail_sp = if let Some(n) = next {
        if let Some(txt) = text_only_run_str(n) {
            if is_pure_multi_space(&txt) {
                0
            } else {
                txt.bytes().take_while(|&b| b == b' ').count().min(8)
            }
        } else {
            0
        }
    } else {
        0
    };

    (0.25 * lead_sp as f64, 0.25 * trail_sp as f64)
}

/// Splits a display `<m:oMathPara>` (or single-row `<m:eqArr>`) carrying MS Word's UnicodeMath
/// `#` equation-number delimiter into `(centered_expr, right_aligned_number)`.
fn split_omml_equation_number(
    nodes: &[super::math_layout::MathNode],
) -> Option<(Vec<super::math_layout::MathNode>, Vec<super::math_layout::MathNode>)> {
    use super::math_layout::{MathNode, MathRun};
    let slice: &[MathNode] = match nodes {
        [MathNode::EqArr { rows }] if rows.len() == 1 => &rows[0],
        other => other,
    };
    let mut split_at: Option<(usize, String, String)> = None;
    for (idx, n) in slice.iter().enumerate() {
        if let MathNode::Run(r) = n {
            if let Some(pos) = r.text.find('#') {
                let before = r.text[..pos].to_string();
                let after = r.text[pos + 1..].to_string();
                split_at = Some((idx, before, after));
                break;
            }
        }
    }
    let (idx, before, after) = split_at?;
    let mut left: Vec<MathNode> = slice[..idx].to_vec();
    if !before.trim().is_empty() {
        if let MathNode::Run(r) = &slice[idx] {
            left.push(MathNode::Run(MathRun {
                text: before,
                ..r.clone()
            }));
        }
    }
    // Strip trailing spacer runs (`\u{2000}`, `\u{2001}`, spaces) placed before `#`.
    while let Some(MathNode::Run(r)) = left.last() {
        if r.text
            .chars()
            .all(|c| c.is_whitespace() || matches!(c, '\u{2000}'..='\u{200B}' | '\u{205F}' | '\u{00A0}'))
        {
            left.pop();
        } else {
            break;
        }
    }
    if let Some(MathNode::Run(r)) = left.last_mut() {
        let trimmed = r
            .text
            .trim_end_matches(|c: char| {
                c.is_whitespace() || matches!(c, '\u{2000}'..='\u{200B}' | '\u{205F}' | '\u{00A0}')
            })
            .to_string();
        r.text = trimmed;
    }

    let mut right: Vec<MathNode> = Vec::new();
    let after_trim = after.trim_start().to_string();
    if !after_trim.is_empty() {
        if let MathNode::Run(r) = &slice[idx] {
            right.push(MathNode::Run(MathRun {
                text: after_trim,
                ..r.clone()
            }));
        }
    }
    right.extend_from_slice(&slice[idx + 1..]);
    if left.is_empty() || right.is_empty() {
        return None;
    }
    Some((left, right))
}
