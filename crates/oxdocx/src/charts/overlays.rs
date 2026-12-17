//! Chart-scoped `<a:themeOverride>` palettes/fonts and `<c:userShapes>` vector overlays.

use super::appearance::font_width;
use super::xml_escape;
use crate::compiler::resolve_zip_target;
use crate::styles::Theme;
use crate::xml_util::{
    A_NS, C_NS, CDR_NS, PKG_REL_NS as RELS_NS, R_NS, attr_ns, child_ns, is_ns,
    drawing_percentage, drawing_text_scale, resolve_drawing_color, resolve_drawing_color_rgba,
};
use roxmltree::{Document, Node};
use std::collections::HashMap;
use std::fmt::Write;

pub(super) struct ChartRels {
    pub theme_override: Option<String>,
    pub by_id: HashMap<String, String>,
}

pub(super) fn resolve_chart_rels(parts: &HashMap<String, Vec<u8>>, chart_part: &str) -> ChartRels {
    let mut out = ChartRels {
        theme_override: None,
        by_id: HashMap::new(),
    };
    let rels_path = match chart_part.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{chart_part}.rels"),
    };
    let Some(raw) = parts.get(&rels_path) else {
        return out;
    };
    let Ok(txt) = std::str::from_utf8(raw) else {
        return out;
    };
    let Ok(doc) = Document::parse(txt) else {
        return out;
    };
    for rel in doc.root_element().children().filter(|n| {
        n.is_element()
            && n.tag_name().name() == "Relationship"
            && (n.tag_name().namespace() == Some(RELS_NS) || n.tag_name().namespace().is_none())
    }) {
        if rel
            .attribute("TargetMode")
            .is_some_and(|m| m.eq_ignore_ascii_case("External"))
        {
            continue;
        }
        let Some(target) = rel.attribute("Target") else {
            continue;
        };
        let resolved = resolve_zip_target(chart_part, target);
        if let Some(id) = rel.attribute("Id") {
            out.by_id.insert(id.to_owned(), resolved.clone());
        }
        if rel
            .attribute("Type")
            .is_some_and(|ty| ty.ends_with("/themeOverride"))
        {
            out.theme_override = Some(resolved);
        }
    }
    out
}

/// Applies `<a:themeOverride>` (ECMA-376 §20.1.6.12) color and font schemes on top of the
/// document theme so chart series palettes, scheme colors and fonts match the embedded chart.
pub(super) fn apply_theme_override(base: &Theme, override_xml: &[u8]) -> Theme {
    let mut theme = base.clone();
    let Ok(txt) = std::str::from_utf8(override_xml) else {
        return theme;
    };
    let Ok(doc) = Document::parse(txt) else {
        return theme;
    };
    let root = doc.root_element();
    if let Some(cs) = child_ns(root, A_NS, "clrScheme") {
        for ch in cs.children().filter(Node::is_element) {
            if ch.tag_name().namespace() != Some(A_NS) {
                continue;
            }
            let name = ch.tag_name().name();
            let hex = child_ns(ch, A_NS, "srgbClr")
                .and_then(|n| n.attribute("val"))
                .or_else(|| child_ns(ch, A_NS, "sysClr").and_then(|n| n.attribute("lastClr")));
            if let Some(h) = hex {
                let clean = h.trim().trim_start_matches('#');
                if clean.len() == 6 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
                    let color = format!("#{}", clean.to_ascii_uppercase());
                    theme.colors.insert(name.to_owned(), color.clone());
                    match name {
                        "dk1" => {
                            theme.colors.insert("text1".to_owned(), color.clone());
                            theme.colors.insert("tx1".to_owned(), color);
                        }
                        "lt1" => {
                            theme.colors.insert("background1".to_owned(), color.clone());
                            theme.colors.insert("bg1".to_owned(), color);
                        }
                        "dk2" => {
                            theme.colors.insert("text2".to_owned(), color.clone());
                            theme.colors.insert("tx2".to_owned(), color);
                        }
                        "lt2" => {
                            theme.colors.insert("background2".to_owned(), color.clone());
                            theme.colors.insert("bg2".to_owned(), color);
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    if let Some(fs) = child_ns(root, A_NS, "fontScheme") {
        if let Some(mj) = child_ns(fs, A_NS, "majorFont")
            .and_then(|f| child_ns(f, A_NS, "latin"))
            .and_then(|l| l.attribute("typeface"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            theme.major_latin = mj.to_owned();
            theme.has_font_scheme = true;
        }
        if let Some(mn) = child_ns(fs, A_NS, "minorFont")
            .and_then(|f| child_ns(f, A_NS, "latin"))
            .and_then(|l| l.attribute("typeface"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            theme.minor_latin = mn.to_owned();
            theme.has_font_scheme = true;
        }
    }
    theme
}

fn cdr_coord(anchor: Node, tag: &str) -> Option<(f64, f64)> {
    let pt = child_ns(anchor, CDR_NS, tag)?;
    let x = child_ns(pt, CDR_NS, "x")?.text()?.trim().parse::<f64>().ok()?;
    let y = child_ns(pt, CDR_NS, "y")?.text()?.trim().parse::<f64>().ok()?;
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

fn anchor_box(anchor: Node, w: f64, h: f64) -> Option<(f64, f64, f64, f64)> {
    let (fx, fy) = cdr_coord(anchor, "from")?;
    let x1 = fx * w;
    let y1 = fy * h;
    if is_ns(anchor, CDR_NS, "relSizeAnchor") {
        let (tx, ty) = cdr_coord(anchor, "to")?;
        let x2 = tx * w;
        let y2 = ty * h;
        Some((x1, y1, x2, y2))
    } else if is_ns(anchor, CDR_NS, "absSizeAnchor") {
        let ext = child_ns(anchor, CDR_NS, "ext")?;
        let cx = ext.attribute("cx")?.parse::<f64>().ok()? / 12700.0;
        let cy = ext.attribute("cy")?.parse::<f64>().ok()? / 12700.0;
        Some((x1, y1, x1 + cx, y1 + cy))
    } else {
        None
    }
}

fn resolve_style_ref_rgba(style: Option<Node>, tag: &str, theme: &Theme) -> Option<(String, f64)> {
    let r = style.and_then(|st| child_ns(st, A_NS, tag))?;
    let idx = r
        .attribute("idx")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(0);
    (idx > 0)
        .then(|| resolve_drawing_color_rgba(r, &theme.colors))
        .flatten()
}

fn render_cdr_sp(
    sp: Node,
    (x1, y1, x2, y2): (f64, f64, f64, f64),
    theme: &Theme,
    svg: &mut String,
) {
    let rx = x1.min(x2);
    let ry = y1.min(y2);
    let rw = (x2 - x1).abs();
    let rh = (y2 - y1).abs();
    if rw < 0.5 && rh < 0.5 {
        return;
    }
    let sp_pr = child_ns(sp, CDR_NS, "spPr");
    let style = child_ns(sp, CDR_NS, "style");
    let is_txbox = child_ns(sp, CDR_NS, "nvSpPr")
        .and_then(|nv| child_ns(nv, CDR_NS, "cNvSpPr"))
        .and_then(|c| c.attribute("txBox"))
        .is_some_and(|v| matches!(v, "1" | "true"));

    let xfrm = sp_pr.and_then(|p| child_ns(p, A_NS, "xfrm"));
    let rot_deg = xfrm
        .and_then(|xf| xf.attribute("rot"))
        .and_then(|s| s.parse::<f64>().ok())
        .map(|v| (v / 60000.0).rem_euclid(360.0))
        .unwrap_or(0.0);
    let has_rot = rot_deg > 0.5 && rot_deg < 359.5;
    let is_quarter_rot = (rot_deg - 90.0).abs() < 2.0 || (rot_deg - 270.0).abs() < 2.0;

    let no_fill = sp_pr.is_some_and(|p| child_ns(p, A_NS, "noFill").is_some());
    let fill = if no_fill {
        None
    } else if let Some(sf) = sp_pr.and_then(|p| child_ns(p, A_NS, "solidFill")) {
        resolve_drawing_color_rgba(sf, &theme.colors).filter(|(_, a)| *a > 1e-4)
    } else if !is_txbox {
        resolve_style_ref_rgba(style, "fillRef", theme).filter(|(_, a)| *a > 1e-4)
    } else {
        None
    };

    let mut stroke: Option<(String, f64)> = None;
    let mut stroke_w = 0.75f64;
    if let Some(ln) = sp_pr.and_then(|p| child_ns(p, A_NS, "ln")) {
        if child_ns(ln, A_NS, "noFill").is_none() {
            if let Some(sf) = child_ns(ln, A_NS, "solidFill") {
                stroke = resolve_drawing_color_rgba(sf, &theme.colors).filter(|(_, a)| *a > 1e-4);
            }
            stroke_w = ln
                .attribute("w")
                .and_then(|s| s.parse::<f64>().ok())
                .map(|v| (v / 12700.0).clamp(0.35, 4.0))
                .unwrap_or(0.75);
        }
    } else if !is_txbox {
        stroke = resolve_style_ref_rgba(style, "lnRef", theme).filter(|(_, a)| *a > 1e-4);
    }

    let cx = rx + rw * 0.5;
    let cy = ry + rh * 0.5;
    let (lw, lh) = if is_quarter_rot { (rh, rw) } else { (rw, rh) };
    let lx = cx - lw * 0.5;
    let ly = cy - lh * 0.5;

    if has_rot {
        let _ = write!(svg, "  <g transform=\"rotate({rot_deg:.2} {cx:.2} {cy:.2})\">");
    }

    if fill.is_some() || stroke.is_some() {
        let f_attr = fill.as_ref().map_or("none", |(c, _)| c.as_str());
        let f_op = fill
            .as_ref()
            .filter(|(_, a)| *a < 0.999)
            .map_or_else(String::new, |(_, a)| format!(r#" fill-opacity="{a:.4}""#));
        let s_attr = stroke.as_ref().map_or("none", |(c, _)| c.as_str());
        let s_op = stroke
            .as_ref()
            .filter(|(_, a)| *a < 0.999)
            .map_or_else(String::new, |(_, a)| format!(r#" stroke-opacity="{a:.4}""#));
        let prst = sp_pr
            .and_then(|p| child_ns(p, A_NS, "prstGeom"))
            .and_then(|g| g.attribute("prst"))
            .unwrap_or("rect");
        match prst {
            "ellipse" | "oval" => {
                let _ = write!(
                    svg,
                    "<ellipse cx=\"{cx:.2}\" cy=\"{cy:.2}\" rx=\"{:.2}\" ry=\"{:.2}\" fill=\"{f_attr}\"{f_op} stroke=\"{s_attr}\"{s_op} stroke-width=\"{stroke_w:.2}\"/>",
                    lw * 0.5,
                    lh * 0.5
                );
            }
            "roundRect" => {
                let rad = (lw.min(lh) * 0.16).min(6.0);
                let _ = write!(
                    svg,
                    "<rect x=\"{lx:.2}\" y=\"{ly:.2}\" width=\"{lw:.2}\" height=\"{lh:.2}\" rx=\"{rad:.2}\" ry=\"{rad:.2}\" fill=\"{f_attr}\"{f_op} stroke=\"{s_attr}\"{s_op} stroke-width=\"{stroke_w:.2}\"/>"
                );
            }
            _ => {
                let _ = write!(
                    svg,
                    "<rect x=\"{lx:.2}\" y=\"{ly:.2}\" width=\"{lw:.2}\" height=\"{lh:.2}\" fill=\"{f_attr}\"{f_op} stroke=\"{s_attr}\"{s_op} stroke-width=\"{stroke_w:.2}\"/>"
                );
            }
        }
    }

    if let Some(tx_body) = child_ns(sp, CDR_NS, "txBody") {
        let body_pr = child_ns(tx_body, A_NS, "bodyPr");
        let (scale, spacing) = drawing_text_scale(body_pr);
        let no_wrap = body_pr.and_then(|b| b.attribute("wrap")) == Some("none");
        let l_ins = body_pr
            .and_then(|b| b.attribute("lIns"))
            .and_then(|s| s.parse::<f64>().ok())
            .map(|v| (v / 12700.0).max(0.0))
            .unwrap_or(2.0);
        let r_ins = body_pr
            .and_then(|b| b.attribute("rIns"))
            .and_then(|s| s.parse::<f64>().ok())
            .map(|v| (v / 12700.0).max(0.0))
            .unwrap_or(2.0);
        let t_ins = body_pr
            .and_then(|b| b.attribute("tIns"))
            .and_then(|s| s.parse::<f64>().ok())
            .map(|v| (v / 12700.0).max(0.0))
            .unwrap_or(3.6);
        let b_ins = body_pr
            .and_then(|b| b.attribute("bIns"))
            .and_then(|s| s.parse::<f64>().ok())
            .map(|v| (v / 12700.0).max(0.0))
            .unwrap_or(3.6);
        let valign = body_pr.and_then(|b| b.attribute("anchor")).unwrap_or("t");

        let inner_w = (lw - l_ins - r_ins).max(8.0);
        // (line_text, sz_pt, line_mult, font_stack, bold, italic, color, algn)
        let mut rendered_lines: Vec<(String, f64, f64, String, bool, bool, String, &'static str)> =
            Vec::new();
        for p in tx_body.children().filter(|n| is_ns(*n, A_NS, "p")) {
            let p_pr = child_ns(p, A_NS, "pPr");
            let algn = match p_pr.and_then(|pp| pp.attribute("algn")) {
                Some("ctr") => "middle",
                Some("r") => "end",
                _ => "start",
            };
            let line_mult = p_pr
                .and_then(|pp| child_ns(pp, A_NS, "lnSpc"))
                .and_then(|ls| child_ns(ls, A_NS, "spcPct"))
                .and_then(|sp| sp.attribute("val"))
                .and_then(drawing_percentage)
                .map(|v| (v * 1.15).clamp(0.95, 2.2))
                .unwrap_or(1.15) * spacing;
            let def_rpr = p_pr
                .and_then(|pp| child_ns(pp, A_NS, "defRPr"))
                .or_else(|| child_ns(p, A_NS, "endParaRPr"));

            let mut para_text = String::new();
            let base_sz = def_rpr
                .and_then(|r| r.attribute("sz"))
                .and_then(|s| s.parse::<f64>().ok())
                .map(|v| v / 100.0)
                .unwrap_or(10.0);
            let base_bold = def_rpr
                .and_then(|r| r.attribute("b"))
                .is_some_and(|v| matches!(v, "1" | "true"));
            let base_italic = def_rpr
                .and_then(|r| r.attribute("i"))
                .is_some_and(|v| matches!(v, "1" | "true"));
            let base_color = def_rpr
                .and_then(|r| child_ns(r, A_NS, "solidFill"))
                .and_then(|sf| resolve_drawing_color(sf, &theme.colors))
                .or_else(|| theme.colors.get("dk1").cloned())
                .unwrap_or_else(|| "#000000".to_owned());
            let base_family = theme.minor_latin.clone();

            let mut sz_pt = base_sz;
            let mut bold = base_bold;
            let mut italic = base_italic;
            let mut color = base_color.clone();
            let mut family = base_family.clone();
            let mut best_run_chars = 0usize;

            for child in p.children().filter(Node::is_element) {
                if is_ns(child, A_NS, "br") {
                    para_text.push('\n');
                } else if is_ns(child, A_NS, "r") {
                    let run_text = child_ns(child, A_NS, "t")
                        .and_then(|t| t.text())
                        .unwrap_or("");
                    let run_chars = run_text.trim().chars().count();
                    para_text.push_str(run_text);
                    if run_chars > best_run_chars || best_run_chars == 0 {
                        best_run_chars = run_chars.max(1);
                        let mut r_sz = base_sz;
                        let mut r_bold = base_bold;
                        let mut r_italic = base_italic;
                        let mut r_color = base_color.clone();
                        let mut r_family = base_family.clone();
                        if let Some(rpr) = child_ns(child, A_NS, "rPr") {
                            if let Some(v) = rpr
                                .attribute("sz")
                                .and_then(|s| s.parse::<f64>().ok())
                                .map(|v| v / 100.0)
                            {
                                r_sz = v;
                            }
                            if let Some(b) = rpr.attribute("b") {
                                r_bold = matches!(b, "1" | "true");
                            }
                            if let Some(i) = rpr.attribute("i") {
                                r_italic = matches!(i, "1" | "true");
                            }
                            if let Some(c) = child_ns(rpr, A_NS, "solidFill")
                                .and_then(|sf| resolve_drawing_color(sf, &theme.colors))
                            {
                                r_color = c;
                            }
                            if let Some(tf) = child_ns(rpr, A_NS, "latin")
                                .and_then(|l| l.attribute("typeface"))
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                r_family = match tf {
                                    "+mn-lt" => theme.minor_latin.clone(),
                                    "+mj-lt" => theme.major_latin.clone(),
                                    other => other.to_owned(),
                                };
                            }
                        }
                        sz_pt = r_sz;
                        bold = r_bold;
                        italic = r_italic;
                        color = r_color;
                        family = r_family;
                    }
                }
            }
            sz_pt *= scale;
            let trimmed = para_text.trim();
            let font_stack = crate::wmf::svg_font_family_stack_with_defaults(
                &family,
                &["Calibri", "Arial"],
            );
            if trimmed.is_empty() {
                // Preserve leading and intermediate blank paragraphs so footnote
                // overlays keep their vertical offset inside the anchor rectangle.
                rendered_lines.push((
                    String::new(),
                    sz_pt,
                    line_mult,
                    font_stack,
                    bold,
                    italic,
                    color,
                    algn,
                ));
                continue;
            }
            let lines = if no_wrap {
                trimmed.split('\n').map(str::to_owned).collect()
            } else {
                wrap_overlay_text(trimmed, inner_w, sz_pt, &family, bold, italic)
            };
            for line in lines {
                rendered_lines.push((
                    line,
                    sz_pt,
                    line_mult,
                    font_stack.clone(),
                    bold,
                    italic,
                    color.clone(),
                    algn,
                ));
            }
        }
        while rendered_lines.last().is_some_and(|l| l.0.is_empty()) {
            rendered_lines.pop();
        }

        if !rendered_lines.is_empty() {
            let total_h: f64 = rendered_lines.iter().map(|l| l.1 * l.2).sum();
            let avail_h = (lh - t_ins - b_ins).max(1.0);
            let mut cur_y = match valign {
                "ctr" => ly + t_ins + ((avail_h - total_h) * 0.5).max(0.0),
                "b" => ly + lh - b_ins - total_h,
                _ => ly + t_ins,
            };
            for (line, sz_pt, line_mult, font_stack, bold, italic, color, algn) in rendered_lines {
                if !line.is_empty() {
                    let tx = match algn {
                        "middle" => lx + l_ins + inner_w * 0.5,
                        "end" => lx + lw - r_ins,
                        _ => lx + l_ins,
                    };
                    let baseline_y = cur_y + sz_pt * 0.85;
                    let w_attr = if bold { " font-weight=\"bold\"" } else { "" };
                    let i_attr = if italic { " font-style=\"italic\"" } else { "" };
                    let _ = write!(
                        svg,
                        "<text x=\"{tx:.2}\" y=\"{baseline_y:.2}\" text-anchor=\"{algn}\" font-family=\"{font_stack}\" font-size=\"{sz_pt:.2}\"{w_attr}{i_attr} fill=\"{color}\">{}</text>",
                        xml_escape(&line)
                    );
                }
                cur_y += sz_pt * line_mult;
            }
        }
    }

    if has_rot {
        svg.push_str("</g>\n");
    }
}

fn wrap_overlay_text(
    text: &str,
    max_width_pt: f64,
    size_pt: f64,
    family: &str,
    bold: bool,
    italic: bool,
) -> Vec<String> {
    let font_data = crate::metrics::find_font_file_or_open(&family.to_lowercase(), bold, italic)
        .or_else(|| crate::metrics::find_font_file_or_open("calibri", bold, italic))
        .and_then(|(path, _)| std::fs::read(path).ok());
    let face = font_data
        .as_deref()
        .and_then(|data| ttf_parser::Face::parse(data, 0).ok());
    let fallback_factor = if bold { 0.52 } else { 0.46 };
    let measure = |s: &str| {
        font_width(s, size_pt, face.as_ref())
            .unwrap_or_else(|| s.chars().count() as f64 * size_pt * fallback_factor)
    };
    let mut lines = Vec::new();
    for raw_para in text.split('\n') {
        let mut cur = String::new();
        for word in raw_para.split_whitespace() {
            if cur.is_empty() {
                cur.push_str(word);
            } else {
                let candidate = format!("{cur} {word}");
                if measure(&candidate) <= max_width_pt + 0.5 {
                    cur = candidate;
                } else {
                    lines.push(cur);
                    cur = word.to_owned();
                }
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    if lines.is_empty() {
        lines.push(text.to_owned());
    }
    lines
}

fn render_cdr_cxn(
    cxn: Node,
    (x1, y1, x2, y2): (f64, f64, f64, f64),
    theme: &Theme,
    svg: &mut String,
) {
    let sp_pr = child_ns(cxn, CDR_NS, "spPr");
    let style = child_ns(cxn, CDR_NS, "style");
    let mut stroke: Option<(String, f64)> = None;
    let mut stroke_w = 0.75f64;
    if let Some(ln) = sp_pr.and_then(|p| child_ns(p, A_NS, "ln")) {
        if child_ns(ln, A_NS, "noFill").is_none() {
            if let Some(sf) = child_ns(ln, A_NS, "solidFill") {
                stroke = resolve_drawing_color_rgba(sf, &theme.colors).filter(|(_, a)| *a > 1e-4);
            }
            stroke_w = ln
                .attribute("w")
                .and_then(|s| s.parse::<f64>().ok())
                .map(|v| (v / 12700.0).clamp(0.35, 4.0))
                .unwrap_or(0.75);
        }
    }
    if stroke.is_none() {
        stroke = resolve_style_ref_rgba(style, "lnRef", theme).filter(|(_, a)| *a > 1e-4);
    }
    let Some((sc, s_alpha)) = stroke else {
        return;
    };
    let xfrm = sp_pr.and_then(|p| child_ns(p, A_NS, "xfrm"));
    let flip_h = xfrm
        .and_then(|xf| xf.attribute("flipH"))
        .is_some_and(|v| matches!(v, "1" | "true"));
    let flip_v = xfrm
        .and_then(|xf| xf.attribute("flipV"))
        .is_some_and(|v| matches!(v, "1" | "true"));
    let (mut lx1, mut lx2) = (x1.min(x2), x1.max(x2));
    let (mut ly1, mut ly2) = (y1.min(y2), y1.max(y2));
    if flip_h {
        std::mem::swap(&mut lx1, &mut lx2);
    }
    if flip_v {
        std::mem::swap(&mut ly1, &mut ly2);
    }
    let s_op = if s_alpha < 0.999 {
        format!(r#" stroke-opacity="{s_alpha:.4}""#)
    } else {
        String::new()
    };
    let _ = writeln!(
        svg,
        "  <line x1=\"{lx1:.2}\" y1=\"{ly1:.2}\" x2=\"{lx2:.2}\" y2=\"{ly2:.2}\" stroke=\"{sc}\"{s_op} stroke-width=\"{stroke_w:.2}\"/>"
    );
}

/// Renders DrawingML `<c:userShapes>` overlays (ECMA-376 §21.2.2.221 / §21.3.2) onto the chart SVG.
pub(super) fn render_user_shapes(
    chart_root: Node,
    rels: &HashMap<String, String>,
    parts: &HashMap<String, Vec<u8>>,
    theme: &Theme,
    w: f64,
    h: f64,
) -> String {
    let Some(rid) = child_ns(chart_root, C_NS, "userShapes").and_then(|u| attr_ns(u, R_NS, "id"))
    else {
        return String::new();
    };
    let Some(part_path) = rels.get(rid) else {
        return String::new();
    };
    let Some(raw) = parts.get(part_path) else {
        return String::new();
    };
    let Ok(txt) = std::str::from_utf8(raw) else {
        return String::new();
    };
    let Ok(doc) = Document::parse(txt) else {
        return String::new();
    };
    let mut out = String::new();
    for anchor in doc
        .root_element()
        .children()
        .filter(|n| is_ns(*n, CDR_NS, "relSizeAnchor") || is_ns(*n, CDR_NS, "absSizeAnchor"))
    {
        let Some(coords) = anchor_box(anchor, w, h) else {
            continue;
        };
        if let Some(sp) = child_ns(anchor, CDR_NS, "sp") {
            render_cdr_sp(sp, coords, theme, &mut out);
        } else if let Some(cxn) = child_ns(anchor, CDR_NS, "cxnSp") {
            render_cdr_cxn(cxn, coords, theme, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::styles::parse_theme;

    #[test]
    fn strict_absolute_chart_extent_uses_points_and_preserves_relative_origin() {
        let mut xml = br#"<absSizeAnchor xmlns="http://purl.oclc.org/ooxml/drawingml/chartDrawing">
            <from><x>0.25</x><y>0.5</y></from><ext cx="1in" cy="12pt"/>
        </absSizeAnchor>"#.to_vec();
        assert!(crate::strict_ooxml::normalize_part("word/drawings/drawing.xml", &mut xml));
        let doc = Document::parse(std::str::from_utf8(&xml).unwrap()).unwrap();
        assert_eq!(anchor_box(doc.root_element(), 200.0, 100.0), Some((50.0, 50.0, 122.0, 62.0)));
    }

    #[test]
    fn strict_chart_text_scales_fonts_and_line_spacing_before_alignment() {
        let mut xml = br#"<sp xmlns="http://purl.oclc.org/ooxml/drawingml/chartDrawing"
            xmlns:a="http://purl.oclc.org/ooxml/drawingml/main">
            <txBody><a:bodyPr anchor="b" bIns="2pt" lIns="3pt" wrap="none">
              <a:normAutofit fontScale="50%" lnSpcReduction="20%"/>
            </a:bodyPr><a:p><a:pPr><a:lnSpc><a:spcPct val="125%"/></a:lnSpc></a:pPr>
              <a:r><a:rPr sz="20pt"/><a:t>A</a:t></a:r><a:br/><a:r><a:t>B</a:t></a:r>
            </a:p></txBody></sp>"#.to_vec();
        assert!(crate::strict_ooxml::normalize_part("word/drawings/chart.xml", &mut xml));
        let doc = Document::parse(std::str::from_utf8(&xml).unwrap()).unwrap();
        let mut svg = String::new();
        render_cdr_sp(doc.root_element(), (0.0, 0.0, 90.0, 40.0), &parse_theme(&HashMap::new()), &mut svg);
        assert_eq!(svg.matches(r#"font-size="10.00""#).count(), 2, "{svg}");
        assert!(svg.contains(r#"x="3.00" y="23.50""#), "{svg}");
        assert!(svg.contains(r#"x="3.00" y="35.00""#), "{svg}");
    }

    #[test]
    fn theme_override_updates_chart_palette_and_fonts() {
        let base = parse_theme(&HashMap::new());
        let xml = br#"<a:themeOverride xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
          <a:clrScheme name="Custom">
            <a:dk1><a:sysClr val="windowText" lastClr="111111"/></a:dk1>
            <a:accent1><a:srgbClr val="4F81BD"/></a:accent1>
            <a:accent2><a:srgbClr val="C0504D"/></a:accent2>
          </a:clrScheme>
          <a:fontScheme name="Custom">
            <a:majorFont><a:latin typeface="Cambria"/></a:majorFont>
            <a:minorFont><a:latin typeface="Georgia"/></a:minorFont>
          </a:fontScheme>
        </a:themeOverride>"#;
        let overridden = apply_theme_override(&base, xml);
        assert_eq!(overridden.colors.get("accent1").map(String::as_str), Some("#4F81BD"));
        assert_eq!(overridden.colors.get("accent2").map(String::as_str), Some("#C0504D"));
        assert_eq!(overridden.colors.get("text1").map(String::as_str), Some("#111111"));
        assert_eq!(overridden.major_latin, "Cambria");
        assert_eq!(overridden.minor_latin, "Georgia");
    }

    #[test]
    fn user_shapes_renders_rotated_textbox_and_connector() {
        let base = parse_theme(&HashMap::new());
        let mut parts = HashMap::new();
        parts.insert(
            "word/charts/_rels/chart1.xml.rels".to_owned(),
            br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
              <Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chartUserShapes" Target="../drawings/drawing1.xml"/>
            </Relationships>"#
                .to_vec(),
        );
        parts.insert(
            "word/drawings/drawing1.xml".to_owned(),
            br#"<c:userShapes xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"
              xmlns:cdr="http://schemas.openxmlformats.org/drawingml/2006/chartDrawing"
              xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
              <cdr:relSizeAnchor>
                <cdr:from><cdr:x>0.01</cdr:x><cdr:y>0.10</cdr:y></cdr:from>
                <cdr:to><cdr:x>0.10</cdr:x><cdr:y>0.80</cdr:y></cdr:to>
                <cdr:sp>
                  <cdr:nvSpPr><cdr:cNvPr id="2" name="TB"/><cdr:cNvSpPr txBox="1"/></cdr:nvSpPr>
                  <cdr:spPr><a:xfrm rot="16200000"/></cdr:spPr>
                  <cdr:txBody><a:bodyPr wrap="none"/><a:p><a:pPr algn="ctr"/><a:r><a:rPr sz="1200"/><a:t>Axis Note</a:t></a:r></a:p></cdr:txBody>
                </cdr:sp>
              </cdr:relSizeAnchor>
              <cdr:relSizeAnchor>
                <cdr:from><cdr:x>0.2</cdr:x><cdr:y>0.5</cdr:y></cdr:from>
                <cdr:to><cdr:x>0.8</cdr:x><cdr:y>0.5</cdr:y></cdr:to>
                <cdr:cxnSp>
                  <cdr:spPr><a:ln w="12700"><a:solidFill><a:srgbClr val="FF0000"/></a:solidFill></a:ln></cdr:spPr>
                </cdr:cxnSp>
              </cdr:relSizeAnchor>
            </c:userShapes>"#
                .to_vec(),
        );
        let chart_xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
            <c:userShapes r:id="rId5"/></c:chartSpace>"#;
        let doc = Document::parse(chart_xml).unwrap();
        let rels = resolve_chart_rels(&parts, "word/charts/chart1.xml");
        let svg = render_user_shapes(doc.root_element(), &rels.by_id, &parts, &base, 400.0, 200.0);
        assert!(svg.contains("rotate(270.00"), "missing 270deg rotation: {svg}");
        assert!(svg.contains("Axis Note"), "missing userShapes text: {svg}");
        assert!(svg.contains("<line "), "missing connector line: {svg}");
        assert!(svg.contains("#FF0000"), "missing connector color: {svg}");
    }

    #[test]
    fn user_shapes_preserves_leading_blank_paragraphs_and_dominant_run_font_size() {
        let base = parse_theme(&HashMap::new());
        let mut parts = HashMap::new();
        parts.insert(
            "word/charts/_rels/chart1.xml.rels".to_owned(),
            br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
              <Relationship Id="rId5" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chartUserShapes" Target="../drawings/drawing1.xml"/>
            </Relationships>"#
                .to_vec(),
        );
        parts.insert(
            "word/drawings/drawing1.xml".to_owned(),
            br#"<c:userShapes xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"
              xmlns:cdr="http://schemas.openxmlformats.org/drawingml/2006/chartDrawing"
              xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
              <cdr:relSizeAnchor>
                <cdr:from><cdr:x>0.05</cdr:x><cdr:y>0.70</cdr:y></cdr:from>
                <cdr:to><cdr:x>0.95</cdr:x><cdr:y>1.00</cdr:y></cdr:to>
                <cdr:sp>
                  <cdr:nvSpPr><cdr:cNvPr id="2" name="Note"/><cdr:cNvSpPr txBox="1"/></cdr:nvSpPr>
                  <cdr:spPr/>
                  <cdr:txBody><a:bodyPr tIns="0" bIns="0"/>
                    <a:p><a:endParaRPr sz="800"/></a:p>
                    <a:p><a:endParaRPr sz="800"/></a:p>
                    <a:p>
                      <a:r><a:rPr sz="1100"/><a:t>*</a:t></a:r>
                      <a:r><a:rPr sz="800"/><a:t>Explanatory footnote text rendered at dominant eight point size.</a:t></a:r>
                    </a:p>
                    <a:p><a:endParaRPr sz="800"/></a:p>
                  </cdr:txBody>
                </cdr:sp>
              </cdr:relSizeAnchor>
            </c:userShapes>"#
                .to_vec(),
        );
        let chart_xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
            <c:userShapes r:id="rId5"/></c:chartSpace>"#;
        let doc = Document::parse(chart_xml).unwrap();
        let rels = resolve_chart_rels(&parts, "word/charts/chart1.xml");
        let svg = render_user_shapes(doc.root_element(), &rels.by_id, &parts, &base, 400.0, 200.0);
        assert!(
            svg.contains("font-size=\"8.00\""),
            "dominant run size (8pt) must win over 1-char marker run (11pt): {svg}"
        );
        let y_pos: f64 = svg
            .split("y=\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        // Top of box is 0.70 * 200 = 140pt; two 8pt blank paragraphs push text down by ~18.4pt.
        assert!(
            y_pos > 160.0,
            "leading blank paragraphs must offset text downward, got y={y_pos}: {svg}"
        );
    }
}
