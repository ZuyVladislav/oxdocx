//! Native OMML (`<m:oMath>` / `<m:oMathPara>`) parser and OpenType `MATH` typesetter.
//!
//! Reads OpenType `MATH` constants, per-glyph `italic_corrections` / `top_accent_attachments`,
//! and growable `variants` / `GlyphAssembly` constructions directly via `ttf-parser`, emitting
//! vector primitives ([`CompiledMathSnippet`]) for `krilla::Surface` with zero Typst calls.

use std::collections::{HashMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};

use krilla::text::Font as KrillaFont;
use roxmltree::Node;
use ttf_parser::{Face, GlyphId, math::Table as MathTable};

use crate::xml_util::{M_NS, W_NS, alternate_content_branch, attr_w, child_w, int_attr, is_w, onoff};

use super::font_pool::{FontId, FontPool};
use super::ir::{ParaAlign, RgbColor};
use super::math_fallback::{CompiledMathSnippet, MathCurveOp, MathGlyph, MathVectorPrim};

const MAX_MATH_DEPTH: usize = 48;

/// Top-level native OMML intermediate representation attached to [`super::ir::InlineIR::Math`].
#[derive(Debug, Clone)]
pub struct MathIR {
    pub nodes: Vec<MathNode>,
    pub display: bool,
    pub size_pt: f64,
    /// Inherited surrounding paragraph font size (`p_mark`) used as fallback control size for
    /// `<m:sSup>` / `<m:sSubSup>` nodes without an explicit `<m:ctrlPr><w:rPr><w:sz/>`.
    pub para_size_pt: f64,
    pub color: RgbColor,
    /// Word inline math-zone horizontal boundary padding in ems (matching spaces adjacent to `<m:oMath>`).
    pub left_pad_em: f64,
    pub right_pad_em: f64,
    /// True when any run inside this OMML expression carries a tracked-changes revision.
    pub has_revision: bool,
}

impl MathIR {
    /// Produces a compact deterministic cache key for snippet deduplication.
    pub fn cache_key(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.display.hash(&mut h);
        ((self.size_pt * 10.0).round() as i64).hash(&mut h);
        ((self.para_size_pt * 10.0).round() as i64).hash(&mut h);
        self.color.hash(&mut h);
        ((self.left_pad_em * 100.0).round() as i64).hash(&mut h);
        ((self.right_pad_em * 100.0).round() as i64).hash(&mut h);
        for n in &self.nodes {
            n.hash_into(&mut h);
        }
        h.finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MathScript {
    Roman,
    SansSerif,
    Script,
    Fraktur,
    DoubleStruck,
    Monospace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MathSty {
    Auto,
    Plain,
    Bold,
    Italic,
    BoldItalic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FracKind {
    Bar,
    Skewed,
    Linear,
    NoBar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NaryLimLoc {
    Auto,
    SubSup,
    UndOvr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BarPos {
    Top,
    Bot,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct BorderBoxFlags {
    pub hide_top: bool,
    pub hide_bot: bool,
    pub hide_left: bool,
    pub hide_right: bool,
    pub strike_h: bool,
    pub strike_v: bool,
    pub strike_bltr: bool,
    pub strike_tlbr: bool,
}

#[derive(Debug, Clone)]
pub struct MathRun {
    pub text: String,
    pub normal_text: bool,
    pub script: MathScript,
    pub sty: MathSty,
    pub color: Option<RgbColor>,
    pub size_pt: Option<f64>,
    pub underline: bool,
    pub double_underline: bool,
    pub strike: bool,
    pub double_strike: bool,
}

#[derive(Debug, Clone)]
pub enum MathNode {
    Run(MathRun),
    Fraction {
        kind: FracKind,
        num: Vec<MathNode>,
        den: Vec<MathNode>,
    },
    Radical {
        deg: Option<Vec<MathNode>>,
        base: Vec<MathNode>,
    },
    Sub {
        base: Vec<MathNode>,
        sub: Vec<MathNode>,
    },
    Sup {
        base: Vec<MathNode>,
        sup: Vec<MathNode>,
        ctrl_size_pt: Option<f64>,
    },
    SubSup {
        base: Vec<MathNode>,
        sub: Vec<MathNode>,
        sup: Vec<MathNode>,
        ctrl_size_pt: Option<f64>,
    },
    PreSubSup {
        sub: Vec<MathNode>,
        sup: Vec<MathNode>,
        base: Vec<MathNode>,
    },
    Nary {
        chr: char,
        lim_loc: NaryLimLoc,
        grow: bool,
        sub: Option<Vec<MathNode>>,
        sup: Option<Vec<MathNode>>,
        expr: Vec<MathNode>,
    },
    Delim {
        beg: Option<char>,
        sep: Option<char>,
        end: Option<char>,
        grow: bool,
        elements: Vec<Vec<MathNode>>,
    },
    Matrix {
        rows: Vec<Vec<Vec<MathNode>>>,
        col_aligns: Vec<ParaAlign>,
    },
    EqArr {
        rows: Vec<Vec<MathNode>>,
    },
    Accent {
        chr: char,
        base: Vec<MathNode>,
    },
    Bar {
        pos: BarPos,
        base: Vec<MathNode>,
    },
    LimLow {
        base: Vec<MathNode>,
        lim: Vec<MathNode>,
    },
    LimUpp {
        base: Vec<MathNode>,
        lim: Vec<MathNode>,
    },
    Func {
        name: Vec<MathNode>,
        arg: Vec<MathNode>,
    },
    Box {
        base: Vec<MathNode>,
    },
    BorderBox {
        flags: BorderBoxFlags,
        base: Vec<MathNode>,
    },
    GroupChr {
        chr: char,
        pos: BarPos,
        vert_jc: BarPos,
        base: Vec<MathNode>,
    },
    Phantom {
        base: Vec<MathNode>,
        show: bool,
        zero_wid: bool,
        zero_asc: bool,
        zero_desc: bool,
    },
}

impl MathNode {
    fn hash_into(&self, h: &mut DefaultHasher) {
        std::mem::discriminant(self).hash(h);
        match self {
            Self::Run(r) => {
                r.text.hash(h);
                r.normal_text.hash(h);
                r.script.hash(h);
                r.sty.hash(h);
                r.color.hash(h);
                r.size_pt.map(|v| (v * 10.0).round() as i64).hash(h);
                r.underline.hash(h);
                r.double_underline.hash(h);
                r.strike.hash(h);
                r.double_strike.hash(h);
            }
            Self::Fraction { kind, num, den } => {
                kind.hash(h);
                hash_nodes(num, h);
                hash_nodes(den, h);
            }
            Self::Radical { deg, base } => {
                deg.is_some().hash(h);
                if let Some(d) = deg {
                    hash_nodes(d, h);
                }
                hash_nodes(base, h);
            }
            Self::Sub { base, sub } => {
                hash_nodes(base, h);
                hash_nodes(sub, h);
            }
            Self::Sup {
                base,
                sup,
                ctrl_size_pt,
            } => {
                hash_nodes(base, h);
                hash_nodes(sup, h);
                ctrl_size_pt.map(|s| (s * 10.0).round() as i64).hash(h);
            }
            Self::SubSup {
                base,
                sub,
                sup,
                ctrl_size_pt,
            } => {
                hash_nodes(base, h);
                hash_nodes(sub, h);
                hash_nodes(sup, h);
                ctrl_size_pt.map(|s| (s * 10.0).round() as i64).hash(h);
            }
            Self::PreSubSup { sub, sup, base } => {
                hash_nodes(sub, h);
                hash_nodes(sup, h);
                hash_nodes(base, h);
            }
            Self::Nary {
                chr,
                lim_loc,
                grow,
                sub,
                sup,
                expr,
            } => {
                chr.hash(h);
                lim_loc.hash(h);
                grow.hash(h);
                if let Some(s) = sub {
                    hash_nodes(s, h);
                }
                if let Some(s) = sup {
                    hash_nodes(s, h);
                }
                hash_nodes(expr, h);
            }
            Self::Delim {
                beg,
                sep,
                end,
                grow,
                elements,
            } => {
                beg.hash(h);
                sep.hash(h);
                end.hash(h);
                grow.hash(h);
                elements.len().hash(h);
                for el in elements {
                    hash_nodes(el, h);
                }
            }
            Self::Matrix { rows, col_aligns } => {
                rows.len().hash(h);
                for row in rows {
                    row.len().hash(h);
                    for cell in row {
                        hash_nodes(cell, h);
                    }
                }
                col_aligns.len().hash(h);
                for a in col_aligns {
                    (*a as u8).hash(h);
                }
            }
            Self::EqArr { rows } => {
                rows.len().hash(h);
                for r in rows {
                    hash_nodes(r, h);
                }
            }
            Self::Accent { chr, base } => {
                chr.hash(h);
                hash_nodes(base, h);
            }
            Self::Bar { pos, base } => {
                pos.hash(h);
                hash_nodes(base, h);
            }
            Self::LimLow { base, lim } | Self::LimUpp { base, lim } => {
                hash_nodes(base, h);
                hash_nodes(lim, h);
            }
            Self::Func { name, arg } => {
                hash_nodes(name, h);
                hash_nodes(arg, h);
            }
            Self::Box { base } => hash_nodes(base, h),
            Self::BorderBox { flags, base } => {
                flags.hash(h);
                hash_nodes(base, h);
            }
            Self::GroupChr {
                chr,
                pos,
                vert_jc,
                base,
            } => {
                chr.hash(h);
                pos.hash(h);
                vert_jc.hash(h);
                hash_nodes(base, h);
            }
            Self::Phantom {
                base,
                show,
                zero_wid,
                zero_asc,
                zero_desc,
            } => {
                show.hash(h);
                zero_wid.hash(h);
                zero_asc.hash(h);
                zero_desc.hash(h);
                hash_nodes(base, h);
            }
        }
    }
}

fn hash_nodes(nodes: &[MathNode], h: &mut DefaultHasher) {
    nodes.len().hash(h);
    for n in nodes {
        n.hash_into(h);
    }
}

// ================================================================================================
// Part 1: Direct OMML XML -> MathIR Parser
// ================================================================================================

fn is_m(node: Node, local: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == local
        && (node.tag_name().namespace() == Some(M_NS) || node.tag_name().namespace().is_none())
}

fn child_m<'a, 'input>(parent: Node<'a, 'input>, local: &str) -> Option<Node<'a, 'input>> {
    parent.children().find(|c| is_m(*c, local))
}

fn attr_m<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attribute((M_NS, name)).or_else(|| node.attribute(name))
}

fn m_onoff(node: Option<Node>, default: bool) -> bool {
    let Some(n) = node else {
        return false;
    };
    match attr_m(n, "val").or_else(|| attr_w(n, "val")) {
        None => default,
        Some(v) => !matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off"),
    }
}

/// Parses an `<m:oMath>` or `<m:oMathPara>` XML element directly into a [`MathIR`].
pub fn parse_omml_element(
    node: Node,
    base_size_pt: f64,
    base_color: RgbColor,
) -> Option<MathIR> {
    let empty_theme = HashMap::new();
    parse_omml_element_with_theme(node, base_size_pt, base_color, &empty_theme)
}

/// Parses an `<m:oMath>` or `<m:oMathPara>` XML element directly into a [`MathIR`],
/// resolving `<w:color w:themeColor="..." w:themeTint="..." w:themeShade="..."/>` against `theme_colors`.
pub fn parse_omml_element_with_theme(
    node: Node,
    base_size_pt: f64,
    base_color: RgbColor,
    theme_colors: &HashMap<String, String>,
) -> Option<MathIR> {
    let display = node.tag_name().name() == "oMathPara";
    let mut nodes = Vec::new();
    if display {
        for ch in node.children().filter(|c| c.is_element()) {
            if is_m(ch, "oMath") {
                parse_omml_children(ch, &mut nodes, 0, theme_colors);
            }
        }
    } else {
        parse_omml_children(node, &mut nodes, 0, theme_colors);
    }
    if nodes.is_empty() {
        return None;
    }
    let has_revision = node
        .descendants()
        .any(|n| is_m(n, "r") && crate::revisions::has_run_revision(n));
    let size_pt = resolve_omml_base_size_pt(node, base_size_pt);
    Some(MathIR {
        nodes,
        display,
        size_pt: size_pt.clamp(4.0, 96.0),
        para_size_pt: base_size_pt.clamp(4.0, 96.0),
        color: base_color,
        left_pad_em: 0.0,
        right_pad_em: 0.0,
        has_revision,
    })
}

/// Resolves the base font size for an `<m:oMath>` / `<m:oMathPara>` element.
/// Ignores `<w:sz>` inside `<m:ctrlPr>` and script/limit slots (`<m:lim>`, `<m:sub>`, `<m:sup>`,
/// `<m:deg>`) so smaller underbrace/subscript annotations do not shrink the main equation size.
fn resolve_omml_base_size_pt(node: Node, base_size_pt: f64) -> f64 {
    let mut explicit_main_sz: Option<f64> = None;
    let mut has_inherited_main_run = false;
    let mut saw_main_run = false;
    for mr in node.descendants().filter(|n| is_m(*n, "r")) {
        let in_script_or_ctrl = mr.ancestors().skip(1).take_while(|a| *a != node).any(|a| {
            a.tag_name().namespace() == Some(M_NS)
                && matches!(
                    a.tag_name().name(),
                    "ctrlPr" | "lim" | "sub" | "sup" | "deg"
                )
        });
        if in_script_or_ctrl {
            continue;
        }
        saw_main_run = true;
        if let Some(sv) = child_w(mr, "rPr")
            .and_then(|rp| child_w(rp, "sz"))
            .and_then(|s| int_attr(Some(s), "val"))
            .filter(|&v| v > 0)
        {
            let pt = (sv as f64 / 2.0).clamp(4.0, 96.0);
            explicit_main_sz = Some(explicit_main_sz.map_or(pt, |cur| cur.max(pt)));
        } else {
            has_inherited_main_run = true;
        }
    }
    if let Some(emsz) = explicit_main_sz {
        if !has_inherited_main_run || emsz > base_size_pt {
            return emsz;
        }
        return base_size_pt;
    }
    if saw_main_run {
        return base_size_pt;
    }
    for d in node.descendants() {
        if is_w(d, "sz") {
            let in_ctrl = d
                .ancestors()
                .skip(1)
                .take_while(|a| *a != node)
                .any(|a| is_m(a, "ctrlPr"));
            if in_ctrl {
                continue;
            }
            if let Some(v) = int_attr(Some(d), "val").filter(|&v| v > 0) {
                return (v as f64 / 2.0).clamp(4.0, 96.0);
            }
        }
    }
    base_size_pt
}

fn parse_omml_children(
    parent: Node,
    out: &mut Vec<MathNode>,
    depth: usize,
    theme_colors: &HashMap<String, String>,
) {
    if depth >= MAX_MATH_DEPTH {
        return;
    }
    for ch in parent.children().filter(|c| c.is_element()) {
        if ch.tag_name().name() == "AlternateContent" {
            if let Some(branch) = alternate_content_branch(ch) {
                parse_omml_children(branch, out, depth + 1, theme_colors);
            }
            continue;
        }
        let name = ch.tag_name().name();
        let ns = ch.tag_name().namespace();
        if ns == Some(W_NS) {
            match name {
                "ins" | "moveTo" | "smartTag" | "hyperlink" => {
                    parse_omml_children(ch, out, depth + 1, theme_colors);
                }
                "sdt" => {
                    if let Some(sc) = child_w(ch, "sdtContent") {
                        parse_omml_children(sc, out, depth + 1, theme_colors);
                    }
                }
                "r" => {
                    if let Some(run) = parse_word_run_in_math(ch, theme_colors) {
                        out.push(MathNode::Run(run));
                    }
                }
                _ => {}
            }
            continue;
        }
        if ns != Some(M_NS) && ns.is_some() {
            continue;
        }
        match name {
            "r" => {
                if let Some(run) = parse_math_run(ch, theme_colors) {
                    out.push(MathNode::Run(run));
                }
            }
            "f" => {
                let kind = child_m(ch, "fPr")
                    .and_then(|pr| child_m(pr, "type"))
                    .and_then(|t| attr_m(t, "val"))
                    .map(|v| match v.to_ascii_lowercase().as_str() {
                        "skw" => FracKind::Skewed,
                        "lin" => FracKind::Linear,
                        "nobar" => FracKind::NoBar,
                        _ => FracKind::Bar,
                    })
                    .unwrap_or(FracKind::Bar);
                let num = parse_m_sub(ch, "num", depth + 1, theme_colors);
                let den = parse_m_sub(ch, "den", depth + 1, theme_colors);
                out.push(MathNode::Fraction { kind, num, den });
            }
            "rad" => {
                let deg_hide = child_m(ch, "radPr")
                    .and_then(|pr| child_m(pr, "degHide"))
                    .is_some_and(|n| m_onoff(Some(n), true));
                let deg = if deg_hide {
                    None
                } else {
                    let d = parse_m_sub(ch, "deg", depth + 1, theme_colors);
                    (!d.is_empty()).then_some(d)
                };
                let base = parse_m_sub(ch, "e", depth + 1, theme_colors);
                out.push(MathNode::Radical { deg, base });
            }
            "sSub" => {
                let base = parse_m_sub(ch, "e", depth + 1, theme_colors);
                let sub = parse_m_sub(ch, "sub", depth + 1, theme_colors);
                out.push(MathNode::Sub { base, sub });
            }
            "sSup" => {
                let ctrl_size_pt = child_m(ch, "sSupPr")
                    .and_then(|pr| child_m(pr, "ctrlPr"))
                    .and_then(|cp| child_w(cp, "rPr"))
                    .and_then(|rp| child_w(rp, "sz"))
                    .and_then(|s| int_attr(Some(s), "val"))
                    .filter(|&v| v > 0)
                    .map(|v| (v as f64 / 2.0).clamp(4.0, 96.0));
                let base = parse_m_sub(ch, "e", depth + 1, theme_colors);
                let sup = parse_m_sub(ch, "sup", depth + 1, theme_colors);
                out.push(MathNode::Sup {
                    base,
                    sup,
                    ctrl_size_pt,
                });
            }
            "sSubSup" => {
                let ctrl_size_pt = child_m(ch, "sSubSupPr")
                    .and_then(|pr| child_m(pr, "ctrlPr"))
                    .and_then(|cp| child_w(cp, "rPr"))
                    .and_then(|rp| child_w(rp, "sz"))
                    .and_then(|s| int_attr(Some(s), "val"))
                    .filter(|&v| v > 0)
                    .map(|v| (v as f64 / 2.0).clamp(4.0, 96.0));
                let base = parse_m_sub(ch, "e", depth + 1, theme_colors);
                let sub = parse_m_sub(ch, "sub", depth + 1, theme_colors);
                let sup = parse_m_sub(ch, "sup", depth + 1, theme_colors);
                out.push(MathNode::SubSup {
                    base,
                    sub,
                    sup,
                    ctrl_size_pt,
                });
            }
            "sPre" => {
                let sub = parse_m_sub(ch, "sub", depth + 1, theme_colors);
                let sup = parse_m_sub(ch, "sup", depth + 1, theme_colors);
                let base = parse_m_sub(ch, "e", depth + 1, theme_colors);
                out.push(MathNode::PreSubSup { sub, sup, base });
            }
            "nary" => {
                let pr = child_m(ch, "naryPr");
                let chr = pr
                    .and_then(|p| child_m(p, "chr"))
                    .and_then(|c| attr_m(c, "val"))
                    .and_then(|s| s.chars().next())
                    .unwrap_or('\u{222B}'); // ∫
                let lim_loc = pr
                    .and_then(|p| child_m(p, "limLoc"))
                    .and_then(|l| attr_m(l, "val"))
                    .map(|v| match v.to_ascii_lowercase().as_str() {
                        "undovr" => NaryLimLoc::UndOvr,
                        "subsup" => NaryLimLoc::SubSup,
                        _ => NaryLimLoc::Auto,
                    })
                    .unwrap_or(NaryLimLoc::Auto);
                let grow = pr
                    .and_then(|p| child_m(p, "grow"))
                    .map_or(false, |g| m_onoff(Some(g), true));
                let sub_hide = pr
                    .and_then(|p| child_m(p, "subHide"))
                    .is_some_and(|n| m_onoff(Some(n), true));
                let sup_hide = pr
                    .and_then(|p| child_m(p, "supHide"))
                    .is_some_and(|n| m_onoff(Some(n), true));
                let sub = if sub_hide {
                    None
                } else {
                    let s = parse_m_sub(ch, "sub", depth + 1, theme_colors);
                    (!s.is_empty()).then_some(s)
                };
                let sup = if sup_hide {
                    None
                } else {
                    let s = parse_m_sub(ch, "sup", depth + 1, theme_colors);
                    (!s.is_empty()).then_some(s)
                };
                let expr = parse_m_sub(ch, "e", depth + 1, theme_colors);
                out.push(MathNode::Nary {
                    chr,
                    lim_loc,
                    grow,
                    sub,
                    sup,
                    expr,
                });
            }
            "d" => {
                let pr = child_m(ch, "dPr");
                let beg = match pr.and_then(|p| child_m(p, "begChr")) {
                    None => Some('('),
                    Some(n) => attr_m(n, "val").and_then(|s| s.chars().next()),
                };
                let end = match pr.and_then(|p| child_m(p, "endChr")) {
                    None => Some(')'),
                    Some(n) => attr_m(n, "val").and_then(|s| s.chars().next()),
                };
                let sep = match pr.and_then(|p| child_m(p, "sepChr")) {
                    None => Some('|'),
                    Some(n) => attr_m(n, "val").and_then(|s| s.chars().next()),
                };
                let grow = pr
                    .and_then(|p| child_m(p, "grow"))
                    .map_or(true, |g| m_onoff(Some(g), true));
                let mut elements = Vec::new();
                for e in ch.children().filter(|c| is_m(*c, "e")) {
                    let mut el = Vec::new();
                    parse_omml_children(e, &mut el, depth + 1, theme_colors);
                    elements.push(el);
                }
                out.push(MathNode::Delim {
                    beg,
                    sep,
                    end,
                    grow,
                    elements,
                });
            }
            "m" => {
                let mut col_aligns = Vec::new();
                if let Some(mcs) = child_m(ch, "mPr").and_then(|p| child_m(p, "mcs")) {
                    for mc in mcs.children().filter(|c| is_m(*c, "mc")) {
                        if let Some(mc_pr) = child_m(mc, "mcPr") {
                            let count = child_m(mc_pr, "count")
                                .and_then(|c| attr_m(c, "val"))
                                .and_then(|v| v.parse::<usize>().ok())
                                .unwrap_or(1)
                                .clamp(1, 64);
                            let align = child_m(mc_pr, "mcJc")
                                .and_then(|j| attr_m(j, "val"))
                                .map(|v| match v.to_ascii_lowercase().as_str() {
                                    "left" | "start" => ParaAlign::Left,
                                    "right" | "end" => ParaAlign::Right,
                                    _ => ParaAlign::Center,
                                })
                                .unwrap_or(ParaAlign::Center);
                            for _ in 0..count {
                                col_aligns.push(align);
                            }
                        }
                    }
                }
                let mut rows = Vec::new();
                for mr in ch.children().filter(|c| is_m(*c, "mr")) {
                    let mut row = Vec::new();
                    for e in mr.children().filter(|c| is_m(*c, "e")) {
                        let mut cell = Vec::new();
                        parse_omml_children(e, &mut cell, depth + 1, theme_colors);
                        row.push(cell);
                    }
                    rows.push(row);
                }
                out.push(MathNode::Matrix { rows, col_aligns });
            }
            "eqArr" => {
                let mut rows = Vec::new();
                for e in ch.children().filter(|c| is_m(*c, "e")) {
                    let mut row = Vec::new();
                    parse_omml_children(e, &mut row, depth + 1, theme_colors);
                    rows.push(row);
                }
                out.push(MathNode::EqArr { rows });
            }
            "acc" => {
                let chr = child_m(ch, "accPr")
                    .and_then(|p| child_m(p, "chr"))
                    .and_then(|c| attr_m(c, "val"))
                    .and_then(|s| s.chars().next())
                    .unwrap_or('\u{0302}'); // combining circumflex
                let base = parse_m_sub(ch, "e", depth + 1, theme_colors);
                out.push(MathNode::Accent { chr, base });
            }
            "bar" => {
                let pos = child_m(ch, "barPr")
                    .and_then(|p| child_m(p, "pos"))
                    .and_then(|v| attr_m(v, "val"))
                    .map(|s| {
                        if s.eq_ignore_ascii_case("bot") {
                            BarPos::Bot
                        } else {
                            BarPos::Top
                        }
                    })
                    .unwrap_or(BarPos::Top);
                let base = parse_m_sub(ch, "e", depth + 1, theme_colors);
                out.push(MathNode::Bar { pos, base });
            }
            "limLow" => {
                let base = parse_m_sub(ch, "e", depth + 1, theme_colors);
                let lim = parse_m_sub(ch, "lim", depth + 1, theme_colors);
                out.push(MathNode::LimLow { base, lim });
            }
            "limUpp" => {
                let base = parse_m_sub(ch, "e", depth + 1, theme_colors);
                let lim = parse_m_sub(ch, "lim", depth + 1, theme_colors);
                out.push(MathNode::LimUpp { base, lim });
            }
            "func" => {
                let name = parse_m_sub(ch, "fName", depth + 1, theme_colors);
                let arg = parse_m_sub(ch, "e", depth + 1, theme_colors);
                out.push(MathNode::Func { name, arg });
            }
            "box" => {
                let base = parse_m_sub(ch, "e", depth + 1, theme_colors);
                out.push(MathNode::Box { base });
            }
            "borderBox" => {
                let pr = child_m(ch, "borderBoxPr");
                let flag = |nm: &str| {
                    pr.and_then(|p| child_m(p, nm))
                        .is_some_and(|n| m_onoff(Some(n), true))
                };
                let flags = BorderBoxFlags {
                    hide_top: flag("hideTop"),
                    hide_bot: flag("hideBot"),
                    hide_left: flag("hideLeft"),
                    hide_right: flag("hideRight"),
                    strike_h: flag("strikeH"),
                    strike_v: flag("strikeV"),
                    strike_bltr: flag("strikeBLTR"),
                    strike_tlbr: flag("strikeTLBR"),
                };
                let base = parse_m_sub(ch, "e", depth + 1, theme_colors);
                out.push(MathNode::BorderBox { flags, base });
            }
            "groupChr" => {
                let pr = child_m(ch, "groupChrPr");
                let chr = pr
                    .and_then(|p| child_m(p, "chr"))
                    .and_then(|c| attr_m(c, "val"))
                    .and_then(|s| s.chars().next())
                    .unwrap_or('\u{23DF}'); // bottom curly bracket
                let pos = pr
                    .and_then(|p| child_m(p, "pos"))
                    .and_then(|v| attr_m(v, "val"))
                    .map(|s| {
                        if s.eq_ignore_ascii_case("top") {
                            BarPos::Top
                        } else {
                            BarPos::Bot
                        }
                    })
                    .unwrap_or(BarPos::Bot);
                let vert_jc = pr
                    .and_then(|p| child_m(p, "vertJc"))
                    .and_then(|v| attr_m(v, "val"))
                    .map(|s| {
                        if s.eq_ignore_ascii_case("bot") {
                            BarPos::Bot
                        } else {
                            BarPos::Top
                        }
                    })
                    .unwrap_or(BarPos::Top);
                let base = parse_m_sub(ch, "e", depth + 1, theme_colors);
                out.push(MathNode::GroupChr {
                    chr,
                    pos,
                    vert_jc,
                    base,
                });
            }
            "phant" => {
                let pr = child_m(ch, "phantPr");
                let show = pr
                    .and_then(|p| child_m(p, "show"))
                    .map_or(true, |n| m_onoff(Some(n), true));
                let zero_wid = pr
                    .and_then(|p| child_m(p, "zeroWid"))
                    .is_some_and(|n| m_onoff(Some(n), true));
                let zero_asc = pr
                    .and_then(|p| child_m(p, "zeroAsc"))
                    .is_some_and(|n| m_onoff(Some(n), true));
                let zero_desc = pr
                    .and_then(|p| child_m(p, "zeroDesc"))
                    .is_some_and(|n| m_onoff(Some(n), true));
                let base = parse_m_sub(ch, "e", depth + 1, theme_colors);
                out.push(MathNode::Phantom {
                    base,
                    show,
                    zero_wid,
                    zero_asc,
                    zero_desc,
                });
            }
            "oMath" | "e" => {
                parse_omml_children(ch, out, depth + 1, theme_colors);
            }
            _ => {}
        }
    }
}

fn parse_m_sub(
    parent: Node,
    tag: &str,
    depth: usize,
    theme_colors: &HashMap<String, String>,
) -> Vec<MathNode> {
    let mut out = Vec::new();
    if let Some(sub) = child_m(parent, tag) {
        parse_omml_children(sub, &mut out, depth, theme_colors);
    }
    out
}

fn parse_math_run(r_el: Node, theme_colors: &HashMap<String, String>) -> Option<MathRun> {
    let mut text = String::new();
    for ch in r_el.children().filter(|c| c.is_element()) {
        if is_m(ch, "t") || is_w(ch, "t") {
            if let Some(t) = ch.text() {
                text.push_str(t);
            }
        }
    }
    if text.is_empty() {
        return None;
    }

    let m_rpr = child_m(r_el, "rPr");
    let normal_text = m_rpr
        .and_then(|p| child_m(p, "nor"))
        .is_some_and(|n| m_onoff(Some(n), true));
    let script = m_rpr
        .and_then(|p| child_m(p, "scr"))
        .and_then(|s| attr_m(s, "val"))
        .map(|v| match v.to_ascii_lowercase().as_str() {
            "sans-serif" => MathScript::SansSerif,
            "script" => MathScript::Script,
            "fraktur" => MathScript::Fraktur,
            "double-struck" => MathScript::DoubleStruck,
            "monospace" => MathScript::Monospace,
            _ => MathScript::Roman,
        })
        .unwrap_or(MathScript::Roman);
    let mut sty = m_rpr
        .and_then(|p| child_m(p, "sty"))
        .and_then(|s| attr_m(s, "val"))
        .map(|v| match v.to_ascii_lowercase().as_str() {
            "p" => MathSty::Plain,
            "b" => MathSty::Bold,
            "i" => MathSty::Italic,
            "bi" => MathSty::BoldItalic,
            _ => MathSty::Auto,
        })
        .unwrap_or(MathSty::Auto);

    let w_rpr = child_w(r_el, "rPr");
    let color = w_rpr
        .and_then(|p| child_w(p, "color"))
        .and_then(|c| crate::styles::resolve_color_node(c, theme_colors))
        .and_then(|hex| RgbColor::parse_hex(&hex));
    let size_pt = w_rpr
        .and_then(|p| child_w(p, "sz"))
        .and_then(|s| int_attr(Some(s), "val"))
        .filter(|&v| v > 0)
        .map(|v| (v as f64 / 2.0).clamp(4.0, 96.0));
    let (underline, double_underline, strike, double_strike) = parse_math_rpr_decorations(w_rpr);
    if sty == MathSty::Auto {
        if let Some(wp) = w_rpr {
            let b = child_w(wp, "b").is_some_and(|n| onoff(Some(n), true));
            let i_explicit = child_w(wp, "i").map(|n| onoff(Some(n), true));
            if b && i_explicit == Some(true) {
                sty = MathSty::BoldItalic;
            } else if b && i_explicit == Some(false) {
                sty = MathSty::Bold;
            } else if b {
                sty = if normal_text { MathSty::Bold } else { MathSty::BoldItalic };
            } else if i_explicit == Some(false) {
                sty = MathSty::Plain;
            }
        }
    }
    if normal_text && sty == MathSty::Auto {
        sty = MathSty::Plain;
    }

    Some(MathRun {
        text,
        normal_text,
        script,
        sty,
        color,
        size_pt,
        underline,
        double_underline,
        strike,
        double_strike,
    })
}

fn parse_math_rpr_decorations(w_rpr: Option<Node>) -> (bool, bool, bool, bool) {
    let Some(wp) = w_rpr else {
        return (false, false, false, false);
    };
    let u_val = child_w(wp, "u")
        .and_then(|u| attr_w(u, "val"))
        .map(|v| v.to_ascii_lowercase());
    let underline = u_val
        .as_deref()
        .is_some_and(|v| !matches!(v, "none" | "0" | "false"));
    let double_underline = underline && u_val.as_deref() == Some("double");
    let strike = child_w(wp, "strike").is_some_and(|s| onoff(Some(s), true));
    let double_strike = child_w(wp, "dstrike").is_some_and(|s| onoff(Some(s), true));
    (underline, double_underline, strike, double_strike)
}

fn parse_word_run_in_math(
    r_el: Node,
    theme_colors: &HashMap<String, String>,
) -> Option<MathRun> {
    let mut text = String::new();
    for ch in r_el.children().filter(|c| c.is_element()) {
        if is_w(ch, "t") {
            if let Some(t) = ch.text() {
                text.push_str(t);
            }
        }
    }
    if text.is_empty() {
        return None;
    }
    let w_rpr = child_w(r_el, "rPr");
    let color = w_rpr
        .and_then(|p| child_w(p, "color"))
        .and_then(|c| crate::styles::resolve_color_node(c, theme_colors))
        .and_then(|hex| RgbColor::parse_hex(&hex));
    let size_pt = w_rpr
        .and_then(|p| child_w(p, "sz"))
        .and_then(|s| int_attr(Some(s), "val"))
        .filter(|&v| v > 0)
        .map(|v| (v as f64 / 2.0).clamp(4.0, 96.0));
    let (underline, double_underline, strike, double_strike) = parse_math_rpr_decorations(w_rpr);
    Some(MathRun {
        text,
        normal_text: true,
        script: MathScript::Roman,
        sty: MathSty::Plain,
        color,
        size_pt,
        underline,
        double_underline,
        strike,
        double_strike,
    })
}

// ================================================================================================
// Part 2: OpenType MATH Constants & Typesetting Engine
// ================================================================================================

/// Resolved OpenType `MATH` table constants normalized in `em` units (`value / upem`).
#[derive(Debug, Clone, Copy)]
struct MathConstsEm {
    script_scale: f64,
    script_script_scale: f64,
    delim_sub_min_h: f64,
    display_op_min_h: f64,
    axis_height: f64,
    accent_base_h: f64,
    flattened_accent_base_h: f64,
    sub_shift_down: f64,
    sub_top_max: f64,
    sub_baseline_drop_min: f64,
    sup_shift_up: f64,
    sup_shift_up_cramped: f64,
    sup_bottom_min: f64,
    sup_baseline_drop_max: f64,
    sub_sup_gap_min: f64,
    sup_bottom_max_with_sub: f64,
    space_after_script: f64,
    upper_lim_gap_min: f64,
    upper_lim_rise_min: f64,
    lower_lim_gap_min: f64,
    lower_lim_drop_min: f64,
    stretch_stack_top_shift: f64,
    stretch_stack_bot_shift: f64,
    stack_top_shift: f64,
    stack_top_disp_shift: f64,
    stack_bot_shift: f64,
    stack_bot_disp_shift: f64,
    stack_gap_min: f64,
    stack_disp_gap_min: f64,
    frac_num_shift: f64,
    frac_num_disp_shift: f64,
    frac_den_shift: f64,
    frac_den_disp_shift: f64,
    frac_num_gap_min: f64,
    frac_num_disp_gap_min: f64,
    frac_rule_thick: f64,
    frac_den_gap_min: f64,
    frac_den_disp_gap_min: f64,
    skewed_frac_h_gap: f64,
    skewed_frac_v_gap: f64,
    overbar_v_gap: f64,
    overbar_rule_thick: f64,
    overbar_extra_asc: f64,
    underbar_v_gap: f64,
    underbar_rule_thick: f64,
    underbar_extra_desc: f64,
    rad_v_gap: f64,
    rad_disp_v_gap: f64,
    rad_rule_thick: f64,
    rad_extra_asc: f64,
    rad_kern_before_deg: f64,
    rad_kern_after_deg: f64,
    rad_deg_raise_pct: f64,
}

impl Default for MathConstsEm {
    /// Exact Cambria Math OpenType `MATH` table proportions (`upem = 2048`), used when
    /// substituting Cambria Math with an Open math face (`DejaVu Math TeX Gyre`, etc.).
    fn default() -> Self {
        Self {
            script_scale: 0.73,
            script_script_scale: 0.60,
            delim_sub_min_h: 3000.0 / 2048.0,
            display_op_min_h: 2500.0 / 2048.0,
            axis_height: 585.0 / 2048.0,
            accent_base_h: 976.0 / 2048.0,
            flattened_accent_base_h: 1250.0 / 2048.0,
            sub_shift_down: 418.0 / 2048.0,
            sub_top_max: 760.0 / 2048.0,
            sub_baseline_drop_min: 320.0 / 2048.0,
            sup_shift_up: 750.0 / 2048.0,
            sup_shift_up_cramped: 615.0 / 2048.0,
            sup_bottom_min: 239.0 / 2048.0,
            sup_baseline_drop_max: 460.0 / 2048.0,
            sub_sup_gap_min: 300.0 / 2048.0,
            sup_bottom_max_with_sub: 765.0 / 2048.0,
            space_after_script: 85.0 / 2048.0,
            upper_lim_gap_min: 133.0 / 2048.0,
            upper_lim_rise_min: 500.0 / 2048.0,
            lower_lim_gap_min: 133.0 / 2048.0,
            lower_lim_drop_min: 1240.0 / 2048.0,
            stretch_stack_top_shift: 1646.0 / 2048.0,
            stretch_stack_bot_shift: 1180.0 / 2048.0,
            stack_top_shift: 940.0 / 2048.0,
            stack_top_disp_shift: 1550.0 / 2048.0,
            stack_bot_shift: 770.0 / 2048.0,
            stack_bot_disp_shift: 1370.0 / 2048.0,
            stack_gap_min: 400.0 / 2048.0,
            stack_disp_gap_min: 660.0 / 2048.0,
            frac_num_shift: 1200.0 / 2048.0,
            frac_num_disp_shift: 1550.0 / 2048.0,
            frac_den_shift: 1030.0 / 2048.0,
            frac_den_disp_shift: 1370.0 / 2048.0,
            frac_num_gap_min: 133.0 / 2048.0,
            frac_num_disp_gap_min: 260.0 / 2048.0,
            frac_rule_thick: 133.0 / 2048.0,
            frac_den_gap_min: 133.0 / 2048.0,
            frac_den_disp_gap_min: 260.0 / 2048.0,
            skewed_frac_h_gap: 800.0 / 2048.0,
            skewed_frac_v_gap: 133.0 / 2048.0,
            overbar_v_gap: 345.0 / 2048.0,
            overbar_rule_thick: 133.0 / 2048.0,
            overbar_extra_asc: 133.0 / 2048.0,
            underbar_v_gap: 345.0 / 2048.0,
            underbar_rule_thick: 133.0 / 2048.0,
            underbar_extra_desc: 133.0 / 2048.0,
            rad_v_gap: 166.0 / 2048.0,
            rad_disp_v_gap: 345.0 / 2048.0,
            rad_rule_thick: 133.0 / 2048.0,
            rad_extra_asc: 133.0 / 2048.0,
            rad_kern_before_deg: 133.0 / 2048.0,
            rad_kern_after_deg: -640.0 / 2048.0,
            rad_deg_raise_pct: 0.65,
        }
    }
}

impl MathConstsEm {
    fn from_face(face: &Face<'_>) -> Self {
        let def = Self::default();
        let Some(c) = face.tables().math.and_then(|m| m.constants) else {
            return def;
        };
        let upem = f64::from(face.units_per_em().max(1));
        let u = |v: i16| f64::from(v) / upem;
        let uu = |v: u16| f64::from(v) / upem;
        let pos = |v: i16, fb: f64| {
            let x = u(v);
            if x > 0.0 { x } else { fb }
        };
        let s1 = c.script_percent_scale_down();
        let s2 = c.script_script_percent_scale_down();
        Self {
            script_scale: if (40..=95).contains(&s1) {
                f64::from(s1) / 100.0
            } else {
                def.script_scale
            },
            script_script_scale: if (30..=85).contains(&s2) {
                f64::from(s2) / 100.0
            } else {
                def.script_script_scale
            },
            delim_sub_min_h: uu(c.delimited_sub_formula_min_height()).max(1.0),
            display_op_min_h: uu(c.display_operator_min_height()).max(1.2),
            axis_height: pos(c.axis_height().value, def.axis_height),
            accent_base_h: pos(c.accent_base_height().value, def.accent_base_h),
            flattened_accent_base_h: pos(
                c.flattened_accent_base_height().value,
                def.flattened_accent_base_h,
            ),
            sub_shift_down: pos(c.subscript_shift_down().value, def.sub_shift_down),
            sub_top_max: pos(c.subscript_top_max().value, def.sub_top_max),
            sub_baseline_drop_min: u(c.subscript_baseline_drop_min().value).max(0.0),
            sup_shift_up: pos(c.superscript_shift_up().value, def.sup_shift_up),
            sup_shift_up_cramped: pos(
                c.superscript_shift_up_cramped().value,
                def.sup_shift_up_cramped,
            ),
            sup_bottom_min: u(c.superscript_bottom_min().value).max(0.0),
            sup_baseline_drop_max: u(c.superscript_baseline_drop_max().value).max(0.0),
            sub_sup_gap_min: pos(c.sub_superscript_gap_min().value, def.sub_sup_gap_min),
            sup_bottom_max_with_sub: pos(
                c.superscript_bottom_max_with_subscript().value,
                def.sup_bottom_max_with_sub,
            ),
            space_after_script: u(c.space_after_script().value).max(0.0),
            upper_lim_gap_min: pos(c.upper_limit_gap_min().value, def.upper_lim_gap_min),
            upper_lim_rise_min: pos(
                c.upper_limit_baseline_rise_min().value,
                def.upper_lim_rise_min,
            ),
            lower_lim_gap_min: pos(c.lower_limit_gap_min().value, def.lower_lim_gap_min),
            lower_lim_drop_min: pos(
                c.lower_limit_baseline_drop_min().value,
                def.lower_lim_drop_min,
            ),
            stretch_stack_top_shift: pos(
                c.stretch_stack_top_shift_up().value,
                def.stretch_stack_top_shift,
            ),
            stretch_stack_bot_shift: pos(
                c.stretch_stack_bottom_shift_down().value,
                def.stretch_stack_bot_shift,
            ),
            stack_top_shift: pos(c.stack_top_shift_up().value, def.stack_top_shift),
            stack_top_disp_shift: pos(
                c.stack_top_display_style_shift_up().value,
                def.stack_top_disp_shift,
            ),
            stack_bot_shift: pos(c.stack_bottom_shift_down().value, def.stack_bot_shift),
            stack_bot_disp_shift: pos(
                c.stack_bottom_display_style_shift_down().value,
                def.stack_bot_disp_shift,
            ),
            stack_gap_min: pos(c.stack_gap_min().value, def.stack_gap_min),
            stack_disp_gap_min: pos(c.stack_display_style_gap_min().value, def.stack_disp_gap_min),
            frac_num_shift: pos(c.fraction_numerator_shift_up().value, def.frac_num_shift),
            frac_num_disp_shift: pos(
                c.fraction_numerator_display_style_shift_up().value,
                def.frac_num_disp_shift,
            ),
            frac_den_shift: pos(
                c.fraction_denominator_shift_down().value,
                def.frac_den_shift,
            ),
            frac_den_disp_shift: pos(
                c.fraction_denominator_display_style_shift_down().value,
                def.frac_den_disp_shift,
            ),
            frac_num_gap_min: pos(
                c.fraction_numerator_gap_min().value,
                def.frac_num_gap_min,
            ),
            frac_num_disp_gap_min: pos(
                c.fraction_num_display_style_gap_min().value,
                def.frac_num_disp_gap_min,
            ),
            frac_rule_thick: pos(c.fraction_rule_thickness().value, def.frac_rule_thick),
            frac_den_gap_min: pos(
                c.fraction_denominator_gap_min().value,
                def.frac_den_gap_min,
            ),
            frac_den_disp_gap_min: pos(
                c.fraction_denom_display_style_gap_min().value,
                def.frac_den_disp_gap_min,
            ),
            skewed_frac_h_gap: pos(
                c.skewed_fraction_horizontal_gap().value,
                def.skewed_frac_h_gap,
            ),
            skewed_frac_v_gap: pos(
                c.skewed_fraction_vertical_gap().value,
                def.skewed_frac_v_gap,
            ),
            overbar_v_gap: pos(c.overbar_vertical_gap().value, def.overbar_v_gap),
            overbar_rule_thick: pos(c.overbar_rule_thickness().value, def.overbar_rule_thick),
            overbar_extra_asc: u(c.overbar_extra_ascender().value).max(0.0),
            underbar_v_gap: pos(c.underbar_vertical_gap().value, def.underbar_v_gap),
            underbar_rule_thick: pos(c.underbar_rule_thickness().value, def.underbar_rule_thick),
            underbar_extra_desc: u(c.underbar_extra_descender().value).max(0.0),
            rad_v_gap: pos(c.radical_vertical_gap().value, def.rad_v_gap),
            rad_disp_v_gap: pos(
                c.radical_display_style_vertical_gap().value,
                def.rad_disp_v_gap,
            ),
            rad_rule_thick: pos(c.radical_rule_thickness().value, def.rad_rule_thick),
            rad_extra_asc: u(c.radical_extra_ascender().value).max(0.0),
            rad_kern_before_deg: u(c.radical_kern_before_degree().value).max(0.0),
            rad_kern_after_deg: u(c.radical_kern_after_degree().value),
            rad_deg_raise_pct: {
                let p = c.radical_degree_bottom_raise_percent();
                if (20..=90).contains(&p) {
                    f64::from(p) / 100.0
                } else {
                    def.rad_deg_raise_pct
                }
            },
        }
    }
}

/// Active math typesetting style context propagated recursively down the OMML AST.
#[derive(Clone, Copy)]
struct StyleCtx {
    root_size_pt: f64,
    para_size_pt: f64,
    size_pt: f64,
    display: bool,
    in_display_frac: bool,
    cramped: bool,
    script_level: u8,
    color: RgbColor,
    force_plain: bool,
}

impl StyleCtx {
    fn to_script(&self, consts: &MathConstsEm, cramped: bool) -> Self {
        let next_lvl = (self.script_level + 1).min(2);
        let scale = if next_lvl == 1 {
            consts.script_scale
        } else {
            consts.script_script_scale
        };
        Self {
            root_size_pt: self.root_size_pt,
            para_size_pt: self.para_size_pt,
            size_pt: (self.root_size_pt * scale).max(4.0),
            display: false,
            in_display_frac: self.in_display_frac,
            cramped,
            script_level: next_lvl,
            color: self.color,
            force_plain: self.force_plain,
        }
    }

    fn to_script_script(&self, consts: &MathConstsEm) -> Self {
        Self {
            root_size_pt: self.root_size_pt,
            para_size_pt: self.para_size_pt,
            size_pt: (self.root_size_pt * consts.script_script_scale).max(4.0),
            display: false,
            in_display_frac: self.in_display_frac,
            cramped: true,
            script_level: 2,
            color: self.color,
            force_plain: self.force_plain,
        }
    }

    fn with_cramped(&self, cramped: bool) -> Self {
        Self {
            cramped,
            ..*self
        }
    }

    fn with_display(&self, display: bool) -> Self {
        Self {
            display,
            ..*self
        }
    }
}

/// Baseline-relative math layout box (`y = 0` is baseline, `ascent >= 0` above, `descent >= 0` below).
#[derive(Clone)]
struct MathBox {
    width: f64,
    ascent: f64,
    descent: f64,
    italic_corr: f64,
    top_accent_x: Option<f64>,
    left_math_gid: Option<(GlyphId, f64)>,
    right_math_gid: Option<(GlyphId, f64)>,
    prims: Vec<MathVectorPrim>,
}

impl MathBox {
    fn empty() -> Self {
        Self {
            width: 0.0,
            ascent: 0.0,
            descent: 0.0,
            italic_corr: 0.0,
            top_accent_x: None,
            left_math_gid: None,
            right_math_gid: None,
            prims: Vec::new(),
        }
    }

    fn height(&self) -> f64 {
        self.ascent + self.descent
    }

    fn push_shifted(&mut self, child: &MathBox, dx: f64, dy: f64) {
        if self.prims.is_empty() && self.left_math_gid.is_none() {
            self.left_math_gid = child.left_math_gid;
        }
        if !child.prims.is_empty() {
            self.right_math_gid = child.right_math_gid;
        }
        let dx32 = dx as f32;
        let dy32 = dy as f32;
        for p in &child.prims {
            self.prims.push(shift_prim(p, dx32, dy32));
        }
    }
}

fn is_simple_char_base(nodes: &[MathNode]) -> bool {
    nodes.iter().all(|n| match n {
        MathNode::Run(_) | MathNode::Accent { .. } => true,
        MathNode::Box { base } => is_simple_char_base(base),
        _ => false,
    })
}

fn shift_prim(p: &MathVectorPrim, dx: f32, dy: f32) -> MathVectorPrim {
    match p {
        MathVectorPrim::GlyphRun {
            x,
            y,
            font,
            size_pt,
            color,
            text,
            glyphs,
        } => MathVectorPrim::GlyphRun {
            x: *x + dx,
            y: *y + dy,
            font: font.clone(),
            size_pt: *size_pt,
            color: *color,
            text: text.clone(),
            glyphs: glyphs.clone(),
        },
        MathVectorPrim::Line {
            x1,
            y1,
            x2,
            y2,
            width_pt,
            color,
        } => MathVectorPrim::Line {
            x1: *x1 + dx,
            y1: *y1 + dy,
            x2: *x2 + dx,
            y2: *y2 + dy,
            width_pt: *width_pt,
            color: *color,
        },
        MathVectorPrim::Rect {
            x,
            y,
            w,
            h,
            fill,
            stroke,
        } => MathVectorPrim::Rect {
            x: *x + dx,
            y: *y + dy,
            w: *w,
            h: *h,
            fill: *fill,
            stroke: *stroke,
        },
        MathVectorPrim::Curve { ops, fill, stroke } => MathVectorPrim::Curve {
            ops: ops
                .iter()
                .map(|op| match *op {
                    MathCurveOp::Move(px, py) => MathCurveOp::Move(px + dx, py + dy),
                    MathCurveOp::Line(px, py) => MathCurveOp::Line(px + dx, py + dy),
                    MathCurveOp::Cubic(x1, y1, x2, y2, px, py) => {
                        MathCurveOp::Cubic(x1 + dx, y1 + dy, x2 + dx, y2 + dy, px + dx, py + dy)
                    }
                    MathCurveOp::Close => MathCurveOp::Close,
                })
                .collect(),
            fill: *fill,
            stroke: *stroke,
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MathAtomClass {
    Ord,
    Op,
    Bin,
    Rel,
    Open,
    Close,
    Punct,
}

fn classify_math_char(ch: char) -> MathAtomClass {
    match ch {
        '+' | '\u{2212}' | '-' | '\u{00B1}' | '\u{2213}' | '\u{00D7}' | '\u{00F7}' | '\u{00B7}'
        | '\u{22C5}' | '\u{2217}' | '\u{2227}' | '\u{2228}' | '\u{2229}' | '\u{222A}'
        | '\u{2295}' | '\u{2297}' | '\u{2218}' | '*' | '\u{2026}' | '\u{22EF}' => {
            MathAtomClass::Bin
        }
        '=' | '<' | '>' | '\u{2264}' | '\u{2265}' | '\u{2260}' | '\u{2248}' | '\u{2261}'
        | '\u{223C}' | '\u{2243}' | '\u{2245}' | '\u{221D}' | '\u{2208}' | '\u{2209}'
        | '\u{2282}' | '\u{2283}' | '\u{2286}' | '\u{2287}' | '\u{2192}' | '\u{2190}'
        | '\u{2194}' | '\u{21D2}' | '\u{21D0}' | '\u{21D4}' | '\u{21A6}' | ':' => {
            MathAtomClass::Rel
        }
        '(' | '[' | '{' | '\u{2308}' | '\u{230A}' | '\u{27E8}' | '\u{2016}' => MathAtomClass::Open,
        ')' | ']' | '}' | '\u{2309}' | '\u{230B}' | '\u{27E9}' => MathAtomClass::Close,
        ',' | ';' => MathAtomClass::Punct,
        '\u{2211}' | '\u{220F}' | '\u{222B}' | '\u{222C}' | '\u{222D}' | '\u{222E}' => {
            MathAtomClass::Op
        }
        _ => MathAtomClass::Ord,
    }
}

/// TeX / Word inter-atom spacing in `em` units (`1 mu = 1/18 em`).
fn math_pair_space_em(prev: MathAtomClass, next: MathAtomClass, script_level: u8) -> f64 {
    let thin = 3.0 / 18.0;
    let med = if script_level == 0 { 4.0 / 18.0 } else { 0.0 };
    let thick = if script_level == 0 { 5.0 / 18.0 } else { 0.0 };
    match (prev, next) {
        (MathAtomClass::Ord, MathAtomClass::Op) => thin,
        (MathAtomClass::Ord, MathAtomClass::Bin) => med,
        (MathAtomClass::Ord, MathAtomClass::Rel) => thick,
        (MathAtomClass::Op, MathAtomClass::Ord) => thin,
        (MathAtomClass::Op, MathAtomClass::Op) => thin,
        (MathAtomClass::Op, MathAtomClass::Rel) => thick,
        (MathAtomClass::Bin, MathAtomClass::Ord)
        | (MathAtomClass::Bin, MathAtomClass::Op)
        | (MathAtomClass::Bin, MathAtomClass::Open) => med,
        (MathAtomClass::Rel, MathAtomClass::Ord)
        | (MathAtomClass::Rel, MathAtomClass::Op)
        | (MathAtomClass::Rel, MathAtomClass::Open) => thick,
        (MathAtomClass::Close, MathAtomClass::Op) => thin,
        (MathAtomClass::Close, MathAtomClass::Bin) => med,
        (MathAtomClass::Close, MathAtomClass::Rel) => thick,
        (MathAtomClass::Punct, MathAtomClass::Ord)
        | (MathAtomClass::Punct, MathAtomClass::Op)
        | (MathAtomClass::Punct, MathAtomClass::Open)
        | (MathAtomClass::Punct, MathAtomClass::Rel) => {
            if script_level == 0 {
                thin
            } else {
                0.0
            }
        }
        _ => 0.0,
    }
}

struct MathTypesetter<'a> {
    pool: &'a mut FontPool,
    math_font_id: FontId,
    math_bytes: std::sync::Arc<Vec<u8>>,
    math_face_idx: u32,
    math_kfont: KrillaFont,
    upem: u16,
    consts: MathConstsEm,
    cambria_sub: bool,
    glyph_opt_scale: f64,
}

impl<'a> MathTypesetter<'a> {
    fn new(pool: &'a mut FontPool) -> Option<Self> {
        let math_font_id = pool.resolve_math_font()?;
        let lf = pool.get(math_font_id).clone();
        let face = Face::parse(&lf.bytes, lf.face_index).ok()?;
        let cambria_sub =
            oxdocx_metrics::is_cambria_math_substituted(Some("Cambria Math"), &lf.actual_family);
        let glyph_opt_scale = if lf.actual_family.eq_ignore_ascii_case("DejaVu Math TeX Gyre") {
            0.86
        } else {
            1.0
        };
        let consts = if cambria_sub {
            MathConstsEm::default()
        } else {
            MathConstsEm::from_face(&face)
        };
        Some(Self {
            pool,
            math_font_id,
            math_bytes: lf.bytes,
            math_face_idx: lf.face_index,
            math_kfont: lf.krilla_font,
            upem: lf.upem.max(1),
            consts,
            cambria_sub,
            glyph_opt_scale,
        })
    }

    fn face(&self) -> Option<Face<'_>> {
        Face::parse(&self.math_bytes, self.math_face_idx).ok()
    }

    fn u_pt(&self, design_units: f64, size_pt: f64) -> f64 {
        (design_units / f64::from(self.upem)) * size_pt
    }

    fn layout_sequence(&mut self, nodes: &[MathNode], ctx: StyleCtx, depth: usize) -> MathBox {
        if nodes.is_empty() || depth >= MAX_MATH_DEPTH {
            return MathBox::empty();
        }
        let mut out = MathBox::empty();
        let mut cur_x = 0.0_f64;
        let mut prev_cls: Option<MathAtomClass> = None;
        let mut prev_was_frac = false;

        for node in nodes {
            match node {
                MathNode::Run(run) => {
                    self.layout_run_into(run, ctx, &mut cur_x, &mut prev_cls, &mut out);
                    prev_was_frac = false;
                }
                _ => {
                    let next_cls = match node {
                        MathNode::Nary { .. } | MathNode::Func { .. } => MathAtomClass::Op,
                        MathNode::Delim { .. } => MathAtomClass::Ord,
                        _ => MathAtomClass::Ord,
                    };
                    if let Some(p) = prev_cls {
                        let mut sp = math_pair_space_em(p, next_cls, ctx.script_level);
                        if prev_was_frac
                            && matches!(node, MathNode::Delim { .. })
                            && ctx.script_level == 0
                            && sp < 3.0 / 18.0
                        {
                            sp = 3.0 / 18.0;
                        }
                        cur_x += sp * ctx.size_pt;
                    }
                    let child = self.layout_node(node, ctx, depth + 1);
                    out.push_shifted(&child, cur_x, 0.0);
                    cur_x += child.width;
                    out.ascent = out.ascent.max(child.ascent);
                    out.descent = out.descent.max(child.descent);
                    out.italic_corr = child.italic_corr;
                    out.top_accent_x = child.top_accent_x.map(|ax| cur_x - child.width + ax);
                    prev_cls = Some(match node {
                        MathNode::Delim { .. } => MathAtomClass::Close,
                        _ => MathAtomClass::Ord,
                    });
                    prev_was_frac = matches!(node, MathNode::Fraction { .. });
                }
            }
        }
        out.width = cur_x;
        out
    }

    fn layout_run_into(
        &mut self,
        run: &MathRun,
        ctx: StyleCtx,
        cur_x: &mut f64,
        prev_cls: &mut Option<MathAtomClass>,
        out: &mut MathBox,
    ) {
        let color = run.color.unwrap_or(ctx.color);
        let size_pt = match (run.size_pt, ctx.script_level) {
            (Some(s), 0) => s,
            (Some(s), 1) => (s * self.consts.script_scale).max(4.0),
            (Some(s), _) => (s * self.consts.script_script_scale).max(4.0),
            (None, _) => ctx.size_pt,
        };
        let eff_sty = if ctx.force_plain || run.normal_text {
            match run.sty {
                MathSty::Bold | MathSty::BoldItalic => MathSty::Bold,
                _ => MathSty::Plain,
            }
        } else {
            run.sty
        };

        // For `<m:nor/>` plain/Cyrillic runs, shape directly so kerning and fallback fonts stay exact.
        if run.normal_text && !run.text.chars().all(|c| c.is_ascii_punctuation()) {
            let cleaned_owned: String;
            let trimmed_space = if run
                .text
                .chars()
                .any(|c| matches!(c, '\u{200B}' | '\u{FEFF}' | '\u{2061}'..='\u{2064}'))
            {
                cleaned_owned = run
                    .text
                    .chars()
                    .filter(|c| !matches!(c, '\u{200B}' | '\u{FEFF}' | '\u{2061}'..='\u{2064}'))
                    .collect();
                cleaned_owned.as_str()
            } else {
                run.text.as_str()
            };
            if trimmed_space.is_empty() {
                return;
            }
            let b = matches!(eff_sty, MathSty::Bold | MathSty::BoldItalic);
            let it = matches!(eff_sty, MathSty::Italic | MathSty::BoldItalic);
            let box_run = self.shape_plain_text_box(trimmed_space, size_pt, b, it, color);
            if let Some(p) = *prev_cls {
                *cur_x += math_pair_space_em(p, MathAtomClass::Ord, ctx.script_level) * size_pt;
            }
            let run_start_x = *cur_x;
            out.push_shifted(&box_run, *cur_x, 0.0);
            *cur_x += box_run.width;
            push_math_run_decorations(out, run, run_start_x, *cur_x, size_pt, color);
            out.ascent = out.ascent.max(box_run.ascent);
            out.descent = out.descent.max(box_run.descent);
            out.italic_corr = 0.0;
            out.top_accent_x = Some(*cur_x - box_run.width * 0.5);
            *prev_cls = Some(MathAtomClass::Ord);
            return;
        }

        let chars: Vec<char> = run.text.chars().collect();
        // MS Word Equation Builder encodes explicit display-math quad separators (`\quad`/`\qquad`)
        // as plain (`<m:sty m:val="p"/>`) multi-space runs (`"  "`) outside `<m:nor/>`, where each
        // ASCII space advances a full 1em quad.
        if !run.normal_text
            && run.sty == MathSty::Plain
            && chars.len() >= 2
            && chars.iter().all(|&c| c == ' ')
        {
            *cur_x += size_pt * (chars.len() as f64);
            return;
        }
        let mut run_start_x: Option<f64> = None;
        for &raw_ch in &chars {
            if matches!(
                raw_ch,
                '\u{200B}' | '\u{FEFF}' | '\u{2061}'..='\u{2064}'
            ) {
                continue;
            }
            if raw_ch == ' ' || raw_ch == '\u{00A0}' {
                let sp_em = if self.cambria_sub {
                    0.2202
                } else {
                    self.face()
                        .and_then(|f| f.glyph_index(' ').and_then(|g| f.glyph_hor_advance(g)))
                        .map_or(0.2202, |adv| f64::from(adv) / f64::from(self.upem))
                };
                *cur_x += size_pt * sp_em;
                continue;
            }
            if raw_ch == '\u{200A}' {
                *cur_x += size_pt * (1.0 / 18.0);
                continue;
            }
            if raw_ch == '\u{2006}' || raw_ch == '\u{2009}' {
                *cur_x += size_pt * (3.0 / 18.0);
                continue;
            }
            if raw_ch == '\u{2005}' || raw_ch == '\u{205F}' {
                *cur_x += size_pt * (4.0 / 18.0);
                continue;
            }
            if raw_ch == '\u{2004}' {
                *cur_x += size_pt * (5.0 / 18.0);
                continue;
            }
            if raw_ch == '\u{2000}' || raw_ch == '\u{2002}' {
                *cur_x += size_pt * 0.5;
                continue;
            }
            if raw_ch == '\u{2001}' || raw_ch == '\u{2003}' {
                *cur_x += size_pt;
                continue;
            }

            let norm_ch = match raw_ch {
                '-' => '\u{2212}', // mathematical minus
                '\'' => '\u{2032}', // prime
                '*' => '\u{2217}', // mathematical asterisk operator
                // MS Word renders horizontal ellipsis (`…`) after a binary/relational operator
                // as a midline horizontal ellipsis (`⋯`) with standard binary spacing.
                '\u{2026}'
                    if matches!(
                        *prev_cls,
                        Some(MathAtomClass::Bin | MathAtomClass::Rel)
                    ) =>
                {
                    '\u{22EF}'
                }
                other => other,
            };
            let mut atom_cls = classify_math_char(norm_ch);
            // Treat leading `+` / `-` / `±` (at start or after Bin/Rel/Open/Punct/Op) as unary Ord.
            if atom_cls == MathAtomClass::Bin
                && matches!(norm_ch, '+' | '\u{2212}' | '\u{00B1}' | '\u{2213}')
                && matches!(
                    *prev_cls,
                    None | Some(
                        MathAtomClass::Bin
                            | MathAtomClass::Rel
                            | MathAtomClass::Open
                            | MathAtomClass::Punct
                            | MathAtomClass::Op
                    )
                )
            {
                atom_cls = MathAtomClass::Ord;
            }

            if let Some(p) = *prev_cls {
                *cur_x += math_pair_space_em(p, atom_cls, ctx.script_level) * size_pt;
            }

            let mapped_ch = map_math_alphanumeric(norm_ch, run.script, eff_sty);
            let gbox = self.make_char_box(mapped_ch, norm_ch, size_pt, eff_sty, color);
            if run_start_x.is_none() {
                run_start_x = Some(*cur_x);
            }
            out.push_shifted(&gbox, *cur_x, 0.0);
            let prev_x = *cur_x;
            *cur_x += gbox.width;
            out.ascent = out.ascent.max(gbox.ascent);
            out.descent = out.descent.max(gbox.descent);
            out.italic_corr = gbox.italic_corr;
            out.top_accent_x = gbox.top_accent_x.map(|ax| prev_x + ax);
            *prev_cls = Some(atom_cls);
        }
        if let Some(sx) = run_start_x {
            push_math_run_decorations(out, run, sx, *cur_x, size_pt, color);
        }
    }
}

fn push_math_run_decorations(
    out: &mut MathBox,
    run: &MathRun,
    x1: f64,
    x2: f64,
    size_pt: f64,
    color: RgbColor,
) {
    if x2 - x1 <= 0.1 {
        return;
    }
    let mut push_line = |y: f64, w: f64| {
        out.prims.push(MathVectorPrim::Line {
            x1: x1 as f32,
            y1: y as f32,
            x2: x2 as f32,
            y2: y as f32,
            width_pt: w as f32,
            color,
        });
    };
    if run.double_underline {
        let w = 0.5;
        push_line(0.9, w);
        push_line(2.3, w);
        out.descent = out.descent.max(2.6);
    } else if run.underline {
        let uy = size_pt * 0.11;
        let w = (size_pt * 0.06).clamp(0.4, 2.5);
        push_line(uy, w);
        out.descent = out.descent.max(uy + w * 0.5);
    }
    if run.double_strike {
        let w = 0.5;
        push_line(-size_pt * 0.22, w);
        push_line(-size_pt * 0.40, w);
    } else if run.strike {
        let sy = -size_pt * 0.28;
        let w = (size_pt * 0.055).clamp(0.4, 2.2);
        push_line(sy, w);
    }
}

impl<'a> MathTypesetter<'a> {
    fn make_char_box(
        &mut self,
        mapped_ch: char,
        fallback_ch: char,
        size_pt: f64,
        sty: MathSty,
        color: RgbColor,
    ) -> MathBox {
        if let Some(gb) = self.glyph_box_from_math_font(mapped_ch, size_pt, color) {
            return gb;
        }
        if mapped_ch != fallback_ch {
            if let Some(gb) = self.glyph_box_from_math_font(fallback_ch, size_pt, color) {
                return gb;
            }
        }
        // Fallback through FontPool (e.g. Cyrillic or special Unicode symbols absent from the math font).
        let bold = matches!(sty, MathSty::Bold | MathSty::BoldItalic);
        let italic = matches!(sty, MathSty::Italic | MathSty::BoldItalic);
        let mut s = String::new();
        s.push(fallback_ch);
        self.shape_plain_text_box(&s, size_pt, bold, italic, color)
    }

    fn glyph_box_from_math_font(&self, ch: char, size_pt: f64, color: RgbColor) -> Option<MathBox> {
        let face = self.face()?;
        let gid = face.glyph_index(ch).filter(|g| g.0 != 0)?;
        Some(self.glyph_id_box(&face, gid, ch, size_pt, color))
    }

    fn glyph_id_box(
        &self,
        face: &Face<'_>,
        gid: GlyphId,
        text_ch: char,
        size_pt: f64,
        color: RgbColor,
    ) -> MathBox {
        let raw_adv_u = face.glyph_hor_advance(gid).unwrap_or(self.upem / 2);
        let raw_adv_em = f64::from(raw_adv_u) / f64::from(self.upem);
        let is_base_glyph = face.glyph_index(text_ch) == Some(gid);
        let cm_hit = if self.cambria_sub && is_base_glyph {
            oxdocx_metrics::lookup_cambria_math_glyph_em(text_ch)
        } else {
            None
        };
        let eff_adv_em = cm_hit.map_or(raw_adv_em, |m| m.x_advance);
        let width = eff_adv_em * size_pt;
        let bbox = face.glyph_bounding_box(gid);
        let (ascent, descent) = if let Some(m) = cm_hit {
            (m.ascent.max(0.0) * size_pt, m.descent.max(0.0) * size_pt)
        } else {
            match bbox {
                Some(b) => (
                    self.u_pt(f64::from(b.y_max.max(0)), size_pt),
                    self.u_pt(f64::from((-b.y_min).max(0)), size_pt),
                ),
                None => (size_pt * 0.70, size_pt * 0.20),
            }
        };
        let math_tbl = face.tables().math;
        let italic_corr = if let Some(m) = cm_hit {
            m.italics_correction.max(0.0) * size_pt
        } else {
            math_tbl
                .and_then(|m| m.glyph_info)
                .and_then(|gi| gi.italic_corrections)
                .and_then(|ic| ic.get(gid))
                .map_or(0.0, |v| self.u_pt(f64::from(v.value), size_pt).max(0.0))
        };
        let top_accent_x = math_tbl
            .and_then(|m| m.glyph_info)
            .and_then(|gi| gi.top_accent_attachments)
            .and_then(|ta| ta.get(gid))
            .map(|v| self.u_pt(f64::from(v.value), size_pt) * (eff_adv_em / raw_adv_em.max(1e-4)))
            .or_else(|| Some(width * 0.5));

        let mut text = String::new();
        text.push(text_ch);
        let tlen = text.len();
        let draw_scale = if self.cambria_sub && is_base_glyph {
            self.glyph_opt_scale
        } else {
            1.0
        };
        let draw_sz = size_pt * draw_scale;
        let glyph_adv_em = (eff_adv_em / draw_scale) as f32;
        let glyph_x_off_em = if self.cambria_sub && (eff_adv_em - raw_adv_em * draw_scale).abs() > 0.02 {
            let visual_w_em = raw_adv_em * draw_scale;
            (((eff_adv_em - visual_w_em) * 0.5) / draw_scale) as f32
        } else {
            0.0
        };
        let prim = MathVectorPrim::GlyphRun {
            x: 0.0,
            y: 0.0,
            font: self.math_kfont.clone(),
            size_pt: draw_sz as f32,
            color,
            text,
            glyphs: vec![MathGlyph {
                glyph_id: u32::from(gid.0),
                text_range: 0..tlen,
                x_advance_em: glyph_adv_em,
                x_offset_em: glyph_x_off_em,
                y_offset_em: 0.0,
            }],
        };

        MathBox {
            width,
            ascent,
            descent,
            italic_corr,
            top_accent_x,
            left_math_gid: Some((gid, size_pt)),
            right_math_gid: Some((gid, size_pt)),
            prims: vec![prim],
        }
    }

    fn shape_plain_text_box(
        &mut self,
        text: &str,
        size_pt: f64,
        bold: bool,
        italic: bool,
        color: RgbColor,
    ) -> MathBox {
        if text.is_empty() {
            return MathBox::empty();
        }
        let mut out = MathBox::empty();
        let mut cur_x = 0.0_f64;

        for ch in text.chars() {
            if ch == ' ' || ch == '\u{00A0}' {
                cur_x += size_pt * 0.26;
                continue;
            }
            let fid = if let Some((rf, _, _)) =
                self.pool
                    .resolve_for_char("Cambria", None, None, bold, italic, ch)
            {
                rf.font_id
            } else {
                self.math_font_id
            };
            let lf = self.pool.get(fid).clone();
            if let Ok(face) = Face::parse(&lf.bytes, lf.face_index) {
                let mapped = lf.map_char_for_cmap(ch);
                if let Some(gid) = face.glyph_index(mapped).filter(|g| g.0 != 0) {
                    let upem = f64::from(lf.upem.max(1));
                    let adv_u = face.glyph_hor_advance(gid).unwrap_or(lf.upem / 2);
                    let adv_em = oxdocx_metrics::lookup_text_advance_em(
                        "Cambria",
                        &lf.actual_family,
                        bold,
                        italic,
                        ch,
                    )
                    .unwrap_or_else(|| f64::from(adv_u) / upem);
                    let w = adv_em * size_pt;
                    let (asc, desc) = match face.glyph_bounding_box(gid) {
                        Some(b) => (
                            (f64::from(b.y_max.max(0)) / upem) * size_pt,
                            (f64::from((-b.y_min).max(0)) / upem) * size_pt,
                        ),
                        None => (size_pt * 0.70, size_pt * 0.20),
                    };
                    let mut s = String::new();
                    s.push(ch);
                    let slen = s.len();
                    out.prims.push(MathVectorPrim::GlyphRun {
                        x: cur_x as f32,
                        y: 0.0,
                        font: lf.krilla_font.clone(),
                        size_pt: size_pt as f32,
                        color,
                        text: s,
                        glyphs: vec![MathGlyph {
                            glyph_id: u32::from(gid.0),
                            text_range: 0..slen,
                            x_advance_em: adv_em as f32,
                            x_offset_em: 0.0,
                            y_offset_em: 0.0,
                        }],
                    });
                    cur_x += w;
                    out.ascent = out.ascent.max(asc);
                    out.descent = out.descent.max(desc);
                }
            }
        }
        out.width = cur_x;
        out.top_accent_x = Some(cur_x * 0.5);
        out
    }

    fn layout_node(&mut self, node: &MathNode, ctx: StyleCtx, depth: usize) -> MathBox {
        if depth >= MAX_MATH_DEPTH {
            return MathBox::empty();
        }
        match node {
            MathNode::Run(r) => {
                let mut out = MathBox::empty();
                let mut x = 0.0;
                let mut pc = None;
                self.layout_run_into(r, ctx, &mut x, &mut pc, &mut out);
                out.width = x;
                out
            }
            MathNode::Fraction { kind, num, den } => self.layout_fraction(*kind, num, den, ctx, depth),
            MathNode::Radical { deg, base } => self.layout_radical(deg.as_deref(), base, ctx, depth),
            MathNode::Sub { base, sub } => {
                self.layout_scripts(base, Some(sub), None, None, ctx, depth)
            }
            MathNode::Sup {
                base,
                sup,
                ctrl_size_pt,
            } => self.layout_scripts(base, None, Some(sup), *ctrl_size_pt, ctx, depth),
            MathNode::SubSup {
                base,
                sub,
                sup,
                ctrl_size_pt,
            } => self.layout_scripts(base, Some(sub), Some(sup), *ctrl_size_pt, ctx, depth),
            MathNode::PreSubSup { sub, sup, base } => {
                self.layout_prescripts(sub, sup, base, ctx, depth)
            }
            MathNode::Nary {
                chr,
                lim_loc,
                grow,
                sub,
                sup,
                expr,
            } => self.layout_nary(
                *chr,
                *lim_loc,
                *grow,
                sub.as_deref(),
                sup.as_deref(),
                expr,
                ctx,
                depth,
            ),
            MathNode::Delim {
                beg,
                sep,
                end,
                grow,
                elements,
            } => self.layout_delim(*beg, *sep, *end, *grow, elements, ctx, depth),
            MathNode::Matrix { rows, col_aligns } => {
                self.layout_matrix(rows, col_aligns, ctx, depth)
            }
            MathNode::EqArr { rows } => self.layout_eq_arr(rows, ctx, depth),
            MathNode::Accent { chr, base } => self.layout_accent(*chr, base, ctx, depth),
            MathNode::Bar { pos, base } => self.layout_bar(*pos, base, ctx, depth),
            MathNode::LimLow { base, lim } => self.layout_limit(base, lim, false, ctx, depth),
            MathNode::LimUpp { base, lim } => self.layout_limit(base, lim, true, ctx, depth),
            MathNode::Func { name, arg } => self.layout_func(name, arg, ctx, depth),
            MathNode::Box { base } => self.layout_sequence(base, ctx, depth + 1),
            MathNode::BorderBox { flags, base } => {
                self.layout_border_box(*flags, base, ctx, depth)
            }
            MathNode::GroupChr {
                chr,
                pos,
                vert_jc,
                base,
            } => self.layout_group_chr(*chr, *pos, *vert_jc, base, ctx, depth),
            MathNode::Phantom {
                base,
                show,
                zero_wid,
                zero_asc,
                zero_desc,
            } => {
                let mut b = self.layout_sequence(base, ctx, depth + 1);
                if !*show {
                    b.prims.clear();
                }
                if *zero_wid {
                    b.width = 0.0;
                }
                if *zero_asc {
                    b.ascent = 0.0;
                }
                if *zero_desc {
                    b.descent = 0.0;
                }
                b
            }
        }
    }

    fn layout_fraction(
        &mut self,
        kind: FracKind,
        num_nodes: &[MathNode],
        den_nodes: &[MathNode],
        ctx: StyleCtx,
        depth: usize,
    ) -> MathBox {
        let sz = ctx.size_pt;
        let c = self.consts;
        match kind {
            FracKind::Linear => {
                let num = self.layout_sequence(num_nodes, ctx, depth + 1);
                let slash = self.make_char_box('/', '/', sz, MathSty::Plain, ctx.color);
                let den = self.layout_sequence(den_nodes, ctx, depth + 1);
                let mut out = MathBox::empty();
                out.push_shifted(&num, 0.0, 0.0);
                out.push_shifted(&slash, num.width, 0.0);
                out.push_shifted(&den, num.width + slash.width, 0.0);
                out.width = num.width + slash.width + den.width;
                out.ascent = num.ascent.max(slash.ascent).max(den.ascent);
                out.descent = num.descent.max(slash.descent).max(den.descent);
                return out;
            }
            FracKind::Skewed => {
                let sub_ctx = ctx.to_script(&c, false);
                let num = self.layout_sequence(num_nodes, sub_ctx, depth + 1);
                let den = self.layout_sequence(den_nodes, sub_ctx.with_cramped(true), depth + 1);
                let slash = self
                    .glyph_box_from_math_font('\u{2044}', sz, ctx.color)
                    .unwrap_or_else(|| self.make_char_box('/', '/', sz, MathSty::Plain, ctx.color));
                let h_gap = c.skewed_frac_h_gap * sz;
                let v_gap = c.skewed_frac_v_gap * sz;
                let axis = c.axis_height * sz;
                let num_up = (axis + v_gap * 0.5 + num.descent).max(sz * 0.25);
                let den_dn = (den.ascent + v_gap * 0.5 - axis).max(sz * 0.15);

                let slash_x = num.width + h_gap * 0.2 - slash.width * 0.25;
                let den_x = num.width + h_gap.max(slash.width * 0.5);
                let mut out = MathBox::empty();
                out.push_shifted(&num, 0.0, -num_up);
                out.push_shifted(&slash, slash_x.max(0.0), 0.0);
                out.push_shifted(&den, den_x, den_dn);
                out.width = den_x + den.width;
                out.ascent = (num_up + num.ascent).max(slash.ascent);
                out.descent = (den_dn + den.descent).max(slash.descent);
                return out;
            }
            FracKind::Bar | FracKind::NoBar => {}
        }

        let (num_ctx, den_ctx) = if ctx.display {
            let mut n = ctx.with_display(false);
            n.in_display_frac = true;
            let mut d = n.with_cramped(true);
            d.in_display_frac = true;
            (n, d)
        } else if ctx.in_display_frac && ctx.script_level == 0 {
            // In Word OMML display equations (`<m:oMathPara>`), nested fractions inside a display
            // fraction retain the base body font size while using compact non-display shifts.
            (ctx.with_cramped(ctx.cramped), ctx.with_cramped(true))
        } else {
            (
                ctx.to_script(&c, ctx.cramped),
                ctx.to_script(&c, true),
            )
        };
        let num = self.layout_sequence(num_nodes, num_ctx, depth + 1);
        let den = self.layout_sequence(den_nodes, den_ctx, depth + 1);
        let axis = c.axis_height * sz;
        let pad_x = sz * 0.025;
        let content_w = num.width.max(den.width);
        let total_w = content_w + 2.0 * pad_x;

        let mut out = MathBox::empty();
        if kind == FracKind::Bar {
            let rule_t = (c.frac_rule_thick * sz).max(0.4);
            let (base_num_shift, base_den_shift, num_gap_min, den_gap_min) = if ctx.display {
                (
                    c.frac_num_disp_shift * sz,
                    c.frac_den_disp_shift * sz,
                    c.frac_num_disp_gap_min * sz,
                    c.frac_den_disp_gap_min * sz,
                )
            } else {
                (
                    c.frac_num_shift * sz,
                    c.frac_den_shift * sz,
                    c.frac_num_gap_min * sz,
                    c.frac_den_gap_min * sz,
                )
            };
            let rule_top_up = axis + rule_t * 0.5;
            let rule_bot_up = axis - rule_t * 0.5;
            let num_up = base_num_shift.max(rule_top_up + num_gap_min + num.descent);
            let den_dn = base_den_shift.max((den.ascent + den_gap_min - rule_bot_up).max(0.0));

            let num_x = (total_w - num.width) * 0.5;
            let den_x = (total_w - den.width) * 0.5;
            out.push_shifted(&num, num_x, -num_up);
            out.push_shifted(&den, den_x, den_dn);
            out.prims.push(MathVectorPrim::Rect {
                x: (pad_x * 0.5) as f32,
                y: (-rule_top_up) as f32,
                w: (total_w - pad_x).max(1.0) as f32,
                h: rule_t as f32,
                fill: Some(ctx.color),
                stroke: None,
            });
            out.width = total_w;
            let (asc_k, desc_k) = if ctx.display {
                (0.79, 0.13)
            } else if sz >= 13.0 {
                (0.78, 0.12)
            } else {
                (0.76, 0.10)
            };
            out.ascent = (num_up + num.ascent.max(num_ctx.size_pt * asc_k)).max(rule_top_up);
            out.descent = (den_dn + den.descent.max(den_ctx.size_pt * desc_k)).max(-rule_bot_up);
        } else {
            let (base_top, base_bot, gap_min) = if ctx.display {
                (
                    c.stack_top_disp_shift * sz,
                    c.stack_bot_disp_shift * sz,
                    c.stack_disp_gap_min * sz,
                )
            } else {
                (c.stack_top_shift * sz, c.stack_bot_shift * sz, c.stack_gap_min * sz)
            };
            let mut top_up = base_top;
            let mut bot_dn = base_bot;
            let actual_gap = (top_up - num.descent) + (bot_dn - den.ascent);
            if actual_gap < gap_min {
                let extra = (gap_min - actual_gap) * 0.5;
                top_up += extra;
                bot_dn += extra;
            }
            out.push_shifted(&num, (total_w - num.width) * 0.5, -top_up);
            out.push_shifted(&den, (total_w - den.width) * 0.5, bot_dn);
            out.width = total_w;
            let (asc_k, desc_k) = if ctx.display {
                (0.79, 0.13)
            } else if sz >= 13.0 {
                (0.78, 0.12)
            } else {
                (0.76, 0.10)
            };
            out.ascent = top_up + num.ascent.max(num_ctx.size_pt * asc_k);
            out.descent = bot_dn + den.descent.max(den_ctx.size_pt * desc_k);
        }
        out
    }

    fn layout_radical(
        &mut self,
        deg_nodes: Option<&[MathNode]>,
        base_nodes: &[MathNode],
        ctx: StyleCtx,
        depth: usize,
    ) -> MathBox {
        let sz = ctx.size_pt;
        let c = self.consts;
        let base = self.layout_sequence(base_nodes, ctx.with_cramped(true), depth + 1);
        let gap = if ctx.display {
            c.rad_disp_v_gap * sz
        } else {
            c.rad_v_gap * sz
        };
        let rule_t = (c.rad_rule_thick * sz).max(0.4);
        let extra_asc = c.rad_extra_asc * sz;
        let base_ascent = base.ascent.max(sz * 0.55);
        let target_h = base_ascent + base.descent + gap + rule_t;

        // Avoid jumping to a much taller radical variant when the base glyph or an intermediate
        // variant already covers the radicand comfortably (matching Word / Cambria Math metrics).
        let rad_box = match self.glyph_box_from_math_font('\u{221A}', sz, ctx.color) {
            Some(bg) if bg.height() >= target_h * 0.78 => bg,
            _ => self.stretch_vertical_glyph('\u{221A}', target_h * 0.90, sz, ctx.color),
        };
        let rad_h = rad_box.height().max(target_h);
        // Align the top of the radical sign to the vinculum at `-bar_top_up`, allowing any
        // modest excess glyph height to extend downward rather than inflating the upper gap.
        let bar_top_up = base_ascent + gap + rule_t;
        let rad_y_shift = -bar_top_up + rad_box.ascent;
        let rad_bottom_dn = rad_y_shift + rad_box.descent;

        let mut out = MathBox::empty();
        let mut rad_x = 0.0_f64;

        if let Some(d_nodes) = deg_nodes {
            if !d_nodes.is_empty() {
                let deg = self.layout_sequence(d_nodes, ctx.to_script_script(&c), depth + 1);
                let kern_before = c.rad_kern_before_deg * sz;
                let kern_after = c.rad_kern_after_deg * sz;
                let deg_x = kern_before;
                rad_x = (deg_x + deg.width + kern_after).max(deg.width * 0.35);
                // Bottom of degree raised by `rad_deg_raise_pct * rad_h` above the bottom of the radical sign.
                let deg_bot_y = rad_bottom_dn - c.rad_deg_raise_pct * rad_h;
                let deg_base_y = deg_bot_y - deg.descent;
                out.push_shifted(&deg, deg_x, deg_base_y);
                out.ascent = out.ascent.max(-deg_base_y + deg.ascent);
                out.descent = out.descent.max(deg_base_y + deg.descent);
            }
        }

        out.push_shifted(&rad_box, rad_x, rad_y_shift);
        let base_x = rad_x + rad_box.width;
        out.push_shifted(&base, base_x, 0.0);

        let bar_overlap = rule_t * 0.5;
        let bar_trail = sz * 0.08;
        out.prims.push(MathVectorPrim::Rect {
            x: (base_x - bar_overlap) as f32,
            y: (-bar_top_up) as f32,
            w: (base.width + bar_overlap + bar_trail).max(1.0) as f32,
            h: rule_t as f32,
            fill: Some(ctx.color),
            stroke: None,
        });

        out.width = base_x + base.width + bar_trail;
        out.ascent = out.ascent.max(bar_top_up + extra_asc);
        out.descent = out.descent.max(base.descent).max(rad_bottom_dn);
        out
    }

    fn layout_scripts(
        &mut self,
        base_nodes: &[MathNode],
        sub_nodes: Option<&[MathNode]>,
        sup_nodes: Option<&[MathNode]>,
        ctrl_size_pt: Option<f64>,
        ctx: StyleCtx,
        depth: usize,
    ) -> MathBox {
        let sz = ctx.size_pt;
        let c = self.consts;
        let base = self.layout_sequence(base_nodes, ctx, depth + 1);
        let sub_ctx = ctx.to_script(&c, true);
        let sub_box = sub_nodes
            .filter(|n| !n.is_empty())
            .map(|n| self.layout_sequence(n, sub_ctx, depth + 1));
        let sup_ctx = ctx.to_script(&c, ctx.cramped);
        let sup_box = sup_nodes
            .filter(|n| !n.is_empty())
            .map(|n| self.layout_sequence(n, sup_ctx, depth + 1));

        // OpenType MATH / TeXbook Rule 18a: `SubscriptBaselineDropMin` and
        // `SuperscriptBaselineDropMax` apply to composite/tall boxes (delimiters,
        // fractions, radicals, large operators), not to ordinary single-glyph bases.
        // When a multi-node `<m:e>` ends with a plain character run (e.g. a fraction
        // followed by `=μ` accidentally grouped inside `<m:sSubSup>`), MS Word attaches
        // the script vertically to the trailing character rather than the preceding tall atom.
        let trailing_simple_run = base_nodes.len() > 1
            && matches!(base_nodes.last(), Some(MathNode::Run(r)) if !r.text.is_empty());
        let (anchor_ascent, anchor_descent, simple_base) = if trailing_simple_run {
            let tail = self.layout_node(base_nodes.last().unwrap(), ctx, depth + 1);
            let is_simple = tail.ascent <= sz * 0.90 && tail.descent <= sz * 0.35;
            (tail.ascent, tail.descent, is_simple)
        } else {
            let is_simple = is_simple_char_base(base_nodes)
                && base.ascent <= sz * 0.90
                && base.descent <= sz * 0.35;
            (base.ascent, base.descent, is_simple)
        };
        let mut sub_shift = sub_box.as_ref().map_or(0.0, |sb| {
            let base_drop = if simple_base {
                0.0
            } else {
                anchor_descent + c.sub_baseline_drop_min * sz
            };
            (c.sub_shift_down * sz)
                .max(base_drop)
                .max(sb.ascent - c.sub_top_max * sz)
        });
        let base_sup_shift = if ctx.cramped {
            c.sup_shift_up_cramped * sz
        } else {
            c.sup_shift_up * sz
        };
        let eff_ctrl_sz = ctrl_size_pt.unwrap_or(ctx.para_size_pt);
        // When an inline `<m:sSup>` omits `<m:ctrlPr>` while its `<m:e>` explicitly overrides
        // `<w:sz>` above the surrounding paragraph size (e.g. 12pt math runs inside an 8.5pt
        // Normal style), MS Word evaluates `SuperscriptBaselineDropMax` against the smaller
        // inherited control size, raising tall bases' superscripts and reserving their typographic
        // ascent box.
        let oversized_unctrl_base = !ctx.display
            && ctx.script_level == 0
            && sz > eff_ctrl_sz + 0.5
            && anchor_ascent > eff_ctrl_sz * 0.85;
        let mut sup_shift = sup_box.as_ref().map_or(0.0, |sp| {
            let eff_drop = if simple_base {
                c.sup_baseline_drop_max.max(0.30)
            } else if anchor_ascent > sz * 1.05 {
                c.sup_baseline_drop_max.max(0.45)
            } else {
                c.sup_baseline_drop_max
            };
            let mut sh = base_sup_shift
                .max(anchor_ascent - eff_drop * sz)
                .max(sp.descent + c.sup_bottom_min * sz);
            if oversized_unctrl_base {
                sh = sh.max(anchor_ascent - c.sup_baseline_drop_max.max(0.22) * eff_ctrl_sz);
            }
            sh
        });

        if let (Some(sb), Some(sp)) = (&sub_box, &sup_box) {
            let gap_min = c.sub_sup_gap_min * sz;
            let actual_gap = (sup_shift - sp.descent) - (sb.ascent - sub_shift);
            if actual_gap < gap_min {
                let deficit = gap_min - actual_gap;
                let max_sup_bot = c.sup_bottom_max_with_sub * sz;
                let can_raise = (max_sup_bot - (sup_shift - sp.descent)).max(0.0);
                let raise = deficit.min(can_raise);
                sup_shift += raise;
                sub_shift += deficit - raise;
            }
        }

        let mut out = MathBox::empty();
        out.push_shifted(&base, 0.0, 0.0);
        out.ascent = base.ascent;
        out.descent = base.descent;

        let combined_nested_script =
            ctx.script_level >= 1 && sub_box.is_some() && sup_box.is_some();
        let mut right_edge = base.width;
        if let Some(sb) = &sub_box {
            let sub_kern = self.math_sub_kern_pt(&base, sb, sub_shift).min(0.0);
            let sx = (base.width + sub_kern).max(0.0);
            out.push_shifted(sb, sx, sub_shift);
            right_edge = right_edge.max(sx + sb.width);
            let sub_descent = if combined_nested_script {
                sb.descent.max(sub_ctx.size_pt * 0.12)
            } else {
                sb.descent
            };
            out.ascent = out.ascent.max(sb.ascent - sub_shift);
            out.descent = out.descent.max(sub_shift + sub_descent);
        }
        if let Some(sp) = &sup_box {
            let sx = base.width + base.italic_corr;
            out.push_shifted(sp, sx, -sup_shift);
            right_edge = right_edge.max(sx + sp.width);
            let sup_ascent = if oversized_unctrl_base {
                sp.ascent.max(sup_ctx.size_pt * 0.76)
            } else if combined_nested_script {
                sp.ascent.max(sup_ctx.size_pt * 0.70)
            } else if ctx.in_display_frac && !ctx.cramped && ctx.script_level == 0 && sub_box.is_none() {
                sp.ascent.max(sup_ctx.size_pt * 0.85)
            } else {
                sp.ascent
            };
            out.ascent = out.ascent.max(sup_shift + sup_ascent);
            out.descent = out.descent.max(sp.descent - sup_shift);
        }

        if sub_box.is_some() || sup_box.is_some() {
            right_edge += c.space_after_script * sz;
        }
        out.width = right_edge;
        out
    }

    fn eval_math_kern_table(&self, kern: ttf_parser::math::Kern<'_>, h_fu: i32) -> i16 {
        let n = kern.count();
        for i in 0..n {
            if let Some(ch) = kern.height(i) {
                if h_fu < i32::from(ch.value) {
                    return kern.kern(i).map_or(0, |k| k.value);
                }
            }
        }
        kern.kern(n).map_or(0, |k| k.value)
    }

    /// Evaluates OpenType `MATH` cut-in kerning between the trailing base glyph's
    /// `bottom_right` corner and the leading subscript glyph's `top_left` corner.
    fn math_sub_kern_pt(&self, base: &MathBox, sb: &MathBox, sub_shift: f64) -> f64 {
        let last_base = base.right_math_gid;
        let first_sub = sb.left_math_gid;
        if last_base.is_none() && first_sub.is_none() {
            return 0.0;
        }
        let Some(face) = self.face() else {
            return 0.0;
        };
        let Some(kern_infos) = face
            .tables()
            .math
            .and_then(|m| m.glyph_info)
            .and_then(|gi| gi.kern_infos)
        else {
            return 0.0;
        };
        let eval_at = |y_pt: f64| -> f64 {
            let mut total = 0.0;
            if let Some((bg, bsz)) = last_base {
                if let Some(br) = kern_infos.get(bg).and_then(|ki| ki.bottom_right) {
                    let h_fu = (y_pt * f64::from(self.upem) / bsz.max(0.1)).round() as i32;
                    total += self.u_pt(f64::from(self.eval_math_kern_table(br, h_fu)), bsz);
                }
            }
            if let Some((sg, ssz)) = first_sub {
                if let Some(tl) = kern_infos.get(sg).and_then(|ki| ki.top_left) {
                    let h_fu =
                        ((y_pt + sub_shift) * f64::from(self.upem) / ssz.max(0.1)).round() as i32;
                    total += self.u_pt(f64::from(self.eval_math_kern_table(tl, h_fu)), ssz);
                }
            }
            total
        };
        let k1 = eval_at(sb.ascent - sub_shift);
        let k2 = eval_at(-base.descent);
        k1.max(k2)
    }

    fn layout_prescripts(
        &mut self,
        sub_nodes: &[MathNode],
        sup_nodes: &[MathNode],
        base_nodes: &[MathNode],
        ctx: StyleCtx,
        depth: usize,
    ) -> MathBox {
        let sz = ctx.size_pt;
        let c = self.consts;
        let base = self.layout_sequence(base_nodes, ctx, depth + 1);
        let sub_box = (!sub_nodes.is_empty())
            .then(|| self.layout_sequence(sub_nodes, ctx.to_script(&c, true), depth + 1));
        let sup_box = (!sup_nodes.is_empty())
            .then(|| self.layout_sequence(sup_nodes, ctx.to_script(&c, ctx.cramped), depth + 1));

        let pre_w = sub_box
            .as_ref()
            .map_or(0.0, |b| b.width)
            .max(sup_box.as_ref().map_or(0.0, |b| b.width));
        let sub_shift = sub_box.as_ref().map_or(0.0, |sb| {
            (c.sub_shift_down * sz)
                .max(base.descent + c.sub_baseline_drop_min * sz)
                .max(sb.ascent - c.sub_top_max * sz)
        });
        let sup_shift = sup_box.as_ref().map_or(0.0, |sp| {
            (c.sup_shift_up * sz)
                .max(base.ascent - c.sup_baseline_drop_max * sz)
                .max(sp.descent + c.sup_bottom_min * sz)
        });

        let mut out = MathBox::empty();
        let pad = c.space_after_script * sz;
        if let Some(sb) = &sub_box {
            out.push_shifted(sb, pre_w - sb.width, sub_shift);
            out.descent = out.descent.max(sub_shift + sb.descent);
        }
        if let Some(sp) = &sup_box {
            out.push_shifted(sp, pre_w - sp.width, -sup_shift);
            out.ascent = out.ascent.max(sup_shift + sp.ascent);
        }
        let base_x = if pre_w > 0.0 { pre_w + pad } else { 0.0 };
        out.push_shifted(&base, base_x, 0.0);
        out.width = base_x + base.width;
        out.ascent = out.ascent.max(base.ascent);
        out.descent = out.descent.max(base.descent);
        out.italic_corr = base.italic_corr;
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_nary(
        &mut self,
        chr: char,
        lim_loc: NaryLimLoc,
        grow: bool,
        sub_nodes: Option<&[MathNode]>,
        sup_nodes: Option<&[MathNode]>,
        expr_nodes: &[MathNode],
        ctx: StyleCtx,
        depth: usize,
    ) -> MathBox {
        let sz = ctx.size_pt;
        let c = self.consts;
        let expr = self.layout_sequence(expr_nodes, ctx, depth + 1);

        let is_integral = matches!(
            chr,
            '\u{222B}'..='\u{2233}' | '\u{2A0B}'..='\u{2A1C}'
        );
        // In MS Word OMML, inline equations and non-display subexpressions (such as inside
        // fractions) always lay out n-ary limits as `subSup` (side-positioned) even when
        // `<m:limLoc m:val="undOvr"/>` is written in the XML.
        let eff_lim_loc = if !ctx.display {
            NaryLimLoc::SubSup
        } else {
            match lim_loc {
                NaryLimLoc::UndOvr => NaryLimLoc::UndOvr,
                NaryLimLoc::SubSup => NaryLimLoc::SubSup,
                NaryLimLoc::Auto => {
                    if !is_integral {
                        NaryLimLoc::UndOvr
                    } else {
                        NaryLimLoc::SubSup
                    }
                }
            }
        };

        let mut op_box = if ctx.display || (grow && expr.ascent + expr.descent > sz * 1.55) {
            let target_op_h = if ctx.display {
                // In MS Word OMML, display sums/products select the first display variant (~1.5-1.6em)
                // rather than jumping straight to Cambria Math's 2.5em DisplayOperatorMinHeight integral tier,
                // growing to taller variants only when the operand itself is tall.
                let min_h = if is_integral {
                    (c.display_op_min_h.min(2.15) * sz).max(sz * 1.65)
                } else {
                    (c.display_op_min_h.min(1.60) * sz).max(sz * 1.45)
                };
                if grow {
                    let expr_factor = if is_integral { 0.92 } else { 0.58 };
                    min_h.max((expr.ascent + expr.descent) * expr_factor)
                } else {
                    min_h
                }
            } else {
                (expr.ascent + expr.descent).max(sz * 1.1)
            };
            self.stretch_vertical_glyph(chr, target_op_h, sz, ctx.color)
        } else {
            self.glyph_box_from_math_font(chr, sz, ctx.color)
                .unwrap_or_else(|| self.make_char_box(chr, chr, sz, MathSty::Plain, ctx.color))
        };
        // Center operator vertically around the math axis.
        let axis = c.axis_height * sz;
        let op_mid_up = (op_box.ascent - op_box.descent) * 0.5;
        let op_shift_up = axis - op_mid_up;
        if op_shift_up.abs() > 0.05 {
            let shifted_prims = op_box
                .prims
                .iter()
                .map(|p| shift_prim(p, 0.0, (-op_shift_up) as f32))
                .collect();
            op_box.prims = shifted_prims;
            op_box.ascent += op_shift_up;
            op_box.descent = (op_box.descent - op_shift_up).max(0.0);
        }

        let sub_ctx = ctx.to_script(&c, true);
        let sub_box = sub_nodes
            .filter(|n| !n.is_empty())
            .map(|n| self.layout_sequence(n, sub_ctx, depth + 1));
        let sup_ctx = ctx.to_script(&c, ctx.cramped);
        let sup_box = sup_nodes
            .filter(|n| !n.is_empty())
            .map(|n| self.layout_sequence(n, sup_ctx, depth + 1));

        let mut op_block = MathBox::empty();
        if eff_lim_loc == NaryLimLoc::UndOvr {
            let ic = op_box.italic_corr;
            let max_w = op_box
                .width
                .max(sub_box.as_ref().map_or(0.0, |b| b.width))
                .max(sup_box.as_ref().map_or(0.0, |b| b.width));
            let op_x = (max_w - op_box.width) * 0.5;
            op_block.push_shifted(&op_box, op_x, 0.0);
            op_block.ascent = op_box.ascent;
            op_block.descent = op_box.descent;

            if let Some(sp) = &sup_box {
                let rise = (c.upper_lim_rise_min * sz).max(c.upper_lim_gap_min * sz + sp.descent);
                let sp_up = op_box.ascent + rise;
                let sp_x = ((max_w - sp.width) * 0.5 + ic * 0.5).max(0.0);
                op_block.push_shifted(sp, sp_x, -sp_up);
                op_block.ascent = op_block.ascent.max(sp_up + sp.ascent);
            }
            if let Some(sb) = &sub_box {
                let drop = (c.lower_lim_drop_min * sz).max(c.lower_lim_gap_min * sz + sb.ascent);
                let sb_dn = op_box.descent + drop;
                let sb_x = ((max_w - sb.width) * 0.5 - ic * 0.5).max(0.0);
                op_block.push_shifted(sb, sb_x, sb_dn);
                op_block.descent = op_block.descent.max(sb_dn + sb.descent);
            }
            op_block.width = max_w;
        } else {
            let ic = op_box.italic_corr;
            op_block.push_shifted(&op_box, 0.0, 0.0);
            op_block.ascent = op_box.ascent;
            op_block.descent = op_box.descent;
            let mut right_edge = op_box.width;

            let inline_compact_op = !ctx.display && op_box.height() <= sz * 1.35;
            let inline_top_compact = inline_compact_op && ctx.script_level == 0;
            if let Some(sp) = &sup_box {
                let base_up = if inline_top_compact {
                    op_box.ascent - c.sup_baseline_drop_max.max(0.30) * sz
                } else if inline_compact_op {
                    0.0
                } else {
                    op_box.ascent - c.sup_baseline_drop_max * sz
                };
                let sp_up = base_up
                    .max(c.sup_shift_up * sz)
                    .max(sp.descent + c.sup_bottom_min * sz);
                let sp_x = op_box.width + ic * 0.5;
                op_block.push_shifted(sp, sp_x, -sp_up);
                right_edge = right_edge.max(sp_x + sp.width);
                let eff_sp_asc = if inline_top_compact {
                    sp.ascent.max(sup_ctx.size_pt * 0.72)
                } else {
                    sp.ascent
                };
                op_block.ascent = op_block.ascent.max(sp_up + eff_sp_asc);
            }
            if let Some(sb) = &sub_box {
                let base_dn = if inline_top_compact {
                    op_box.descent
                } else if inline_compact_op {
                    0.0
                } else {
                    op_box.descent + c.sub_baseline_drop_min * sz
                };
                let sb_dn = base_dn
                    .max(c.sub_shift_down * sz)
                    .max(sb.ascent - c.sub_top_max * sz);
                let sb_x = (op_box.width - ic * 0.45).max(op_box.width * 0.72);
                op_block.push_shifted(sb, sb_x, sb_dn);
                right_edge = right_edge.max(sb_x + sb.width);
                let eff_sb_desc = if inline_top_compact {
                    sb.descent.max(sub_ctx.size_pt * 0.20)
                } else {
                    sb.descent
                };
                op_block.descent = op_block.descent.max(sb_dn + eff_sb_desc);
            }
            op_block.width = right_edge;
        }

        let thin_gap = if expr.width > 0.0 {
            sz * (3.0 / 18.0)
        } else {
            0.0
        };
        let mut out = MathBox::empty();
        out.push_shifted(&op_block, 0.0, 0.0);
        out.push_shifted(&expr, op_block.width + thin_gap, 0.0);
        out.width = op_block.width + thin_gap + expr.width;
        out.ascent = op_block.ascent.max(expr.ascent);
        out.descent = op_block.descent.max(expr.descent);
        out.italic_corr = expr.italic_corr;
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_delim(
        &mut self,
        beg: Option<char>,
        sep: Option<char>,
        end: Option<char>,
        grow: bool,
        elements: &[Vec<MathNode>],
        ctx: StyleCtx,
        depth: usize,
    ) -> MathBox {
        let sz = ctx.size_pt;
        let c = self.consts;
        let axis = c.axis_height * sz;

        let el_boxes: Vec<MathBox> = elements
            .iter()
            .map(|el| self.layout_sequence(el, ctx, depth + 1))
            .collect();

        let mut max_above_axis = sz * 0.42;
        let mut max_below_axis = sz * 0.42;
        for b in &el_boxes {
            max_above_axis = max_above_axis.max(b.ascent - axis);
            max_below_axis = max_below_axis.max(b.descent + axis);
        }
        let half_h = max_above_axis.max(max_below_axis);
        let target_h = 2.0 * half_h;
        let should_stretch = grow && target_h > (c.delim_sub_min_h * sz).max(sz * 1.25);

        let make_delim = |ts: &mut Self, ch: char| -> MathBox {
            if should_stretch {
                let mut d = ts.stretch_vertical_glyph(ch, target_h, sz, ctx.color);
                let d_mid = (d.ascent - d.descent) * 0.5;
                let shift_up = axis - d_mid;
                if shift_up.abs() > 0.05 {
                    d.prims = d
                        .prims
                        .iter()
                        .map(|p| shift_prim(p, 0.0, (-shift_up) as f32))
                        .collect();
                    d.ascent += shift_up;
                    d.descent = (d.descent - shift_up).max(0.0);
                }
                d
            } else {
                ts.make_char_box(ch, ch, sz, MathSty::Plain, ctx.color)
            }
        };

        let mut out = MathBox::empty();
        let mut cur_x = 0.0_f64;

        if let Some(bc) = beg {
            let db = make_delim(self, bc);
            out.push_shifted(&db, cur_x, 0.0);
            cur_x += db.width;
            out.ascent = out.ascent.max(db.ascent);
            out.descent = out.descent.max(db.descent);
        }

        for (idx, eb) in el_boxes.iter().enumerate() {
            if idx > 0 {
                if let Some(sc) = sep {
                    let gap = sz * 0.12;
                    cur_x += gap;
                    let sb = make_delim(self, sc);
                    out.push_shifted(&sb, cur_x, 0.0);
                    cur_x += sb.width + gap;
                    out.ascent = out.ascent.max(sb.ascent);
                    out.descent = out.descent.max(sb.descent);
                }
            }
            out.push_shifted(eb, cur_x, 0.0);
            cur_x += eb.width;
            out.ascent = out.ascent.max(eb.ascent);
            out.descent = out.descent.max(eb.descent);
        }

        if let Some(ec) = end {
            let db = make_delim(self, ec);
            out.push_shifted(&db, cur_x, 0.0);
            cur_x += db.width;
            out.ascent = out.ascent.max(db.ascent);
            out.descent = out.descent.max(db.descent);
        }

        out.width = cur_x;
        out
    }

    fn layout_matrix(
        &mut self,
        rows: &[Vec<Vec<MathNode>>],
        col_aligns: &[ParaAlign],
        ctx: StyleCtx,
        depth: usize,
    ) -> MathBox {
        if rows.is_empty() {
            return MathBox::empty();
        }
        let sz = ctx.size_pt;
        let axis = self.consts.axis_height * sz;
        let cell_ctx = ctx.with_display(false);

        let n_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
        if n_cols == 0 {
            return MathBox::empty();
        }
        let mut grid: Vec<Vec<MathBox>> = Vec::with_capacity(rows.len());
        let mut col_w = vec![0.0_f64; n_cols];
        let mut row_asc = vec![sz * 0.68; rows.len()];
        let mut row_desc = vec![sz * 0.20; rows.len()];

        for (r_idx, row) in rows.iter().enumerate() {
            let mut r_boxes = Vec::with_capacity(n_cols);
            for c_idx in 0..n_cols {
                let b = row
                    .get(c_idx)
                    .map_or_else(MathBox::empty, |cell| self.layout_sequence(cell, cell_ctx, depth + 1));
                col_w[c_idx] = col_w[c_idx].max(b.width);
                row_asc[r_idx] = row_asc[r_idx].max(b.ascent);
                row_desc[r_idx] = row_desc[r_idx].max(b.descent);
                r_boxes.push(b);
            }
            grid.push(r_boxes);
        }

        let col_gap = if n_cols >= 4 { sz * 0.65 } else { sz * 0.85 };
        let row_gap = if rows.len() >= 4 { sz * 0.14 } else { sz * 0.22 };
        let total_w: f64 = col_w.iter().sum::<f64>() + col_gap * (n_cols.saturating_sub(1) as f64);
        let total_h: f64 = (0..rows.len())
            .map(|r| row_asc[r] + row_desc[r])
            .sum::<f64>()
            + row_gap * (rows.len().saturating_sub(1) as f64);

        // Center the entire matrix vertically around `-axis`.
        let top_y = -axis - total_h * 0.5;
        let mut out = MathBox::empty();
        let mut cur_y = top_y;
        for (r_idx, r_boxes) in grid.iter().enumerate() {
            let baseline_y = cur_y + row_asc[r_idx];
            let mut cur_x = 0.0_f64;
            for (c_idx, cell) in r_boxes.iter().enumerate() {
                let align = col_aligns.get(c_idx).copied().unwrap_or(ParaAlign::Center);
                let dx = match align {
                    ParaAlign::Left => 0.0,
                    ParaAlign::Right => (col_w[c_idx] - cell.width).max(0.0),
                    _ => (col_w[c_idx] - cell.width) * 0.5,
                };
                out.push_shifted(cell, cur_x + dx, baseline_y);
                cur_x += col_w[c_idx] + col_gap;
            }
            cur_y += row_asc[r_idx] + row_desc[r_idx] + row_gap;
        }

        out.width = total_w;
        out.ascent = (-top_y).max(0.0);
        out.descent = (top_y + total_h).max(0.0);
        out
    }

    fn layout_eq_arr(&mut self, rows: &[Vec<MathNode>], ctx: StyleCtx, depth: usize) -> MathBox {
        if rows.is_empty() {
            return MathBox::empty();
        }
        let sz = ctx.size_pt;
        let axis = self.consts.axis_height * sz;
        let row_ctx = ctx.with_display(false);
        let row_gap = sz * 0.25;

        // Split every equation row on all alignment ampersands (`&`) per ECMA-376 §22.1.2.34:
        // even columns align right (before `&`), odd columns align left (after `&`).
        let mut grid: Vec<Vec<MathBox>> = Vec::with_capacity(rows.len());
        let mut max_cols = 1usize;
        let mut has_any_amp = false;
        for r in rows {
            let parts = split_nodes_at_all_alignment_amps(r);
            if parts.len() > 1 {
                has_any_amp = true;
            }
            max_cols = max_cols.max(parts.len());
            let boxes: Vec<MathBox> = parts
                .iter()
                .map(|p| self.layout_sequence(p, row_ctx, depth + 1))
                .collect();
            grid.push(boxes);
        }

        let mut col_w = vec![0.0_f64; max_cols];
        for r_boxes in &grid {
            for (c_idx, b) in r_boxes.iter().enumerate() {
                col_w[c_idx] = col_w[c_idx].max(b.width);
            }
        }
        let pair_gap = sz * 0.60;
        let col_gap_after = |c_idx: usize| -> f64 {
            if c_idx + 1 >= max_cols {
                0.0
            } else if c_idx % 2 == 1 {
                pair_gap
            } else {
                0.0
            }
        };
        let total_w: f64 = col_w
            .iter()
            .enumerate()
            .map(|(i, &w)| w + col_gap_after(i))
            .sum();

        let row_metrics: Vec<(f64, f64)> = grid
            .iter()
            .map(|r_boxes| {
                let mut asc = sz * 0.78;
                let mut desc = sz * 0.25;
                for b in r_boxes {
                    asc = asc.max(b.ascent);
                    desc = desc.max(b.descent);
                }
                (asc, desc)
            })
            .collect();
        let total_h: f64 = row_metrics.iter().map(|(a, d)| a + d).sum::<f64>()
            + row_gap * (rows.len().saturating_sub(1) as f64);

        let top_y = -axis - total_h * 0.5;
        let mut out = MathBox::empty();
        let mut cur_y = top_y;
        for (r_boxes, &(asc, desc)) in grid.iter().zip(&row_metrics) {
            let base_y = cur_y + asc;
            let mut cur_x = 0.0_f64;
            for (c_idx, b) in r_boxes.iter().enumerate() {
                let dx = if has_any_amp && c_idx % 2 == 0 {
                    (col_w[c_idx] - b.width).max(0.0)
                } else {
                    0.0
                };
                out.push_shifted(b, cur_x + dx, base_y);
                cur_x += col_w[c_idx] + col_gap_after(c_idx);
            }
            cur_y += asc + desc + row_gap;
        }
        out.width = total_w;
        out.ascent = (-top_y).max(0.0);
        out.descent = (top_y + total_h).max(0.0);
        out
    }

    fn layout_accent(
        &mut self,
        chr: char,
        base_nodes: &[MathNode],
        ctx: StyleCtx,
        depth: usize,
    ) -> MathBox {
        let sz = ctx.size_pt;
        let c = self.consts;
        let base = self.layout_sequence(base_nodes, ctx.with_cramped(true), depth + 1);
        let attach_x = base.top_accent_x.unwrap_or(base.width * 0.5);
        let base_top_up = base.ascent.max(c.accent_base_h * sz);

        // Overline/macron accents (`̄`, `̅`) render sharpest as an exact OpenType overbar rule.
        if matches!(chr, '\u{0304}' | '\u{0305}' | '\u{00AF}') {
            return self.wrap_bar_box(base, BarPos::Top, ctx);
        }

        // Vector arrow accents (`⃗`, `→`) over wide expressions or as crisp arrows.
        if matches!(chr, '\u{20D7}' | '\u{2192}') {
            let gap = (c.overbar_v_gap * sz * 0.7).max(sz * 0.08);
            let arrow_w = base.width.max(sz * 0.45);
            let arrow_y = -(base_top_up + gap + sz * 0.10);
            let mut out = MathBox::empty();
            out.push_shifted(&base, 0.0, 0.0);
            let x0 = (base.width - arrow_w) * 0.5;
            let x1 = x0 + arrow_w;
            let thick = (c.overbar_rule_thick * sz).max(0.45);
            let head = (sz * 0.18).min(arrow_w * 0.35);
            out.prims.push(MathVectorPrim::Line {
                x1: x0 as f32,
                y1: arrow_y as f32,
                x2: x1 as f32,
                y2: arrow_y as f32,
                width_pt: thick as f32,
                color: ctx.color,
            });
            out.prims.push(MathVectorPrim::Curve {
                ops: vec![
                    MathCurveOp::Move((x1 - head) as f32, (arrow_y - head * 0.65) as f32),
                    MathCurveOp::Line(x1 as f32, arrow_y as f32),
                    MathCurveOp::Line((x1 - head) as f32, (arrow_y + head * 0.65) as f32),
                ],
                fill: None,
                stroke: Some((thick as f32, ctx.color)),
            });
            out.width = base.width.max(arrow_w);
            out.ascent = (-arrow_y + head * 0.7).max(base.ascent);
            out.descent = base.descent;
            out.italic_corr = base.italic_corr;
            return out;
        }

        // Normalize spacing accent codepoints (`^`, `~`, etc.) to their OpenType MATH
        // combining accent glyphs for narrow bases so native math faces (e.g. Cambria Math)
        // use the compact mathematical accent rather than a tall text punctuation glyph,
        // while keeping spacing forms for wide horizontal-variant stretching.
        let combining_ch = match chr {
            '^' => '\u{0302}',
            '~' => '\u{0303}',
            '\u{02D9}' => '\u{0307}',
            '\u{00A8}' => '\u{0308}',
            '\u{02C7}' => '\u{030C}',
            '\u{02D8}' => '\u{0306}',
            '\u{00B4}' => '\u{0301}',
            '`' => '\u{0300}',
            other => other,
        };
        let spacing_ch = match combining_ch {
            '\u{0302}' => '^',
            '\u{0303}' => '~',
            '\u{0307}' => '\u{02D9}',
            '\u{0308}' => '\u{00A8}',
            '\u{030C}' => '\u{02C7}',
            '\u{0306}' => '\u{02D8}',
            '\u{0301}' => '\u{00B4}',
            '\u{0300}' => '`',
            other => other,
        };
        let acc_glyph_ch =
            if base.width > sz * 0.75 && matches!(combining_ch, '\u{0302}' | '\u{0303}') {
                spacing_ch
            } else {
                combining_ch
            };

        let mut out = MathBox::empty();
        out.push_shifted(&base, 0.0, 0.0);
        out.width = base.width;
        out.ascent = base.ascent;
        out.descent = base.descent;
        out.italic_corr = base.italic_corr;

        if let Some(face) = self.face() {
            let gid = face
                .glyph_index(acc_glyph_ch)
                .filter(|g| g.0 != 0)
                .or_else(|| face.glyph_index(spacing_ch).filter(|g| g.0 != 0));
            if let Some(base_gid) = gid {
                let chosen_gid = if base.width > sz * 0.75 {
                    pick_horizontal_variant(&face, base_gid, base.width, sz, self.upem)
                        .unwrap_or(base_gid)
                } else {
                    base_gid
                };
                if let Some(bb) = face.glyph_bounding_box(chosen_gid) {
                    let x_mid = self.u_pt(f64::from(bb.x_min) + f64::from(bb.x_max), sz) * 0.5;
                    let y_min_up = self.u_pt(f64::from(bb.y_min), sz);
                    let y_max_up = self.u_pt(f64::from(bb.y_max), sz);
                    let gap = if base.ascent > c.flattened_accent_base_h * sz {
                        sz * 0.04
                    } else {
                        sz * 0.06
                    };
                    let target_bottom_up = base_top_up + gap;
                    let shift_up = target_bottom_up - y_min_up;
                    let draw_x = attach_x - x_mid;
                    let adv_u = face.glyph_hor_advance(chosen_gid).unwrap_or(0);
                    let mut s = String::new();
                    s.push(acc_glyph_ch);
                    let slen = s.len();
                    out.prims.push(MathVectorPrim::GlyphRun {
                        x: draw_x as f32,
                        y: (-shift_up) as f32,
                        font: self.math_kfont.clone(),
                        size_pt: sz as f32,
                        color: ctx.color,
                        text: s,
                        glyphs: vec![MathGlyph {
                            glyph_id: u32::from(chosen_gid.0),
                            text_range: 0..slen,
                            x_advance_em: (f64::from(adv_u) / f64::from(self.upem)) as f32,
                            x_offset_em: 0.0,
                            y_offset_em: 0.0,
                        }],
                    });
                    out.ascent = out.ascent.max(shift_up + y_max_up);
                }
            }
        }
        out
    }

    fn layout_bar(
        &mut self,
        pos: BarPos,
        base_nodes: &[MathNode],
        ctx: StyleCtx,
        depth: usize,
    ) -> MathBox {
        let base = self.layout_sequence(
            base_nodes,
            ctx.with_cramped(pos == BarPos::Top || ctx.cramped),
            depth + 1,
        );
        self.wrap_bar_box(base, pos, ctx)
    }

    fn wrap_bar_box(&self, base: MathBox, pos: BarPos, ctx: StyleCtx) -> MathBox {
        let sz = ctx.size_pt;
        let c = self.consts;
        let mut out = MathBox::empty();
        out.push_shifted(&base, 0.0, 0.0);
        out.width = base.width;
        out.ascent = base.ascent;
        out.descent = base.descent;
        out.italic_corr = base.italic_corr;

        match pos {
            BarPos::Top => {
                let gap = c.overbar_v_gap * sz;
                let thick = (c.overbar_rule_thick * sz).max(0.4);
                let extra = c.overbar_extra_asc * sz;
                let bar_top_up = base.ascent + gap + thick;
                out.prims.push(MathVectorPrim::Rect {
                    x: 0.0,
                    y: (-bar_top_up) as f32,
                    w: base.width.max(1.0) as f32,
                    h: thick as f32,
                    fill: Some(ctx.color),
                    stroke: None,
                });
                out.ascent = bar_top_up + extra;
            }
            BarPos::Bot => {
                let gap = c.underbar_v_gap * sz;
                let thick = (c.underbar_rule_thick * sz).max(0.4);
                let extra = c.underbar_extra_desc * sz;
                let bar_top_dn = base.descent + gap;
                out.prims.push(MathVectorPrim::Rect {
                    x: 0.0,
                    y: bar_top_dn as f32,
                    w: base.width.max(1.0) as f32,
                    h: thick as f32,
                    fill: Some(ctx.color),
                    stroke: None,
                });
                out.descent = bar_top_dn + thick + extra;
            }
        }
        out
    }

    fn layout_limit(
        &mut self,
        base_nodes: &[MathNode],
        lim_nodes: &[MathNode],
        is_upper: bool,
        ctx: StyleCtx,
        depth: usize,
    ) -> MathBox {
        let sz = ctx.size_pt;
        let c = self.consts;
        let base = self.layout_sequence(base_nodes, ctx, depth + 1);
        let mut lim_ctx = ctx.to_script(&c, !is_upper);
        lim_ctx.force_plain = false;
        let lim = self.layout_sequence(lim_nodes, lim_ctx, depth + 1);

        let max_w = base.width.max(lim.width);
        let mut out = MathBox::empty();
        out.push_shifted(&base, (max_w - base.width) * 0.5, 0.0);
        out.ascent = base.ascent;
        out.descent = base.descent;

        let is_bot_group_chr = matches!(
            base_nodes,
            [MathNode::GroupChr {
                pos: BarPos::Bot,
                ..
            }]
        );
        let is_top_group_chr = matches!(
            base_nodes,
            [MathNode::GroupChr {
                pos: BarPos::Top,
                ..
            }]
        );
        let (asc_k, desc_k) = if ctx.display { (0.88, 0.22) } else { (0.76, 0.14) };
        if is_upper {
            let mut lim_up = (c.upper_lim_rise_min * sz)
                .max(base.ascent + c.upper_lim_gap_min * sz + lim.descent);
            if is_top_group_chr {
                lim_up = lim_up.max(base.ascent + c.stretch_stack_top_shift * sz);
            }
            out.push_shifted(&lim, (max_w - lim.width) * 0.5, -lim_up);
            out.ascent = out.ascent.max(lim_up + lim.ascent.max(lim_ctx.size_pt * asc_k));
        } else {
            let mut lim_dn = (c.lower_lim_drop_min * sz)
                .max(base.descent + c.lower_lim_gap_min * sz + lim.ascent);
            if is_bot_group_chr {
                lim_dn = lim_dn.max(base.descent + c.stretch_stack_bot_shift * sz);
            }
            out.push_shifted(&lim, (max_w - lim.width) * 0.5, lim_dn);
            out.descent = out.descent.max(lim_dn + lim.descent.max(lim_ctx.size_pt * desc_k));
        }
        out.width = max_w;
        out
    }

    fn layout_func(
        &mut self,
        name_nodes: &[MathNode],
        arg_nodes: &[MathNode],
        ctx: StyleCtx,
        depth: usize,
    ) -> MathBox {
        let name_ctx = StyleCtx {
            force_plain: true,
            ..ctx
        };
        let name = self.layout_sequence(name_nodes, name_ctx, depth + 1);
        let arg = self.layout_sequence(arg_nodes, ctx, depth + 1);
        let thin = if name.width > 0.0 && arg.width > 0.0 {
            ctx.size_pt * (3.0 / 18.0)
        } else {
            0.0
        };
        let mut out = MathBox::empty();
        out.push_shifted(&name, 0.0, 0.0);
        out.push_shifted(&arg, name.width + thin, 0.0);
        out.width = name.width + thin + arg.width;
        out.ascent = name.ascent.max(arg.ascent);
        out.descent = name.descent.max(arg.descent);
        out.italic_corr = arg.italic_corr;
        out
    }

    fn layout_border_box(
        &mut self,
        flags: BorderBoxFlags,
        base_nodes: &[MathNode],
        ctx: StyleCtx,
        depth: usize,
    ) -> MathBox {
        let sz = ctx.size_pt;
        let base = self.layout_sequence(base_nodes, ctx, depth + 1);
        let pad = sz * 0.16;
        let thick = (self.consts.frac_rule_thick * sz).max(0.5);
        let x0 = 0.0_f64;
        let x1 = base.width + 2.0 * pad;
        let y0 = -(base.ascent + pad);
        let y1 = base.descent + pad;

        let mut out = MathBox::empty();
        out.push_shifted(&base, pad, 0.0);
        let mut line = |ax: f64, ay: f64, bx: f64, by: f64| {
            out.prims.push(MathVectorPrim::Line {
                x1: ax as f32,
                y1: ay as f32,
                x2: bx as f32,
                y2: by as f32,
                width_pt: thick as f32,
                color: ctx.color,
            });
        };
        if !flags.hide_top {
            line(x0, y0, x1, y0);
        }
        if !flags.hide_bot {
            line(x0, y1, x1, y1);
        }
        if !flags.hide_left {
            line(x0, y0, x0, y1);
        }
        if !flags.hide_right {
            line(x1, y0, x1, y1);
        }
        if flags.strike_h {
            let ym = (y0 + y1) * 0.5;
            line(x0, ym, x1, ym);
        }
        if flags.strike_v {
            let xm = (x0 + x1) * 0.5;
            line(xm, y0, xm, y1);
        }
        if flags.strike_bltr {
            line(x0, y1, x1, y0);
        }
        if flags.strike_tlbr {
            line(x0, y0, x1, y1);
        }
        out.width = x1;
        out.ascent = -y0;
        out.descent = y1;
        out
    }

    fn layout_group_chr(
        &mut self,
        chr: char,
        pos: BarPos,
        _vert_jc: BarPos,
        base_nodes: &[MathNode],
        ctx: StyleCtx,
        depth: usize,
    ) -> MathBox {
        let sz = ctx.size_pt;
        let base = self.layout_sequence(base_nodes, ctx, depth + 1);
        let gbox = self.stretch_horizontal_glyph(chr, base.width.max(sz * 0.8), sz, ctx.color);
        let max_w = base.width.max(gbox.width);
        let gap = self.consts.lower_lim_gap_min * sz;
        let mut out = MathBox::empty();
        out.push_shifted(&base, (max_w - base.width) * 0.5, 0.0);
        out.ascent = base.ascent;
        out.descent = base.descent;
        match pos {
            BarPos::Top => {
                let up = base.ascent + gap + gbox.descent;
                out.push_shifted(&gbox, (max_w - gbox.width) * 0.5, -up);
                out.ascent = out.ascent.max(up + gbox.ascent);
            }
            BarPos::Bot => {
                let dn = base.descent + gap + gbox.ascent;
                out.push_shifted(&gbox, (max_w - gbox.width) * 0.5, dn);
                out.descent = out.descent.max(dn + gbox.descent);
            }
        }
        out.width = max_w;
        out
    }

    /// Resolves a vertically stretched glyph (variant or OpenType `GlyphAssembly`) for delimiters,
    /// radical signs, and display n-ary operators.
    fn stretch_vertical_glyph(
        &mut self,
        ch: char,
        target_h_pt: f64,
        size_pt: f64,
        color: RgbColor,
    ) -> MathBox {
        if let Some(face) = self.face() {
            if let Some(base_gid) = face.glyph_index(ch).filter(|g| g.0 != 0) {
                if let Some(math_tbl) = face.tables().math {
                    if let Some(boxed) = self.try_vertical_construction(
                        &face,
                        math_tbl,
                        base_gid,
                        ch,
                        target_h_pt,
                        size_pt,
                        color,
                    ) {
                        return boxed;
                    }
                }
                let base_box = self.glyph_id_box(&face, base_gid, ch, size_pt, color);
                if base_box.height() >= target_h_pt * 0.85 {
                    return base_box;
                }
            }
        }
        // Clean vector fallback when a delimiter has no vertical OpenType assembly.
        self.vector_vertical_fallback(ch, target_h_pt, size_pt, color)
    }

    #[allow(clippy::too_many_arguments)]
    fn try_vertical_construction(
        &self,
        face: &Face<'_>,
        math_tbl: MathTable<'_>,
        base_gid: GlyphId,
        ch: char,
        target_h_pt: f64,
        size_pt: f64,
        color: RgbColor,
    ) -> Option<MathBox> {
        let variants = math_tbl.variants?;
        let cons = variants.vertical_constructions.get(base_gid)?;
        let target_units = (target_h_pt / size_pt) * f64::from(self.upem);

        // 1. Search pre-designed vertical size variants.
        let mut largest_gid = base_gid;
        let mut largest_adv = 0.0_f64;
        let mut prev_var: Option<(GlyphId, f64)> = None;
        for v in cons.variants {
            let adv = f64::from(v.advance_measurement);
            if adv >= largest_adv {
                largest_adv = adv;
                largest_gid = v.variant_glyph;
            }
            if adv >= target_units - 2.0 {
                // Follow TeX/Word `delimiterFactor` (~90%): keep the previous pre-designed
                // variant for parentheses and curly braces when it already covers >=90% of the
                // fenced content height and the next discrete size jumps substantially higher.
                let chosen_gid = if matches!(ch, '(' | ')' | '{' | '}') {
                    if let Some((prev_gid, prev_adv)) = prev_var {
                        if prev_adv >= target_units * 0.88
                            && (target_units - prev_adv) * 1.5 < (adv - target_units)
                        {
                            prev_gid
                        } else {
                            v.variant_glyph
                        }
                    } else {
                        v.variant_glyph
                    }
                } else {
                    v.variant_glyph
                };
                let mut mbox = self.glyph_id_box(face, chosen_gid, ch, size_pt, color);
                if self.cambria_sub {
                    if let Some((adv_x_em, asc_em, desc_em, apply_w)) =
                        oxdocx_metrics::lookup_cambria_vert_variant_em(ch, target_h_pt / size_pt.max(0.1))
                    {
                        if apply_w {
                            let target_w = adv_x_em * size_pt;
                            let dx = (target_w - mbox.width) * 0.5;
                            if dx.abs() > 0.05 {
                                let mut shifted = MathBox::empty();
                                shifted.push_shifted(&mbox, dx, 0.0);
                                mbox.prims = shifted.prims;
                            }
                            mbox.width = target_w;
                        }
                        mbox.ascent = asc_em * size_pt;
                        mbox.descent = desc_em * size_pt;
                    }
                }
                return Some(mbox);
            }
            prev_var = Some((v.variant_glyph, adv));
        }

        // 2. Build a multi-part vertical `GlyphAssembly` (ordered bottom-to-top in OpenType MATH).
        if let Some(asm) = cons.assembly {
            let parts: Vec<_> = asm.parts.into_iter().collect();
            if !parts.is_empty() {
                let min_ov = f64::from(variants.min_connector_overlap);
                let fixed_sum: f64 = parts
                    .iter()
                    .filter(|p| !p.part_flags.extender())
                    .map(|p| f64::from(p.full_advance))
                    .sum();
                let ext_parts: Vec<_> = parts
                    .iter()
                    .filter(|p| p.part_flags.extender())
                    .collect();
                let ext_step: f64 = ext_parts
                    .iter()
                    .map(|p| (f64::from(p.full_advance) - min_ov).max(1.0))
                    .sum();

                let ext_reps: usize = if ext_parts.is_empty() || ext_step <= 1.0 {
                    0
                } else {
                    let fixed_count = parts.len() - ext_parts.len();
                    let base_h = fixed_sum - min_ov * (fixed_count.saturating_sub(1) as f64);
                    let needed = (target_units - base_h).max(0.0);
                    ((needed / ext_step).ceil() as usize).min(64)
                };

                let mut seq = Vec::new();
                for p in &parts {
                    if p.part_flags.extender() {
                        for _ in 0..ext_reps {
                            seq.push(*p);
                        }
                    } else {
                        seq.push(*p);
                    }
                }
                if !seq.is_empty() {
                    // Compute maximum possible height (with min_ov) vs minimum height (with max connector overlap).
                    let mut overlaps = Vec::with_capacity(seq.len().saturating_sub(1));
                    let mut max_total = f64::from(seq[0].full_advance);
                    let mut max_reducible = 0.0_f64;
                    for i in 0..seq.len().saturating_sub(1) {
                        let a = seq[i];
                        let b = seq[i + 1];
                        let max_ov = f64::from(a.end_connector_length.min(b.start_connector_length))
                            .max(min_ov)
                            .min(f64::from(a.full_advance) * 0.75)
                            .min(f64::from(b.full_advance) * 0.75);
                        overlaps.push((min_ov, max_ov));
                        max_total += f64::from(b.full_advance) - min_ov;
                        max_reducible += (max_ov - min_ov).max(0.0);
                    }
                    let excess = (max_total - target_units).clamp(0.0, max_reducible);
                    let frac = if max_reducible > 1e-3 {
                        excess / max_reducible
                    } else {
                        0.0
                    };

                    // Place parts bottom-to-top in design units starting from y_up = 0.
                    let mut out = MathBox::empty();
                    let mut cur_up = 0.0_f64;
                    let mut max_w_pt = 0.0_f64;
                    let mut min_y_up = f64::INFINITY;
                    let mut max_y_up = f64::NEG_INFINITY;

                    for (i, part) in seq.iter().enumerate() {
                        if i > 0 {
                            let (ov_min, ov_max) = overlaps[i - 1];
                            cur_up -= ov_min + frac * (ov_max - ov_min);
                        }
                        let bb = face.glyph_bounding_box(part.glyph_id);
                        let part_y_min = bb.map_or(0.0, |b| f64::from(b.y_min));
                        let part_y_max = bb.map_or(f64::from(part.full_advance), |b| f64::from(b.y_max));
                        let baseline_up = cur_up - part_y_min;
                        let adv_u = face.glyph_hor_advance(part.glyph_id).unwrap_or(self.upem / 2);
                        max_w_pt = max_w_pt.max(self.u_pt(f64::from(adv_u), size_pt));
                        min_y_up = min_y_up.min(cur_up);
                        max_y_up = max_y_up.max(baseline_up + part_y_max);

                        let mut s = String::new();
                        if i == 0 {
                            s.push(ch);
                        }
                        let slen = s.len();
                        out.prims.push(MathVectorPrim::GlyphRun {
                            x: 0.0,
                            y: (-self.u_pt(baseline_up, size_pt)) as f32,
                            font: self.math_kfont.clone(),
                            size_pt: size_pt as f32,
                            color,
                            text: s,
                            glyphs: vec![MathGlyph {
                                glyph_id: u32::from(part.glyph_id.0),
                                text_range: 0..slen,
                                x_advance_em: (f64::from(adv_u) / f64::from(self.upem)) as f32,
                                x_offset_em: 0.0,
                                y_offset_em: 0.0,
                            }],
                        });
                        cur_up += f64::from(part.full_advance);
                    }

                    let total_h_pt = self.u_pt((max_y_up - min_y_up).max(1.0), size_pt);
                    // Shift assembly vertically so baseline sits at 0 (`ascent = total_h_pt`, `descent = 0`).
                    let base_shift_pt = self.u_pt(min_y_up, size_pt);
                    if base_shift_pt.abs() > 1e-4 {
                        out.prims = out
                            .prims
                            .iter()
                            .map(|p| shift_prim(p, 0.0, base_shift_pt as f32))
                            .collect();
                    }
                    out.width = max_w_pt.max(size_pt * 0.30);
                    out.ascent = total_h_pt;
                    out.descent = 0.0;
                    out.italic_corr =
                        self.u_pt(f64::from(asm.italics_correction.value), size_pt).max(0.0);
                    return Some(out);
                }
            }
        }

        // 3. Fallback to the largest single variant available.
        if largest_adv > 0.0 {
            let mut mbox = self.glyph_id_box(face, largest_gid, ch, size_pt, color);
            if self.cambria_sub {
                if let Some((adv_x_em, asc_em, desc_em, apply_w)) =
                    oxdocx_metrics::lookup_cambria_vert_variant_em(ch, target_h_pt / size_pt.max(0.1))
                {
                    if apply_w {
                        let target_w = adv_x_em * size_pt;
                        let dx = (target_w - mbox.width) * 0.5;
                        if dx.abs() > 0.05 {
                            let mut shifted = MathBox::empty();
                            shifted.push_shifted(&mbox, dx, 0.0);
                            mbox.prims = shifted.prims;
                        }
                        mbox.width = target_w;
                    }
                    mbox.ascent = asc_em * size_pt;
                    mbox.descent = desc_em * size_pt;
                }
            }
            return Some(mbox);
        }
        None
    }

    fn stretch_horizontal_glyph(
        &mut self,
        ch: char,
        target_w_pt: f64,
        size_pt: f64,
        color: RgbColor,
    ) -> MathBox {
        if let Some(face) = self.face() {
            if let Some(base_gid) = face.glyph_index(ch).filter(|g| g.0 != 0) {
                if let Some(v_gid) =
                    pick_horizontal_variant(&face, base_gid, target_w_pt, size_pt, self.upem)
                {
                    let mut b = self.glyph_id_box(&face, v_gid, ch, size_pt, color);
                    if b.width >= target_w_pt * 0.80 {
                        // Horizontal brace/bracket glyphs in OpenType MATH fonts (e.g. U+23DF
                        // underbrace with `yMax < 0` or U+23DE overbrace with `yMin > 0`) are
                        // drawn offset from the baseline; normalize to the glyph's ink vertical
                        // bounds so `layout_group_chr` does not double-count the dead offset.
                        if let Some(gb) = face.glyph_bounding_box(v_gid) {
                            if gb.y_max < 0 {
                                let dead_top = self.u_pt(f64::from(-gb.y_max), size_pt);
                                let mut norm = MathBox::empty();
                                norm.push_shifted(&b, 0.0, -dead_top);
                                norm.width = b.width;
                                norm.ascent = 0.0;
                                norm.descent = (b.descent - dead_top).max(0.0);
                                b = norm;
                            } else if gb.y_min > 0 {
                                let dead_bot = self.u_pt(f64::from(gb.y_min), size_pt);
                                let mut norm = MathBox::empty();
                                norm.push_shifted(&b, 0.0, dead_bot);
                                norm.width = b.width;
                                norm.ascent = (b.ascent - dead_bot).max(0.0);
                                norm.descent = 0.0;
                                b = norm;
                            }
                        }
                        return b;
                    }
                }
            }
        }
        // Vector horizontal bracket/brace/arrow fallback for arbitrary widths.
        let h = size_pt * 0.30;
        let thick = (self.consts.overbar_rule_thick * sz_clamp(size_pt)).max(0.45);
        let mut out = MathBox::empty();
        let w = target_w_pt.max(size_pt * 0.5);
        out.prims.push(MathVectorPrim::Line {
            x1: 0.0,
            y1: (-h * 0.5) as f32,
            x2: w as f32,
            y2: (-h * 0.5) as f32,
            width_pt: thick as f32,
            color,
        });
        out.width = w;
        out.ascent = h;
        out.descent = 0.0;
        out
    }

    fn vector_vertical_fallback(
        &self,
        ch: char,
        target_h_pt: f64,
        size_pt: f64,
        color: RgbColor,
    ) -> MathBox {
        let h = target_h_pt.max(size_pt);
        let thick = (self.consts.frac_rule_thick * size_pt).max(0.5);
        let mut out = MathBox::empty();
        match ch {
            '|' | '\u{2223}' => {
                let w = size_pt * 0.28;
                let x = w * 0.5;
                out.prims.push(MathVectorPrim::Line {
                    x1: x as f32,
                    y1: (-h) as f32,
                    x2: x as f32,
                    y2: 0.0,
                    width_pt: thick as f32,
                    color,
                });
                out.width = w;
            }
            '\u{2016}' => {
                let w = size_pt * 0.44;
                for x in [w * 0.32, w * 0.68] {
                    out.prims.push(MathVectorPrim::Line {
                        x1: x as f32,
                        y1: (-h) as f32,
                        x2: x as f32,
                        y2: 0.0,
                        width_pt: thick as f32,
                        color,
                    });
                }
                out.width = w;
            }
            '\u{221A}' => {
                let w = size_pt * 0.72;
                out.prims.push(MathVectorPrim::Curve {
                    ops: vec![
                        MathCurveOp::Move((w * 0.05) as f32, (-h * 0.42) as f32),
                        MathCurveOp::Line((w * 0.22) as f32, (-h * 0.48) as f32),
                        MathCurveOp::Line((w * 0.48) as f32, 0.0),
                        MathCurveOp::Line(w as f32, (-h) as f32),
                    ],
                    fill: None,
                    stroke: Some((thick as f32, color)),
                });
                out.width = w;
            }
            '[' | ']' => {
                let w = size_pt * 0.36;
                let stem_x = if ch == '[' { w * 0.30 } else { w * 0.70 };
                let tick_x = if ch == '[' { w * 0.85 } else { w * 0.15 };
                out.prims.push(MathVectorPrim::Curve {
                    ops: vec![
                        MathCurveOp::Move(tick_x as f32, (-h) as f32),
                        MathCurveOp::Line(stem_x as f32, (-h) as f32),
                        MathCurveOp::Line(stem_x as f32, 0.0),
                        MathCurveOp::Line(tick_x as f32, 0.0),
                    ],
                    fill: None,
                    stroke: Some((thick as f32, color)),
                });
                out.width = w;
            }
            _ => {
                let w = size_pt * 0.40;
                let is_right = matches!(ch, ')' | '}' | '\u{27E9}');
                let x_edge = if is_right { w * 0.22 } else { w * 0.78 };
                let x_ctrl = if is_right { w * 0.88 } else { w * 0.12 };
                out.prims.push(MathVectorPrim::Curve {
                    ops: vec![
                        MathCurveOp::Move(x_edge as f32, (-h) as f32),
                        MathCurveOp::Cubic(
                            x_ctrl as f32,
                            (-h * 0.75) as f32,
                            x_ctrl as f32,
                            (-h * 0.25) as f32,
                            x_edge as f32,
                            0.0,
                        ),
                    ],
                    fill: None,
                    stroke: Some((thick as f32, color)),
                });
                out.width = w;
            }
        }
        out.ascent = h;
        out.descent = 0.0;
        out
    }
}

fn sz_clamp(s: f64) -> f64 {
    s.clamp(4.0, 96.0)
}

fn pick_horizontal_variant(
    face: &Face<'_>,
    base_gid: GlyphId,
    target_w_pt: f64,
    size_pt: f64,
    upem: u16,
) -> Option<GlyphId> {
    let variants = face.tables().math?.variants?;
    let cons = variants.horizontal_constructions.get(base_gid)?;
    let target_u = (target_w_pt / size_pt) * f64::from(upem.max(1));
    let mut prev: Option<(GlyphId, f64)> = None;
    for v in cons.variants {
        let adv = f64::from(v.advance_measurement);
        if adv >= target_u - 2.0 {
            // Avoid jumping to a vastly oversized horizontal brace variant (e.g. 1.5x wider)
            // when the previous variant already covers nearly all of `target_u`.
            if let Some((prev_gid, prev_adv)) = prev {
                if prev_adv >= target_u * 0.88 && (target_u - prev_adv) * 2.0 < (adv - target_u) {
                    return Some(prev_gid);
                }
            }
            return Some(v.variant_glyph);
        }
        prev = Some((v.variant_glyph, adv));
    }
    prev.map(|(g, _)| g)
}

/// Splits a row of OMML nodes at the first `&` alignment marker inside a `<m:r>` run.
fn split_nodes_at_all_alignment_amps(nodes: &[MathNode]) -> Vec<Vec<MathNode>> {
    let mut cols: Vec<Vec<MathNode>> = vec![Vec::new()];
    for n in nodes {
        if let MathNode::Run(r) = n {
            if r.text.contains('&') {
                let mut iter = r.text.split('&').peekable();
                let mut first = true;
                while let Some(part) = iter.next() {
                    if !first {
                        cols.push(Vec::new());
                    }
                    first = false;
                    if !part.is_empty() {
                        let mut sub = r.clone();
                        sub.text = part.to_string();
                        cols.last_mut().unwrap().push(MathNode::Run(sub));
                    }
                }
                continue;
            }
        }
        cols.last_mut().unwrap().push(n.clone());
    }
    cols
}

/// Compiles a [`MathIR`] natively into a [`CompiledMathSnippet`] using OpenType `MATH` tables
/// from [`FontPool`] (zero Typst invocation).
pub fn layout_math_ir(ir: &MathIR, pool: &mut FontPool) -> Option<CompiledMathSnippet> {
    let mut ts = MathTypesetter::new(pool)?;
    let ctx = StyleCtx {
        root_size_pt: ir.size_pt,
        para_size_pt: ir.para_size_pt,
        size_pt: ir.size_pt,
        display: ir.display,
        in_display_frac: false,
        cramped: false,
        script_level: 0,
        color: ir.color,
        force_plain: false,
    };
    let root = ts.layout_sequence(&ir.nodes, ctx, 0);
    // Match MS Word Cambria Math OS/2 text box floor (`winAscent ~= 0.945em`, `winDescent ~= 0.224em`)
    // so inline equations inside prose lines carry exact Word line-height parity.
    let ascent = root.ascent.max(ir.size_pt * 0.945);
    let descent = root.descent.max(ir.size_pt * 0.224);
    let pad_l = ir.left_pad_em.max(0.0) * ir.size_pt;
    let pad_r = ir.right_pad_em.max(0.0) * ir.size_pt;
    let width_pt = (root.width + pad_l + pad_r).max(1.0);
    let height_pt = (ascent + descent).max(1.0);

    // Translate baseline-relative primitives (`y = 0` at baseline) into snippet-top coordinates (`y = ascent` at baseline).
    let prims: Vec<MathVectorPrim> = root
        .prims
        .iter()
        .map(|p| shift_prim(p, pad_l as f32, ascent as f32))
        .collect();

    Some(CompiledMathSnippet {
        width_pt,
        height_pt,
        baseline_pt: ascent,
        display: ir.display,
        prims,
    })
}

// ================================================================================================
// Part 3: Unicode Mathematical Alphanumeric Symbols Mapping (U+1D400..U+1D7FF + BMP Exceptions)
// ================================================================================================

fn map_math_alphanumeric(ch: char, script: MathScript, sty: MathSty) -> char {
    let eff_sty = match sty {
        MathSty::Auto => {
            if ch.is_ascii_alphabetic()
                || matches!(
                    ch,
                    '\u{03B1}'..='\u{03C9}'
                        | '\u{03D1}'
                        | '\u{03D5}'
                        | '\u{03D6}'
                        | '\u{03F0}'
                        | '\u{03F1}'
                        | '\u{03F5}'
                        | '\u{2202}'
                )
            {
                MathSty::Italic
            } else {
                MathSty::Plain
            }
        }
        other => other,
    };

    // ASCII uppercase A-Z
    if ch.is_ascii_uppercase() {
        let idx = (ch as u32) - ('A' as u32);
        let mapped = match (script, eff_sty) {
            (MathScript::Roman, MathSty::Plain) => return ch,
            (MathScript::Roman, MathSty::Bold) => 0x1D400 + idx,
            (MathScript::Roman, MathSty::Italic) => 0x1D434 + idx,
            (MathScript::Roman, MathSty::BoldItalic) => 0x1D468 + idx,
            (MathScript::Script, MathSty::Bold | MathSty::BoldItalic) => 0x1D4D0 + idx,
            (MathScript::Script, _) => match ch {
                'B' => 0x212C,
                'E' => 0x2130,
                'F' => 0x2131,
                'H' => 0x210B,
                'I' => 0x2110,
                'L' => 0x2112,
                'M' => 0x2133,
                'R' => 0x211B,
                _ => 0x1D49C + idx,
            },
            (MathScript::Fraktur, MathSty::Bold | MathSty::BoldItalic) => 0x1D56C + idx,
            (MathScript::Fraktur, _) => match ch {
                'C' => 0x212D,
                'H' => 0x210C,
                'I' => 0x2111,
                'R' => 0x211C,
                'Z' => 0x2128,
                _ => 0x1D504 + idx,
            },
            (MathScript::DoubleStruck, _) => match ch {
                'C' => 0x2102,
                'H' => 0x210D,
                'N' => 0x2115,
                'P' => 0x2119,
                'Q' => 0x211A,
                'R' => 0x211D,
                'Z' => 0x2124,
                _ => 0x1D538 + idx,
            },
            (MathScript::SansSerif, MathSty::Plain) => 0x1D5A0 + idx,
            (MathScript::SansSerif, MathSty::Bold) => 0x1D5D4 + idx,
            (MathScript::SansSerif, MathSty::Italic) => 0x1D608 + idx,
            (MathScript::SansSerif, MathSty::BoldItalic) => 0x1D63C + idx,
            (MathScript::Monospace, _) => 0x1D670 + idx,
            _ => return ch,
        };
        return char::from_u32(mapped).unwrap_or(ch);
    }

    // ASCII lowercase a-z
    if ch.is_ascii_lowercase() {
        let idx = (ch as u32) - ('a' as u32);
        let mapped = match (script, eff_sty) {
            (MathScript::Roman, MathSty::Plain) => return ch,
            (MathScript::Roman, MathSty::Bold) => 0x1D41A + idx,
            (MathScript::Roman, MathSty::Italic) => {
                if ch == 'h' {
                    0x210E
                } else {
                    0x1D44E + idx
                }
            }
            (MathScript::Roman, MathSty::BoldItalic) => 0x1D482 + idx,
            (MathScript::Script, MathSty::Bold | MathSty::BoldItalic) => 0x1D4EA + idx,
            (MathScript::Script, _) => match ch {
                'e' => 0x212F,
                'g' => 0x210A,
                'o' => 0x2134,
                _ => 0x1D4B6 + idx,
            },
            (MathScript::Fraktur, MathSty::Bold | MathSty::BoldItalic) => 0x1D586 + idx,
            (MathScript::Fraktur, _) => 0x1D51E + idx,
            (MathScript::DoubleStruck, _) => 0x1D552 + idx,
            (MathScript::SansSerif, MathSty::Plain) => 0x1D5BA + idx,
            (MathScript::SansSerif, MathSty::Bold) => 0x1D5EE + idx,
            (MathScript::SansSerif, MathSty::Italic) => 0x1D622 + idx,
            (MathScript::SansSerif, MathSty::BoldItalic) => 0x1D656 + idx,
            (MathScript::Monospace, _) => 0x1D68A + idx,
            _ => return ch,
        };
        return char::from_u32(mapped).unwrap_or(ch);
    }

    // ASCII digits 0-9
    if ch.is_ascii_digit() {
        let idx = (ch as u32) - ('0' as u32);
        let mapped = match (script, eff_sty) {
            (MathScript::Roman, MathSty::Bold | MathSty::BoldItalic) => 0x1D7CE + idx,
            (MathScript::DoubleStruck, _) => 0x1D7D8 + idx,
            (MathScript::SansSerif, MathSty::Bold | MathSty::BoldItalic) => 0x1D7EC + idx,
            (MathScript::SansSerif, _) => 0x1D7E2 + idx,
            (MathScript::Monospace, _) => 0x1D7F6 + idx,
            _ => return ch,
        };
        return char::from_u32(mapped).unwrap_or(ch);
    }

    // Greek uppercase Α-Ω (0x0391..=0x03A9, skipping reserved 0x03A2)
    if ('\u{0391}'..='\u{03A9}').contains(&ch) && ch != '\u{03A2}' {
        let idx = (ch as u32) - 0x0391;
        let base = match eff_sty {
            MathSty::Plain => return ch,
            MathSty::Bold => 0x1D6A8,
            MathSty::Italic => 0x1D6E2,
            MathSty::BoldItalic => 0x1D71C,
            MathSty::Auto => return ch,
        };
        return char::from_u32(base + idx).unwrap_or(ch);
    }

    // Greek lowercase α-ω (0x03B1..=0x03C9)
    if ('\u{03B1}'..='\u{03C9}').contains(&ch) {
        let idx = (ch as u32) - 0x03B1;
        let base = match eff_sty {
            MathSty::Plain => return ch,
            MathSty::Bold => 0x1D6C2,
            MathSty::Italic => 0x1D6FC,
            MathSty::BoldItalic => 0x1D736,
            MathSty::Auto => 0x1D6FC,
        };
        return char::from_u32(base + idx).unwrap_or(ch);
    }

    // Common Greek symbol variants (∂, ϵ, ϑ, ϰ, ϕ, ϱ, ϖ)
    let sym_idx: Option<u32> = match ch {
        '\u{2202}' => Some(0), // ∂
        '\u{03F5}' => Some(1), // ϵ
        '\u{03D1}' => Some(2), // ϑ
        '\u{03F0}' => Some(3), // ϰ
        '\u{03D5}' => Some(4), // ϕ
        '\u{03F1}' => Some(5), // ϱ
        '\u{03D6}' => Some(6), // ϖ
        _ => None,
    };
    if let Some(si) = sym_idx {
        let base = match eff_sty {
            MathSty::Plain => return ch,
            MathSty::Bold => 0x1D6DB,
            MathSty::Italic | MathSty::Auto => 0x1D715,
            MathSty::BoldItalic => 0x1D74F,
        };
        return char::from_u32(base + si).unwrap_or(ch);
    }

    ch
}
