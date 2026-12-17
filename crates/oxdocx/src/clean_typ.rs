//! Генератор чистого человекочитаемого Typst (`--emit-typ-clean`) для дальнейшего
//! редактирования и импорта в `typst.app`.
//! Выгружает нормальные заголовки (`= / == / ===`), списки (`- / +`), чистые `#table(...)`,
//! формулы OMML (`$...$`), рисунки (`#image(...)`) и сноски (`#footnote[...]`)
//! без внутренних layout-директив (`#metadata`, `#hide`, `#box(width: 0pt)`, микро-`#v`).
use crate::metrics::normalize_font_name;
use crate::numbering::NumberingEngine;
use crate::omml::omml_to_typst_ctx;
use crate::styles::{PPr, RPr, StyleResolver};
use crate::xml_util::{
    attr_ns, attr_w, child_w, desc_ns, int_attr, is_ns, is_w, iter_text, A_NS, M_NS, R_NS, WP_NS,
    W_NS,
};
use roxmltree::{Document, Node};
use std::collections::HashMap;

/// Экранирует текст для обычного контентного режима Typst (без лишних `#text(...)`-обёрток).
pub fn escape_clean_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let chars: Vec<char> = s.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        match ch {
            '\\' | '#' | '$' | '*' | '_' | '`' | '<' | '>' | '@' | '~' | '[' | ']' => {
                out.push('\\');
                out.push(ch);
            }
            '=' if i == 0 || chars[i - 1] == '\n' => {
                out.push('\\');
                out.push('=');
            }
            '+' | '-' if i == 0 || chars[i - 1] == '\n' => {
                out.push('\\');
                out.push(ch);
            }
            '/' if i + 1 < chars.len() && (chars[i + 1] == '/' || chars[i + 1] == '*') => {
                out.push('\\');
                out.push('/');
            }
            '\r' => {}
            _ => out.push(ch),
        }
    }
    out
}

fn clean_str_lit(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn heading_level_for_para(pp: &PPr, p: Node) -> Option<usize> {
    if let Some(ol) = pp.outline_lvl {
        if (0..=5).contains(&ol) {
            return Some((ol + 1) as usize);
        }
    }
    if let Some(sid) = child_w(p, "pPr")
        .and_then(|ppr| child_w(ppr, "pStyle"))
        .and_then(|n| attr_w(n, "val"))
    {
        let low = sid.to_ascii_lowercase();
        for prefix in ["heading", "заголовок", "title"] {
            if let Some(rest) = low.strip_prefix(prefix) {
                if let Ok(n) = rest.trim().parse::<usize>() {
                    if (1..=6).contains(&n) {
                        return Some(n);
                    }
                }
            }
        }
    }
    None
}

fn resolve_footnote_text(
    parts: &HashMap<String, Vec<u8>>,
    styles: &StyleResolver,
    fn_id: &str,
) -> Option<String> {
    let raw = parts.get("word/footnotes.xml")?;
    let txt = std::str::from_utf8(raw).ok()?;
    let doc = Document::parse(txt).ok()?;
    for fn_node in doc.root_element().children().filter(|n| is_w(*n, "footnote")) {
        if attr_w(fn_node, "id") == Some(fn_id) {
            let mut segs = Vec::new();
            for p in fn_node.children().filter(|c| is_w(*c, "p")) {
                let t = iter_text(p).trim().to_string();
                if !t.is_empty() {
                    let _ = styles;
                    segs.push(escape_clean_markup(&t));
                }
            }
            if !segs.is_empty() {
                return Some(segs.join(" "));
            }
        }
    }
    None
}

fn format_clean_run(text: &str, rpr: &RPr, base_rpr: &RPr) -> String {
    if text.is_empty() {
        return String::new();
    }
    let escaped = escape_clean_markup(text);
    if text.trim().is_empty() {
        return escaped;
    }

    // Выносим краевые пробелы наружу разметки `*...*` / `_..._`, чтобы Typst не ломал emphasis.
    let lead_ws_len = text.len() - text.trim_start().len();
    let trail_ws_len = text.len() - text.trim_end().len();
    let lead = &text[..lead_ws_len];
    let trail = &text[text.len().saturating_sub(trail_ws_len)..];
    let core = escape_clean_markup(text.trim());

    let mut inner = core;
    let va = rpr
        .vert_align
        .as_deref()
        .unwrap_or("")
        .to_ascii_lowercase();
    if va == "superscript" {
        inner = format!("#super[{inner}]");
    } else if va == "subscript" {
        inner = format!("#sub[{inner}]");
    }
    if rpr.strike {
        inner = format!("#strike[{inner}]");
    }
    if rpr.underline {
        inner = format!("#underline[{inner}]");
    }
    if rpr.italic && !base_rpr.italic {
        inner = format!("#emph[{inner}]");
    }
    if rpr.bold && !base_rpr.bold {
        inner = format!("#strong[{inner}]");
    }
    if let Some(ref color) = rpr.color {
        let up = color.to_ascii_uppercase();
        if up != "#000000" && up != "#000" {
            inner = format!("#text(fill: rgb({}))[{inner}]", clean_str_lit(&up));
        }
    }
    format!("{lead}{inner}{trail}")
}

fn render_clean_inline_nodes<F>(
    node: Node,
    p_props: &PPr,
    base_rpr: &RPr,
    parts: &HashMap<String, Vec<u8>>,
    styles: &StyleResolver,
    doc_rels: &HashMap<String, String>,
    extract_img: &mut F,
) -> (String, bool)
where
    F: FnMut(&str) -> Option<String>,
{
    let mut out = String::new();
    let mut has_page_break = false;
    let mut in_field_instr = false;

    for ch in node.children().filter(|c| c.is_element()) {
        let tag = ch.tag_name().name();
        let ns = ch.tag_name().namespace();
        if ns == Some(M_NS) && (tag == "oMath" || tag == "oMathPara") {
            let is_disp = tag == "oMathPara";
            let m = omml_to_typst_ctx(ch, is_disp, false, false, false, !is_disp);
            if !m.is_empty() {
                out.push_str(&m);
            }
            continue;
        }
        if tag == "hyperlink" {
            let (hl_inner, pb) = render_clean_inline_nodes(
                ch,
                p_props,
                base_rpr,
                parts,
                styles,
                doc_rels,
                extract_img,
            );
            has_page_break |= pb;
            if let Some(rid) = attr_ns(ch, R_NS, "id") {
                if let Some(url) = doc_rels.get(rid) {
                    if url.starts_with("http://")
                        || url.starts_with("https://")
                        || url.starts_with("mailto:")
                    {
                        out.push_str(&format!("#link({})[{hl_inner}]", clean_str_lit(url)));
                        continue;
                    }
                }
            }
            out.push_str(&hl_inner);
            continue;
        }
        if matches!(tag, "sdt" | "smartTag" | "ins") {
            let inner_node = if tag == "sdt" {
                child_w(ch, "sdtContent").unwrap_or(ch)
            } else {
                ch
            };
            let (sub, pb) = render_clean_inline_nodes(
                inner_node,
                p_props,
                base_rpr,
                parts,
                styles,
                doc_rels,
                extract_img,
            );
            has_page_break |= pb;
            out.push_str(&sub);
            continue;
        }
        if tag != "r" {
            continue;
        }

        let rpr = styles.resolve_run(ch, &p_props.rpr);
        if rpr.vanish {
            continue;
        }
        let mut run_text = String::new();
        for sub in ch.children().filter(|c| c.is_element()) {
            match sub.tag_name().name() {
                "fldChar" => {
                    match attr_w(sub, "fldCharType").unwrap_or("") {
                        "begin" => in_field_instr = true,
                        "separate" | "end" => in_field_instr = false,
                        _ => {}
                    }
                }
                "instrText" => {}
                "t" if !in_field_instr => {
                    if let Some(t) = sub.text() {
                        run_text.push_str(t);
                    }
                }
                "tab" if !in_field_instr => {
                    run_text.push(' ');
                }
                "noBreakHyphen" if !in_field_instr => {
                    run_text.push('\u{2011}');
                }
                "br" => {
                    let btype = attr_w(sub, "type").unwrap_or("textWrapping");
                    if btype == "page" {
                        has_page_break = true;
                    } else {
                        if !run_text.is_empty() {
                            out.push_str(&format_clean_run(&run_text, &rpr, base_rpr));
                            run_text.clear();
                        }
                        out.push_str(" \\\n");
                    }
                }
                "footnoteReference" => {
                    if !run_text.is_empty() {
                        out.push_str(&format_clean_run(&run_text, &rpr, base_rpr));
                        run_text.clear();
                    }
                    if let Some(fid) = attr_w(sub, "id") {
                        if let Some(ftxt) = resolve_footnote_text(parts, styles, fid) {
                            out.push_str(&format!("#footnote[{ftxt}]"));
                        }
                    }
                }
                "drawing" => {
                    if !run_text.is_empty() {
                        out.push_str(&format_clean_run(&run_text, &rpr, base_rpr));
                        run_text.clear();
                    }
                    if let Some(blip) = desc_ns(sub, A_NS, "blip") {
                        if let Some(rid) = attr_ns(blip, R_NS, "embed") {
                            if let Some(target) = doc_rels.get(rid) {
                                let clean_t = target.trim().replace('\\', "/");
                                let zip_p = if let Some(s) = clean_t.strip_prefix('/') {
                                    s.to_string()
                                } else if clean_t.starts_with("word/") {
                                    clean_t
                                } else {
                                    format!("word/{clean_t}")
                                };
                                if let Some(vpath) = extract_img(&zip_p) {
                                    let w_pt = desc_ns(sub, WP_NS, "extent")
                                        .and_then(|e| e.attribute("cx"))
                                        .and_then(|s| s.parse::<f64>().ok())
                                        .map(|cx| (cx / 12700.0).clamp(16.0, 480.0));
                                    if let Some(w) = w_pt {
                                        out.push_str(&format!(
                                            "#image({}, width: {w:.1}pt)",
                                            clean_str_lit(&vpath)
                                        ));
                                    } else {
                                        out.push_str(&format!("#image({})", clean_str_lit(&vpath)));
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if !run_text.is_empty() {
            out.push_str(&format_clean_run(&run_text, &rpr, base_rpr));
        }
    }
    (out, has_page_break)
}

fn render_clean_table<F>(
    tbl: Node,
    base_rpr: &RPr,
    parts: &HashMap<String, Vec<u8>>,
    styles: &StyleResolver,
    doc_rels: &HashMap<String, String>,
    extract_img: &mut F,
) -> String
where
    F: FnMut(&str) -> Option<String>,
{
    let rows: Vec<Node> = tbl.children().filter(|c| is_w(*c, "tr")).collect();
    if rows.is_empty() {
        return String::new();
    }

    // Определяем сетку колонок по <w:tblGrid>/<w:gridCol> или по максимальному числу ячеек в строке.
    let mut grid_cols: Vec<f64> = child_w(tbl, "tblGrid")
        .map(|g| {
            g.children()
                .filter(|c| is_w(*c, "gridCol"))
                .map(|gc| int_attr(Some(gc), "w").unwrap_or(1440).max(200) as f64 / 20.0)
                .collect()
        })
        .unwrap_or_default();
    if grid_cols.is_empty() {
        let ncols = rows
            .iter()
            .map(|r| {
                r.children()
                    .filter(|c| is_w(*c, "tc"))
                    .map(|tc| {
                        child_w(tc, "tcPr")
                            .and_then(|tp| child_w(tp, "gridSpan"))
                            .and_then(|gs| int_attr(Some(gs), "val"))
                            .unwrap_or(1)
                            .max(1) as usize
                    })
                    .sum::<usize>()
            })
            .max()
            .unwrap_or(1)
            .max(1);
        grid_cols = vec![1.0; ncols];
    }
    let ncols = grid_cols.len();
    let total_w: f64 = grid_cols.iter().sum::<f64>().max(1.0);
    let col_spec = grid_cols
        .iter()
        .map(|w| format!("{:.2}fr", (w / total_w) * ncols as f64))
        .collect::<Vec<_>>()
        .join(", ");

    // Подсчёт rowspan для <w:vMerge>
    let nrows = rows.len();
    #[derive(Clone)]
    struct CellSlot {
        node_idx: Option<(usize, usize)>,
        colspan: usize,
        rowspan: usize,
        skip: bool,
    }
    let mut grid: Vec<Vec<CellSlot>> = vec![
        vec![
            CellSlot {
                node_idx: None,
                colspan: 1,
                rowspan: 1,
                skip: false,
            };
            ncols
        ];
        nrows
    ];
    let mut row_cells: Vec<Vec<Node>> = Vec::with_capacity(nrows);
    for (ri, &tr) in rows.iter().enumerate() {
        let tcs: Vec<Node> = tr.children().filter(|c| is_w(*c, "tc")).collect();
        let mut ci = 0usize;
        for (ti, &tc) in tcs.iter().enumerate() {
            if ci >= ncols {
                break;
            }
            let tcpr = child_w(tc, "tcPr");
            let cspan = tcpr
                .and_then(|tp| child_w(tp, "gridSpan"))
                .and_then(|gs| int_attr(Some(gs), "val"))
                .unwrap_or(1)
                .clamp(1, (ncols - ci) as i64) as usize;
            let vmerge = tcpr.and_then(|tp| child_w(tp, "vMerge")).map(|vm| {
                attr_w(vm, "val")
                    .unwrap_or("continue")
                    .eq_ignore_ascii_case("restart")
            });
            if vmerge == Some(false) && ri > 0 {
                // Продолжение вертикального объединения
                let mut top_r = ri - 1;
                while top_r > 0 && grid[top_r][ci].skip {
                    top_r -= 1;
                }
                if !grid[top_r][ci].skip {
                    grid[top_r][ci].rowspan += 1;
                }
                for k in 0..cspan {
                    if ci + k < ncols {
                        grid[ri][ci + k].skip = true;
                    }
                }
            } else {
                grid[ri][ci] = CellSlot {
                    node_idx: Some((ri, ti)),
                    colspan: cspan,
                    rowspan: 1,
                    skip: false,
                };
                for k in 1..cspan {
                    if ci + k < ncols {
                        grid[ri][ci + k].skip = true;
                    }
                }
            }
            ci += cspan;
        }
        row_cells.push(tcs);
    }

    let has_header_row = crate::xml_util::onoff(
        child_w(rows[0], "trPr").and_then(|tp| child_w(tp, "tblHeader")),
        false,
    );

    let mut out = String::new();
    out.push_str(&format!(
        "#table(\n  columns: ({col_spec}),\n  inset: 5pt,\n  stroke: 0.5pt + luma(160),\n"
    ));

    for (ri, row_slots) in grid.iter().enumerate() {
        let is_hdr = ri == 0 && has_header_row;
        if is_hdr {
            out.push_str("  table.header(\n");
        }
        for slot in row_slots {
            if slot.skip {
                continue;
            }
            let cell_body = if let Some((r_idx, t_idx)) = slot.node_idx {
                let tc = row_cells[r_idx][t_idx];
                let mut p_lines = Vec::new();
                for p in tc.children().filter(|c| is_w(*c, "p")) {
                    let pp = styles.resolve_paragraph(p, None, None);
                    let (txt, _) = render_clean_inline_nodes(
                        p,
                        &pp,
                        base_rpr,
                        parts,
                        styles,
                        doc_rels,
                        extract_img,
                    );
                    let tr = txt.trim();
                    if !tr.is_empty() {
                        p_lines.push(tr.to_string());
                    }
                }
                p_lines.join(" \\\n")
            } else {
                String::new()
            };
            let indent = if is_hdr { "    " } else { "  " };
            if slot.colspan > 1 || slot.rowspan > 1 {
                let mut cell_args = Vec::new();
                if slot.colspan > 1 {
                    cell_args.push(format!("colspan: {}", slot.colspan));
                }
                if slot.rowspan > 1 {
                    cell_args.push(format!("rowspan: {}", slot.rowspan));
                }
                out.push_str(&format!(
                    "{indent}table.cell({})[{cell_body}],\n",
                    cell_args.join(", ")
                ));
            } else {
                out.push_str(&format!("{indent}[{cell_body}],\n"));
            }
        }
        if is_hdr {
            out.push_str("  ),\n");
        }
    }
    out.push_str(")\n");
    out
}

/// Строит чистый, идиоматичный, редактируемый Typst-документ из разобранного OOXML.
pub fn build_clean_typst<F>(
    parts: &HashMap<String, Vec<u8>>,
    styles: &StyleResolver,
    numbering: &NumberingEngine,
    doc_rels: &HashMap<String, String>,
    mut extract_img: F,
) -> Result<String, String>
where
    F: FnMut(&str) -> Option<String>,
{
    let raw = parts
        .get("word/document.xml")
        .ok_or_else(|| "missing word/document.xml".to_string())?;
    let xml = std::str::from_utf8(raw).map_err(|e| format!("utf8_doc_xml:{e}"))?;
    let doc = Document::parse(xml).map_err(|e| format!("parse_doc_xml:{e}"))?;
    let body = doc
        .root_element()
        .children()
        .find(|c| is_w(*c, "body"))
        .ok_or_else(|| "missing w:body".to_string())?;

    // Геометрия страницы из последнего <w:sectPr>
    let sect_pr = body
        .children()
        .rev()
        .find(|c| is_w(*c, "sectPr"))
        .or_else(|| desc_ns(body, W_NS, "sectPr"));
    let (w_pt, h_pt) = sect_pr
        .and_then(|sp| child_w(sp, "pgSz"))
        .map(|ps| {
            (
                int_attr(Some(ps), "w").unwrap_or(11906) as f64 / 20.0,
                int_attr(Some(ps), "h").unwrap_or(16838) as f64 / 20.0,
            )
        })
        .unwrap_or((595.3, 841.9));
    let (mt, mr, mb, ml) = sect_pr
        .and_then(|sp| child_w(sp, "pgMar"))
        .map(|pm| {
            (
                int_attr(Some(pm), "top").unwrap_or(1134) as f64 / 20.0,
                int_attr(Some(pm), "right").unwrap_or(850) as f64 / 20.0,
                int_attr(Some(pm), "bottom").unwrap_or(1134) as f64 / 20.0,
                int_attr(Some(pm), "left").unwrap_or(1701) as f64 / 20.0,
            )
        })
        .unwrap_or((56.7, 42.5, 56.7, 85.05));

    let base_rpr = styles.base_rpr();
    let default_font = normalize_font_name(Some(&base_rpr.font));
    let default_size = base_rpr.size_pt;

    let mut out = String::new();
    out.push_str("// Clean editable Typst exported by DirectCore-RS (--emit-typ-clean)\n");
    out.push_str(&format!(
        "#set page(width: {w_pt:.2}pt, height: {h_pt:.2}pt, margin: (top: {mt:.2}pt, right: {mr:.2}pt, bottom: {mb:.2}pt, left: {ml:.2}pt))\n"
    ));
    out.push_str(&format!(
        "#set text(font: {}, size: {default_size:.2}pt, lang: \"ru\")\n",
        clean_str_lit(&default_font)
    ));
    out.push_str("#set par(justify: true, leading: 0.65em)\n\n");

    let mut flat_body: Vec<Node> = Vec::new();
    fn collect_body<'a, 'input>(parent: Node<'a, 'input>, out: &mut Vec<Node<'a, 'input>>) {
        for ch in parent.children().filter(|c| c.is_element()) {
            match ch.tag_name().name() {
                "p" | "tbl" => out.push(ch),
                "sdt" => {
                    if let Some(sc) = child_w(ch, "sdtContent") {
                        collect_body(sc, out);
                    }
                }
                _ => {}
            }
        }
    }
    collect_body(body, &mut flat_body);

    for el in flat_body {
        match el.tag_name().name() {
            "tbl" => {
                let t = render_clean_table(
                    el,
                    &base_rpr,
                    parts,
                    styles,
                    doc_rels,
                    &mut extract_img,
                );
                if !t.is_empty() {
                    out.push_str(&t);
                    out.push('\n');
                }
            }
            "p" => {
                let pp = styles.resolve_paragraph(el, None, None);
                if pp.page_break_before {
                    out.push_str("#pagebreak()\n\n");
                }
                // Если параграф содержит только выносную формулу <m:oMathPara>
                let only_disp_math = el
                    .children()
                    .filter(|c| c.is_element() && !is_w(*c, "pPr"))
                    .all(|c| is_ns(c, M_NS, "oMathPara"))
                    && el.children().any(|c| is_ns(c, M_NS, "oMathPara"));
                if only_disp_math {
                    for om in el.children().filter(|c| is_ns(*c, M_NS, "oMathPara")) {
                        let m = omml_to_typst_ctx(om, true, false, false, false, false);
                        if !m.is_empty() {
                            out.push_str(&m);
                            out.push_str("\n\n");
                        }
                    }
                    continue;
                }

                let (content, has_pb) = render_clean_inline_nodes(
                    el,
                    &pp,
                    &base_rpr,
                    parts,
                    styles,
                    doc_rels,
                    &mut extract_img,
                );
                let trimmed = content.trim();
                if !trimmed.is_empty() {
                    if let Some(hlvl) = heading_level_for_para(&pp, el) {
                        let eqs = "=".repeat(hlvl.clamp(1, 6));
                        out.push_str(&format!("{eqs} {trimmed}\n\n"));
                    } else if let Some(num_id) = pp.num_id {
                        let indent = "  ".repeat((pp.num_ilvl.max(0) as usize).min(4));
                        let is_bullet = numbering.is_bullet_list(num_id, pp.num_ilvl);
                        let marker = if is_bullet { "-" } else { "+" };
                        out.push_str(&format!("{indent}{marker} {trimmed}\n"));
                    } else if pp.align == "center" {
                        out.push_str(&format!("#align(center)[{trimmed}]\n\n"));
                    } else if pp.align == "right" {
                        out.push_str(&format!("#align(right)[{trimmed}]\n\n"));
                    } else {
                        out.push_str(trimmed);
                        out.push_str("\n\n");
                    }
                }
                if has_pb {
                    out.push_str("#pagebreak()\n\n");
                }
            }
            _ => {}
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_clean_markup_preserves_prose_and_escapes_typst_tokens() {
        assert_eq!(escape_clean_markup("Обычный текст 2026."), "Обычный текст 2026.");
        assert_eq!(escape_clean_markup("a * b + #1 [x]"), "a \\* b + \\#1 \\[x\\]");
        assert_eq!(escape_clean_markup("= Заголовок"), "\\= Заголовок");
        assert_eq!(escape_clean_markup("http://example.com"), "http:\\//example.com");
    }

    #[test]
    fn clean_typst_contains_no_internal_directcore_metadata_or_hacks() {
        let mut parts = HashMap::new();
        parts.insert(
            "word/document.xml".to_string(),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>Введение</w:t></w:r></w:p>
    <w:p><w:r><w:t>Текст с </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>жирным</w:t></w:r><w:r><w:t> словом.</w:t></w:r></w:p>
    <w:tbl>
      <w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>
      <w:tr><w:trPr><w:tblHeader/></w:trPr>
        <w:tc><w:p><w:r><w:t>Параметр</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>Значение</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:p><w:r><w:t>Скорость</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>420 стр/с</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>
  </w:body>
</w:document>"#
                .as_bytes()
                .to_vec(),
        );
        let styles = StyleResolver::new(&parts);
        let numbering = NumberingEngine::new(&parts, &styles);
        let rels = HashMap::new();
        let src = build_clean_typst(&parts, &styles, &numbering, &rels, |_| None)
            .expect("clean typst build ok");
        assert!(src.contains("= Введение"), "expected clean heading: {src}");
        assert!(src.contains("#strong[жирным]"), "expected bold markup: {src}");
        assert!(src.contains("#table("), "expected clean table: {src}");
        assert!(src.contains("table.header("), "expected table.header: {src}");
        assert!(!src.contains("#metadata("), "must not leak dc metadata: {src}");
        assert!(!src.contains("#hide["), "must not leak hidden struts: {src}");
        assert!(!src.contains("dc-row-min-h"), "must not leak internal row hooks: {src}");
    }

    #[test]
    fn clean_typst_renders_lists_links_math_and_pagebreak() {
        let mut parts = HashMap::new();
        parts.insert(
            "word/document.xml".to_string(),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>Подраздел</w:t></w:r></w:p>
    <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr><w:r><w:t>Пункт списка</w:t></w:r></w:p>
    <w:p><w:hyperlink r:id="rId1"><w:r><w:t>Документация</w:t></w:r></w:hyperlink></w:p>
    <w:p><m:oMathPara><m:oMath><m:r><m:t>a+b=c</m:t></m:r></m:oMath></m:oMathPara></w:p>
    <w:p><w:pPr><w:pageBreakBefore/></w:pPr><w:r><w:t>Новая страница</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>
  </w:body>
</w:document>"#
                .as_bytes()
                .to_vec(),
        );
        parts.insert(
            "word/numbering.xml".to_string(),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:numFmt w:val="bullet"/><w:lvlText w:val="•"/></w:lvl></w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
</w:numbering>"#
                .as_bytes()
                .to_vec(),
        );
        let styles = StyleResolver::new(&parts);
        let numbering = NumberingEngine::new(&parts, &styles);
        let mut rels = HashMap::new();
        rels.insert("rId1".to_string(), "https://typst.app".to_string());
        let src = build_clean_typst(&parts, &styles, &numbering, &rels, |_| None).unwrap();
        assert!(src.contains("== Подраздел"), "heading2: {src}");
        assert!(src.contains("- Пункт списка"), "bullet list: {src}");
        assert!(src.contains("#link(\"https://typst.app\")[Документация]"), "link: {src}");
        assert!(src.contains("$ "), "display math: {src}");
        assert!(src.contains("#pagebreak()"), "pagebreak: {src}");
    }

    #[test]
    fn clean_typst_handles_table_colspan_and_rowspan_vmerge() {
        let mut parts = HashMap::new();
        parts.insert(
            "word/document.xml".to_string(),
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
      <w:tr>
        <w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Объед</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>Верх</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:tcPr><w:vMerge/></w:tcPr><w:p/></w:tc>
        <w:tc><w:p><w:r><w:t>Низ</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Итог</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>
  </w:body>
</w:document>"#
                .as_bytes()
                .to_vec(),
        );
        let styles = StyleResolver::new(&parts);
        let numbering = NumberingEngine::new(&parts, &styles);
        let src = build_clean_typst(&parts, &styles, &numbering, &HashMap::new(), |_| None).unwrap();
        assert!(src.contains("rowspan: 2"), "expected rowspan: {src}");
        assert!(src.contains("colspan: 2"), "expected colspan: {src}");
    }
}
