//! Прямой сверхбыстрый компилятор формул Microsoft Word (OMML m:oMath / m:oMathPara) -> Typst Math.
use crate::xml_util::{attr_m, attr_w, child_m, child_w, desc_ns, is_m, is_w, iter_text, M_NS};
use roxmltree::Node;

// Cambria Math's typographic ascent and descent plus its OS/2 line gap.
// The gap is split equally across the baseline.
const MATH_ROW_STRUT: &str =
    "#box(width: 0pt, height: 2401em / 2048, baseline: 1263em / 4096)[]";

fn is_bar_fraction(node: Node) -> bool {
    is_m(node, "f")
        && child_m(node, "fPr")
            .and_then(|properties| child_m(properties, "type"))
            .and_then(|kind| attr_m(kind, "val"))
            .is_none_or(|kind| kind == "bar")
}

pub(crate) fn is_barless_fraction(node: Node) -> bool {
    is_m(node, "f")
        && child_m(node, "fPr")
            .and_then(|properties| child_m(properties, "type"))
            .and_then(|kind| attr_m(kind, "val"))
            == Some("noBar")
}

fn parenthesized_two_row_matrix_cells<'a, 'input>(
    delimiter: Node<'a, 'input>,
) -> Option<[Node<'a, 'input>; 2]> {
    if !is_m(delimiter, "d") {
        return None;
    }
    if let Some(props) = child_m(delimiter, "dPr") {
        let begin = child_m(props, "begChr").and_then(|n| attr_m(n, "val"));
        let end = child_m(props, "endChr").and_then(|n| attr_m(n, "val"));
        if begin.unwrap_or("(") != "(" || end.unwrap_or(")") != ")" {
            return None;
        }
    }
    let mut arguments = delimiter.children().filter(|n| is_m(*n, "e"));
    let argument = arguments.next()?;
    if arguments.next().is_some() {
        return None;
    }
    let mut terms = argument.children().filter(|n| {
        n.is_element() && !is_m(*n, "ctrlPr") && !is_m(*n, "argPr")
    });
    let matrix = terms.next().filter(|n| is_m(*n, "m"))?;
    if terms.next().is_some() {
        return None;
    }

    let mut rows = matrix.children().filter(|n| is_m(*n, "mr"));
    let single_cell = |row: Node<'a, 'input>| {
        let mut cells = row.children().filter(|n| is_m(*n, "e"));
        let cell = cells.next()?;
        if cells.next().is_some() || cell.descendants().any(|n| {
            n.tag_name().namespace() == Some(M_NS)
                && matches!(n.tag_name().name(), "f" | "m" | "rad" | "nary" | "eqArr")
        }) {
            return None;
        }
        Some(cell)
    };
    let upper = single_cell(rows.next()?)?;
    let lower = single_cell(rows.next()?)?;
    rows.next().is_none().then_some([upper, lower])
}

/// An explicit continuation of a baseline formula keeps the surrounding math
/// size. A matrix's implicit script style would shrink all of its operands.
pub(crate) fn broken_linear_array(equation: Node, row_gap_em: f64) -> Option<String> {
    let mut objects = equation.children().filter(|n| n.is_element() && !is_m(*n, "oMathPr"));
    let array = objects.next().filter(|n| is_m(*n, "eqArr"))?;
    if objects.next().is_some() || child_m(array, "eqArrPr").is_some_and(|pr|
        pr.children().any(|n| n.is_element() && !is_m(n, "ctrlPr")))
    {
        return None;
    }
    let mut rows = Vec::new();
    for row in array.children().filter(|n| is_m(*n, "e")) {
        let mut nodes = row.children().filter(Node::is_element);
        let first = nodes.next()?;
        if !rows.is_empty() && !(is_m(first, "r") &&
            child_m(first, "rPr").and_then(|pr| child_m(pr, "brk"))
                .is_some_and(|brk| attr_m(brk, "alnAt").is_none()))
        {
            return None;
        }
        if row.descendants().any(|n|
            n.tag_name().namespace() == Some(M_NS) && !matches!(n.tag_name().name(),
                "e" | "r" | "rPr" | "t" | "sty" | "nor" | "brk" | "d" | "dPr" |
                "begChr" | "endChr" | "grow" | "ctrlPr"))
        {
            return None;
        }
        let content = children_math(Some(row), false, 1);
        if content.is_empty() { return None; }
        rows.push(format!("display({content})"));
    }
    (rows.len() >= 2).then(|| format!("$mat(delim: #none, row-gap: #{row_gap_em:.3}em, {})$", rows.join("; ")))
}

pub(crate) fn has_text_style_matrix_stack(equation: Node) -> bool {
    is_m(equation, "oMath")
        && equation.children().any(|n| parenthesized_two_row_matrix_cells(n).is_some())
}

fn is_inline_cases_array(array: Node) -> bool {
    if child_m(array, "eqArrPr").is_some_and(|props| {
        props.children().any(|child| child.is_element() && !is_m(child, "ctrlPr"))
    }) {
        return false;
    }
    let Some(argument) = array.parent().filter(|node| is_m(*node, "e")) else {
        return false;
    };
    let Some(fence) = argument.parent().filter(|node| is_m(*node, "d")) else {
        return false;
    };
    if !fence.parent().is_some_and(|node| is_m(node, "oMath"))
        || fence.children().filter(|node| is_m(*node, "e")).count() != 1
        || argument.children().any(|node| {
            node.is_element() && node != array && !is_m(node, "argPr") && !is_m(node, "ctrlPr")
        })
    {
        return false;
    }
    let Some(props) = child_m(fence, "dPr") else {
        return false;
    };
    let begin = child_m(props, "begChr").and_then(|node| attr_m(node, "val"));
    let end = child_m(props, "endChr").and_then(|node| attr_m(node, "val"));
    matches!((begin, end), (Some("{"), Some("")) | (Some(""), Some("}")))
}

fn group_chr_is_overbrace(node: Node) -> bool {
    let Some(properties) = child_m(node, "groupChrPr") else {
        return false;
    };
    let glyph = child_m(properties, "chr").and_then(|n| attr_m(n, "val"));
    let position = child_m(properties, "pos").and_then(|n| attr_m(n, "val"));
    matches!(glyph, Some("⏞" | "{")) || position == Some("top")
}

fn is_underbrace_limit(node: Node) -> bool {
    is_m(node, "limLow")
        && child_m(node, "e").and_then(|base| child_m(base, "groupChr"))
            .is_some_and(|group| !group_chr_is_overbrace(group))
}

const COMPACT_NESTED_LABEL: u16 = 64;

pub(crate) fn numbered_nested_brace_paint(equation: Node, original: &str) -> Option<String> {
    if !is_m(equation, "oMath") || !equation.descendants().any(|node|
        is_underbrace_limit(node) && child_m(node, "e").is_some_and(|arg|
            arg.descendants().any(is_underbrace_limit)))
    {
        return None;
    }
    if !equation.descendants().filter(|node| is_underbrace_limit(*node)).all(|node|
        child_m(node, "lim").is_some_and(|label| is_cyrillic_or_word(&iter_text(label))))
    {
        return None;
    }
    // The number and neighboring lines reserve the complete equation slot.
    // Center the ink in that slot after removing repeated lower-limit gaps.
    let painted = convert_node(equation, false, COMPACT_NESTED_LABEL);
    Some(format!("#box[#place(right + horizon)[${painted}$]#hide[{original}]]"))
}

fn explicit_math_size(run: Node) -> Option<f64> {
    child_w(run, "rPr")
        .and_then(|props| child_w(props, "sz"))
        .and_then(|size| attr_w(size, "val"))?
        .parse::<u32>()
        .ok()
        .filter(|&size| size > 0)
        .map(|size| f64::from(size) / 2.0)
}

pub(crate) fn table_underbrace_chain_paint(
    paragraph: Node,
    main_size: f64,
    math_scale: f64,
) -> Option<String> {
    let mut equations = paragraph.children().filter(|node| is_m(*node, "oMath"));
    let equation = equations.next()?;
    if equations.next().is_some() {
        return None;
    }

    let nodes: Vec<_> = equation
        .children()
        .filter(|node| node.is_element() && !is_m(*node, "oMathPr"))
        .collect();
    let mut terms = Vec::new();
    let mut start = 0;
    let mut has_brace = false;
    let mut has_relation = false;
    for (index, &node) in nodes.iter().enumerate() {
        if is_m(node, "r") {
            let (_, _, text, has_break) = extract_math_run(node);
            if has_break
                || explicit_math_size(node).is_some_and(|size| size != main_size)
            {
                return None;
            }
            has_relation |= text.chars().any(|c| {
                matches!(c, '↔' | '→' | '←' | '⇒' | '⇐' | '⇔' | '↦' | '=' | '≡')
            });
            continue;
        }
        if !is_underbrace_limit(node) {
            return None;
        }
        let base = child_m(node, "e")?;
        let group = child_m(base, "groupChr")?;
        if base.children().filter(|node| node.is_element()).count() != 1 {
            return None;
        }
        let group_size = child_m(group, "groupChrPr")
            .and_then(|props| child_m(props, "ctrlPr"))
            .and_then(explicit_math_size)
            .filter(|&size| size < main_size)?;
        let base = child_m(group, "e")?;
        if base.descendants().any(|child| {
            is_underbrace_limit(child)
                || (is_m(child, "r") && explicit_math_size(child).is_some_and(|size| size != main_size))
        }) {
            return None;
        }
        let label = child_m(node, "lim")?;
        if label.children().any(|child| {
            child.is_element()
                && (!is_m(child, "r") || explicit_math_size(child).is_none_or(|size| size != group_size))
        }) {
            return None;
        }
        let body = children_math(Some(base), false, 1);
        let label = children_math(Some(label), false, 1);
        if body.is_empty() || label.is_empty() {
            return None;
        }
        // Word applies its 70% script scale to the label size, while the
        // unbraced terms and the base of each brace stay at the main size.
        let script_size = group_size * math_scale * 0.70;
        if start < index {
            terms.push(math_sequence(&nodes[start..index], false, 1));
        }
        // Typst selects a minimum brace variant that can be wider than its
        // base. Keep the base's measured advance between adjacent operators.
        terms.push(format!(
            "#context {{ \
             let signed = [$attach(limits(underbrace({body})), b: \
             #box(inset: (top: 0.20em, bottom: 0.08em))[#text(size: {script_size:.3}pt)[${label}$]])$]; \
             let base = measure([$display({body})$]).width; \
             let extra = calc.max(0pt, measure(signed).width - base); \
             box(inset: (x: -extra / 2))[#signed] }}"
        ));
        start = index + 1;
        has_brace = true;
    }
    if !has_brace || !has_relation {
        return None;
    }
    if start < nodes.len() {
        terms.push(math_sequence(&nodes[start..], false, 1));
    }
    Some(format!("$display({})$", terms.join(" ")))
}

pub(crate) fn has_inline_script_underbrace(equation: Node) -> bool {
    equation.descendants().filter(|node| is_underbrace_limit(*node)).any(|node| {
        let label = children_math(child_m(node, "lim"), false, 16);
        !label.is_empty() && !is_cyrillic_or_word(&label)
    })
}

fn sym_map(ch: char) -> Option<&'static str> {
    match ch {
        '×' => Some("times"),
        '·' | '∙' | '⋅' => Some("dot.op"),
        '±' => Some("plus.minus"),
        '∓' => Some("minus.plus"),
        '÷' => Some("div"),
        '≤' => Some("<="),
        '≥' => Some(">="),
        '≠' => Some("!="),
        '≈' => Some("approx"),
        '≡' => Some("equiv"),
        '∼' => Some("tilde.op"),
        '∣' => Some("divides"),
        '⟨' => Some("class(\"opening\", chevron.l)"),
        '⟩' => Some("class(\"closing\", chevron.r)"),
        '⊙' => Some("dot.o"),
        '⋆' => Some("star.op"),
        '⊤' => Some("top"),
        '⟺' => Some("arrow.l.r.double.long"),
        '∞' => Some("infinity"),
        '∂' => Some("partial"),
        '∇' => Some("nabla"),
        '∈' => Some("in"),
        '∉' => Some("in.not"),
        '⊂' => Some("subset"),
        '⊆' => Some("subset.eq"),
        '∪' => Some("union"),
        '∩' => Some("inter"),
        '∅' => Some("emptyset"),
        '∀' => Some("forall"),
        '∃' => Some("exists"),
        '¬' => Some("not"),
        '∧' => Some("and"),
        '∨' => Some("or"),
        '→' => Some("->"),
        '←' => Some("<-"),
        '↔' => Some("<->"),
        '⇒' => Some("=>"),
        '⇐' => Some("<="),
        '⇔' => Some("<=>"),
        '↦' => Some("|->"),
        '∑' => Some("sum"),
        '∏' => Some("product"),
        '∫' => Some("integral"),
        '∬' => Some("integral.double"),
        '∭' => Some("integral.triple"),
        '∮' => Some("integral.cont"),
        '⋃' => Some("union.big"),
        '⋂' => Some("inter.big"),
        '…' => Some("class(\"binary\", dots.h)"),
        '⋯' => Some("dots.c"),
        '⋮' => Some("dots.v"),
        '⋱' => Some("dots.down"),
        '′' => Some("'"),
        '″' => Some("''"),
        '−' | '–' => Some("-"),
        _ => None,
    }
}

fn math_switch(properties: Option<Node>, name: &str) -> bool {
    properties.and_then(|pr| child_m(pr, name)).is_some_and(|element| {
        !matches!(attr_m(element, "val"), Some("0" | "false" | "off"))
    })
}

fn accent_map(s: &str) -> Option<&'static str> {
    Some(match s {
        "\u{0302}" | "^" | "\u{02c6}" => "hat",
        "\u{0303}" | "~" => "tilde",
        "\u{0304}" | "¯" => "macron",
        "\u{0305}" | "\u{203e}" | "_" => "overline",
        "\u{0307}" | "˙" => "dot",
        "\u{0308}" | "¨" => "dot.double",
        "\u{20d7}" | "→" => "arrow",
        "\u{0306}" => "breve",
        "\u{030c}" => "caron",
        _ => return None,
    })
}

fn nary_map(s: &str) -> Option<&'static str> {
    match s {
        "∑" => Some("sum"),
        "∏" => Some("product"),
        "∐" => Some("product.co"),
        "∫" => Some("integral"),
        "∬" => Some("integral.double"),
        "∭" => Some("integral.triple"),
        "∮" => Some("integral.cont"),
        "⋃" => Some("union.big"),
        "⋂" => Some("inter.big"),
        "⋁" => Some("or.big"),
        "⋀" => Some("and.big"),
        _ => None,
    }
}

pub fn esc_math_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn is_cyrillic_or_word(s: &str) -> bool {
    s.chars().any(|ch| ('\u{0400}'..='\u{04ff}').contains(&ch))
}

fn is_math_func_word(w: &str) -> bool {
    matches!(
        w,
        "lg" | "ln"
            | "log"
            | "sin"
            | "cos"
            | "tan"
            | "tg"
            | "ctg"
            | "cot"
            | "exp"
            | "lim"
            | "max"
            | "min"
            | "sup"
            | "inf"
            | "arg"
            | "det"
            | "dim"
            | "sgn"
            | "mod"
            | "arcsin"
            | "arccos"
            | "arctan"
            | "arctg"
            | "sinh"
            | "cosh"
            | "tanh"
            | "sh"
            | "ch"
            | "th"
            | "deg"
            | "diag"
            | "tr"
            | "Tr"
            | "rank"
            | "ker"
            | "span"
            | "cov"
            | "var"
            | "corr"
            | "argmin"
            | "argmax"
            | "gcd"
            | "lcm"
            | "Pr"
            | "Re"
            | "Im"
            | "supp"
            | "vol"
            | "dist"
            | "diam"
            | "proj"
            | "sign"
    )
}

const IN_EQARR: u16 = 64;
/// Space advance in Cambria Math (`hmtx`: 451 / 2048 UPM ≈ 0.2202 em).
const CAMBRIA_MATH_SPACE_EM: f64 = 451.0 / 2048.0;
const IN_HIGHLIGHT: u16 = 128;
const IN_COLOR: u16 = 256;
const IN_SZ_SCALE: u16 = 512;
const IN_SCRIPT: u16 = 1024;
const IN_MATRIX: u16 = 2048;

std::thread_local! {
    static ROOT_MATH_SZ: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    static EQUATION_SZ_HP: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    static ALLOW_DYNAMIC_SCRIPT_SCALE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static USED_DYNAMIC_SCRIPT_SCALE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct RootMathSzGuard {
    prev_root: Option<u32>,
    prev_eq: Option<u32>,
    prev_allow_dyn: bool,
    prev_used_dyn: bool,
}

impl RootMathSzGuard {
    fn enter(mixed_root: Option<u32>, eq_sz: Option<u32>, allow_dyn: bool) -> Self {
        let prev_root = ROOT_MATH_SZ.with(|c| c.replace(mixed_root));
        let prev_eq = EQUATION_SZ_HP.with(|c| c.replace(eq_sz));
        let prev_allow_dyn = ALLOW_DYNAMIC_SCRIPT_SCALE.with(|c| c.replace(allow_dyn));
        let prev_used_dyn = USED_DYNAMIC_SCRIPT_SCALE.with(|c| c.replace(false));
        Self {
            prev_root,
            prev_eq,
            prev_allow_dyn,
            prev_used_dyn,
        }
    }
}

impl Drop for RootMathSzGuard {
    fn drop(&mut self) {
        ROOT_MATH_SZ.with(|c| c.set(self.prev_root));
        EQUATION_SZ_HP.with(|c| c.set(self.prev_eq));
        ALLOW_DYNAMIC_SCRIPT_SCALE.with(|c| c.set(self.prev_allow_dyn));
        USED_DYNAMIC_SCRIPT_SCALE.with(|c| c.set(self.prev_used_dyn));
    }
}

fn script_style_fn(scr: Option<&str>) -> Option<&'static str> {
    match scr {
        Some("script") => Some("cal"),
        Some("fraktur") => Some("frak"),
        Some("double-struck") => Some("bb"),
        Some("sans-serif") => Some("sans"),
        Some("monospace") => Some("mono"),
        _ => None,
    }
}

fn highlight_hex(val: &str) -> Option<&'static str> {
    match val {
        "yellow" => Some("#FFFF00"),
        "green" => Some("#00FF00"),
        "cyan" => Some("#00FFFF"),
        "magenta" => Some("#FF00FF"),
        "blue" => Some("#0000FF"),
        "red" => Some("#FF0000"),
        "darkBlue" => Some("#000080"),
        "darkCyan" => Some("#008080"),
        "darkGreen" => Some("#008000"),
        "darkMagenta" => Some("#800080"),
        "darkRed" => Some("#800000"),
        "darkYellow" => Some("#808000"),
        "darkGray" => Some("#808080"),
        "lightGray" => Some("#C0C0C0"),
        "black" => Some("#000000"),
        "white" => Some("#FFFFFF"),
        _ => None,
    }
}

fn run_highlight(run: Node) -> Option<&'static str> {
    child_w(run, "rPr")
        .and_then(|rp| child_w(rp, "highlight"))
        .and_then(|hl| attr_w(hl, "val"))
        .and_then(highlight_hex)
}

fn run_color_hex(run: Node) -> Option<String> {
    let raw = child_w(run, "rPr")
        .and_then(|rp| child_w(rp, "color"))
        .and_then(|c| attr_w(c, "val"))?
        .trim();
    if raw.len() == 6
        && raw.bytes().all(|b| b.is_ascii_hexdigit())
        && !raw.eq_ignore_ascii_case("000000")
    {
        Some(raw.to_ascii_uppercase())
    } else {
        None
    }
}

fn uniform_math_highlight(node: Node) -> Option<&'static str> {
    let mut found: Option<&'static str> = None;
    let mut seen_run = false;
    for r in node.descendants().filter(|n| is_m(*n, "r")) {
        let has_ink = r
            .children()
            .filter(|c| is_m(*c, "t") || is_w(*c, "t"))
            .filter_map(|c| c.text())
            .any(|t| t.chars().any(|ch| !ch.is_whitespace()));
        if !has_ink {
            continue;
        }
        seen_run = true;
        let hl = run_highlight(r)?;
        match found {
            None => found = Some(hl),
            Some(prev) if prev == hl => {}
            Some(_) => return None,
        }
    }
    if seen_run { found } else { None }
}

fn uniform_math_color(node: Node) -> Option<String> {
    let mut found: Option<String> = None;
    let mut seen_run = false;
    for r in node.descendants().filter(|n| is_m(*n, "r")) {
        let has_ink = r
            .children()
            .filter(|c| is_m(*c, "t") || is_w(*c, "t"))
            .filter_map(|c| c.text())
            .any(|t| t.chars().any(|ch| !ch.is_whitespace()));
        if !has_ink {
            continue;
        }
        seen_run = true;
        let col = run_color_hex(r)?;
        match &found {
            None => found = Some(col),
            Some(prev) if *prev == col => {}
            Some(_) => return None,
        }
    }
    if seen_run { found } else { None }
}

fn run_sz_hp(run: Node) -> Option<u32> {
    child_w(run, "rPr")
        .and_then(|rp| child_w(rp, "sz"))
        .and_then(|s| attr_w(s, "val"))?
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|&v| v > 0)
}

fn uniform_math_sz(node: Node) -> Option<u32> {
    let mut found: Option<u32> = None;
    let mut seen_run = false;
    for r in node.descendants().filter(|n| is_m(*n, "r")) {
        let has_ink = r
            .children()
            .filter(|c| is_m(*c, "t") || is_w(*c, "t"))
            .filter_map(|c| c.text())
            .any(|t| t.chars().any(|ch| !ch.is_whitespace()));
        if !has_ink {
            continue;
        }
        seen_run = true;
        let sz = run_sz_hp(r)?;
        match found {
            None => found = Some(sz),
            Some(prev) if prev == sz => {}
            Some(_) => return None,
        }
    }
    if seen_run { found } else { None }
}

/// First explicit non-zero `w:rPr/w:sz` half-point size inside an OMML subtree.
fn first_explicit_math_sz(el: Node) -> Option<u32> {
    for d in el.descendants().filter(|n| is_w(*n, "rPr")) {
        if let Some(sv) = child_w(d, "sz")
            .and_then(|s| attr_w(s, "val"))
            .and_then(|v| v.trim().parse::<u32>().ok())
            .filter(|&v| v > 0)
        {
            return Some(sv);
        }
    }
    None
}

/// First explicit non-zero `w:rPr/w:sz` half-point size inside an OMML subtree,
/// returning `Some(root)` only when at least one visible run has a different explicit size.
fn mixed_math_root_sz(el: Node) -> Option<u32> {
    let root = first_explicit_math_sz(el)?;
    let has_diff = el.descendants().filter(|n| is_m(*n, "r")).any(|r| {
        let has_ink = r
            .children()
            .filter(|c| is_m(*c, "t") || is_w(*c, "t"))
            .filter_map(|c| c.text())
            .any(|t| t.chars().any(|ch| !ch.is_whitespace()));
        has_ink && run_sz_hp(r).is_some_and(|sz| sz != root)
    });
    has_diff.then_some(root)
}

/// MS Word quantizes OpenType MATH script sizes (`73%` in Cambria Math) down to
/// integer half-points (e.g. `12pt -> 8.5pt` vs Typst's `8.76pt`, `10pt -> 7.0pt`
/// vs `7.30pt`). Returns the corrective scale when the rounding shift exceeds 2.5%.
fn word_script_scale(sz_hp: u32) -> Option<f64> {
    if !(12..=48).contains(&sz_hp) {
        return None;
    }
    let word_hp = (sz_hp * 73) / 100;
    let exact_hp = f64::from(sz_hp) * 0.73;
    let ratio = f64::from(word_hp) / exact_hp;
    if (0.90..=0.975).contains(&ratio) {
        Some(ratio)
    } else {
        None
    }
}

fn display_script_size(el: Node, size: Option<u32>) -> Option<u32> {
    let half_points = size?;
    if word_script_scale(half_points).is_none() {
        return size;
    }
    let body_child = el.ancestors()
        .find(|node| node.parent().is_some_and(|parent| is_w(parent, "body")));
    let section = body_child.and_then(|node| {
        node.next_siblings().find_map(|sibling| {
            if is_w(sibling, "sectPr") {
                Some(sibling)
            } else {
                child_w(sibling, "pPr").and_then(|pr| child_w(pr, "sectPr"))
            }
        })
    });
    let has_line_numbers = section
        .and_then(|sect| child_w(sect, "lnNumType"))
        .is_some_and(|props| attr_w(props, "countBy").and_then(|n| n.parse::<u32>().ok()) != Some(0));
    // Keep display line extents in a line-numbered section. Changes in
    // equation height can shift both its numbered baselines and pagination.
    (!has_line_numbers).then_some(half_points)
}

fn apply_word_script_scale_ex(
    arg: String,
    in_frac: bool,
    display: u16,
    is_frac_operand: bool,
) -> String {
    if (is_frac_operand && (in_frac || display & 1 != 0))
        || (in_frac && display & 1 == 0)
        || display & (1 | IN_MATRIX) == (1 | IN_MATRIX)
        || (display & (IN_SCRIPT | IN_SZ_SCALE)) != 0
        || arg.trim().is_empty()
        || arg.starts_with('#')
        || arg.contains("text(size:")
        || !is_safe_math_call_arg(&arg)
    {
        return arg;
    }
    if let Some(sz_hp) = EQUATION_SZ_HP.with(|c| c.get()) {
        let Some(sc) = word_script_scale(sz_hp) else {
            return arg;
        };
        return format!("text(size: #{sc:.3}em, {arg})");
    }
    // Style-inherited equation size: quantize fraction operands and non-quoted
    // math scripts (`sSub`/`sSup`/`sSubSup`/`nary`/`lim`) down to MS Word's integer
    // half-point script size (e.g. 12pt -> 8.5pt, 10pt -> 7.0pt), while keeping
    // quoted upright text subscripts (e.g. `"FSO"`) at native width.
    let trimmed_arg = arg.trim();
    let is_quoted_text_script = !is_frac_operand && trimmed_arg.contains('"');
    if ALLOW_DYNAMIC_SCRIPT_SCALE.with(|c| c.get()) && !is_quoted_text_script {
        USED_DYNAMIC_SCRIPT_SCALE.with(|c| c.set(true));
        return format!("text(size: #(_ws * 1em), {arg})");
    }
    arg
}

fn apply_word_script_scale(arg: String, in_frac: bool, display: u16) -> String {
    apply_word_script_scale_ex(arg, in_frac, display, false)
}

fn spaced_math_op(ch: char) -> Option<(&'static str, &'static str)> {
    match ch {
        '+' => Some(("binary", "+")),
        '-' | '−' | '–' => Some(("binary", "-")),
        '×' => Some(("binary", "times")),
        '·' | '∙' | '⋅' => Some(("binary", "dot.op")),
        '±' => Some(("binary", "plus.minus")),
        '∓' => Some(("binary", "minus.plus")),
        '÷' => Some(("binary", "div")),
        '=' => Some(("relation", "=")),
        '<' => Some(("relation", "<")),
        '>' => Some(("relation", ">")),
        '≤' => Some(("relation", "<=")),
        '≥' => Some(("relation", ">=")),
        '≠' => Some(("relation", "!=")),
        '≈' => Some(("relation", "approx")),
        _ => None,
    }
}

fn uses_math_text_run(text: &str, sty: Option<&str>, normal: bool) -> bool {
    let is_plain_word = sty == Some("p")
        && text.chars().count() >= 2
        && text.chars().all(|c| c.is_alphabetic() || c.is_whitespace());
    let has_math_op_or_sym = text
        .chars()
        .any(|c| sym_map(c).is_some() || spaced_math_op(c).is_some());
    let has_ascii_alpha = text.chars().any(|c| c.is_ascii_alphabetic());
    normal
        || is_plain_word
        || (is_cyrillic_or_word(text) && !(has_ascii_alpha && has_math_op_or_sym))
}

pub(crate) fn has_text_subscript(equation: Node) -> bool {
    equation.descendants().filter(|n| is_m(*n, "sSub")).any(|script| {
        child_m(script, "sub").is_some_and(|sub| {
            sub.children().filter(|n| is_m(*n, "r")).any(|run| {
                let (style, normal, text, _) = extract_math_run(run);
                text.chars().any(char::is_alphabetic)
                    && uses_math_text_run(&text, style, normal)
                    && (normal || style != Some("p") || !is_math_func_word(text.trim()))
            })
        })
    })
}

pub(crate) fn has_lowered_text_subscript(equation: Node) -> bool {
    equation.descendants().filter(|n| is_m(*n, "f")).any(|fraction| {
        let kind = child_m(fraction, "fPr")
            .and_then(|props| child_m(props, "type"))
            .and_then(|kind| attr_m(kind, "val"));
        matches!(kind, None | Some("bar" | "noBar"))
            && child_m(fraction, "den").is_some_and(|den| {
                // A plain math style still uses the math script metrics.
                // Only m:nor switches the subscript to normal text metrics.
                den.descendants().filter(|n| is_m(*n, "sub")).any(|sub| {
                    sub.children().filter(|n| is_m(*n, "r")).any(|run| {
                        let (_, normal, text, _) = extract_math_run(run);
                        normal && text.chars().any(char::is_alphabetic)
                    })
                })
            })
    })
}

pub(crate) fn has_parenthesized_numeric_superscript(equation: Node) -> bool {
    let argument_text = |script, name| {
        let arg = child_m(script, name)?;
        if arg.children().filter(Node::is_element).any(|node| !is_m(node, "r")) {
            return None;
        }
        Some(arg.children().filter_map(|run| child_m(run, "t").and_then(|t| t.text()))
            .collect::<String>())
    };
    let numeric = |value: &str| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
    equation.descendants().filter(|node| is_m(*node, "sSubSup")).any(|script| {
        argument_text(script, "sub").is_some_and(|sub| numeric(&sub))
            && argument_text(script, "sup").is_some_and(|sup| {
                sup.strip_prefix('(').and_then(|inner| inner.strip_suffix(')')).is_some_and(numeric)
            })
    })
}

fn growing_parenthesized_argument<'a, 'input>(node: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    if !is_m(node, "d") {
        return None;
    }
    if let Some(props) = child_m(node, "dPr") {
        let property = |name| child_m(props, name).and_then(|n| attr_m(n, "val"));
        if property("begChr").unwrap_or("(") != "("
            || property("endChr").unwrap_or(")") != ")"
            || matches!(property("grow"), Some("0" | "false" | "off"))
        {
            return None;
        }
    }
    let mut args = node.children().filter(|n| is_m(*n, "e"));
    let arg = args.next()?;
    args.next().is_none().then_some(arg)
}

fn fenced_linear_numerator<'a, 'input>(node: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    let arg = growing_parenthesized_argument(node)?;
    let mut terms = arg.children().filter(|n| n.is_element() && !is_m(*n, "argPr"));
    let numerator = terms.next()?;
    growing_parenthesized_argument(numerator)?;
    let slash = terms.next()?;
    let is_slash = is_m(slash, "r")
        && child_m(slash, "t").and_then(|n| n.text()).is_some_and(|t| t.trim() == "/");
    (is_slash && terms.next().is_some() && has_text_subscript(numerator)).then_some(numerator)
}

pub(crate) fn has_nested_linear_division_fence(equation: Node) -> bool {
    equation.descendants().any(|n| fenced_linear_numerator(n).is_some())
}

/// A lowercase upright label is shaped as text. Its descenders can extend
/// below the nominal inline math slot, including in moderately spaced prose.
pub(crate) fn has_descending_upright_label(equation: Node) -> bool {
    equation.descendants().filter(|n| is_m(*n, "sSub")).any(|script| {
        child_m(script, "sub").is_some_and(|sub| {
            sub.children().filter(|n| is_m(*n, "r")).any(|run| {
                let (style, normal, text, _) = extract_math_run(run);
                !normal && style == Some("p")
                    && uses_math_text_run(&text, style, normal)
                    && text.chars().all(|c| !c.is_alphabetic() || c.is_lowercase())
                    && text.chars().any(|c| matches!(c, 'g' | 'j' | 'p' | 'q' | 'y' | 'р' | 'у' | 'д' | 'ф' | 'ц' | 'щ'))
            })
        })
    })
}

#[cfg(test)]
fn format_math_text(raw: &str, sty: Option<&str>, normal: bool, in_frac: bool) -> String {
    format_math_text_ex(raw, sty, None, normal, in_frac, 0)
}

fn format_math_text_ex(
    raw: &str,
    sty: Option<&str>,
    scr: Option<&str>,
    normal: bool,
    in_frac: bool,
    display: u16,
) -> String {
    let in_eqarr = (display & IN_EQARR) != 0;
    let inline_break =
        !in_frac && !in_eqarr && (display & (1 | IN_SCRIPT)) == 0 && (display & (2 | 16)) != 0;
    if raw.is_empty() {
        return String::new();
    }
    let text: String = raw
        .chars()
        .filter(|c| !matches!(*c, '\u{200b}' | '\u{feff}' | '\u{2061}' | '\u{2062}' | '\u{2063}' | '\u{2064}'))
        .collect();
    if text.is_empty() {
        return String::new();
    }

    // EM QUAD in a math run is one em at the current math style. Typst
    // ignores ordinary source spaces in math, so keep these advances explicit.
    if !normal && text.contains('\u{2001}') {
        return text.split('\u{2001}')
            .map(|part| format_math_text_ex(part, sty, scr, normal, in_frac, display))
            .collect::<Vec<_>>()
            .join(" quad ")
            .trim()
            .to_string();
    }

    // В OMML Word авторы и редакторы часто записывают операторы с явными пробелами:
    // <m:r><m:t xml:space="preserve"> − </m:t></m:r> (как с sty="p", так и без него).
    // Cambria Math рендерит эти пробелы вдобавок к интервалу бинарного/реляционного оператора,
    // а Typst игнорирует ASCII-пробелы и при thin перед '-' превращает минус в унарный.
    if !normal && script_style_fn(scr).is_none() {
        let lead_ch = text.chars().next();
        let trail_ch = text.chars().last();
        let lead_ws = lead_ch.map(|c| c.is_whitespace()).unwrap_or(false);
        let trail_ws = trail_ch.map(|c| c.is_whitespace()).unwrap_or(false);
        if lead_ws || trail_ws {
            let trimmed = text.trim();
            if trimmed.chars().count() == 1 {
                let op_ch = trimmed.chars().next().unwrap();
                if in_frac && op_ch == '×' {
                    return "class(\"normal\", times)".to_string();
                }
                if let Some((cls, tok)) = spaced_math_op(op_ch) {
                    // В Typst подряд идущие weak-пробелы (`thick thick thin`) схлопываются до
                    // max(5/18em) = 0.278em. Для одностороннего trailing NBSP после relation
                    // (напр. `<m:t>=\u{00a0}</m:t>`) Cambria Math добавляет явный NBSP поверх
                    // интервала оператора (~0.67em = 8.0pt при 12pt); одиночный weak-пробел
                    // сохраняет ширину Word и не блокирует переносы строк.
                    let pad = if cls == "relation" {
                        "thick thick thin"
                    } else {
                        "thick thick"
                    };
                    let pre = if lead_ws { format!("{pad} ") } else { String::new() };
                    let post = if trail_ch == Some('\u{00a0}') && !lead_ws && cls == "relation" {
                        " #h(0.67em, weak: true)".to_string()
                    } else if trail_ws {
                        format!(" {pad}")
                    } else {
                        String::new()
                    };
                    return format!("{pre}class(\"{cls}\", {tok}){post}");
                }
            }
        }
    }

    // Сплошной кириллический фрагмент без связки «латинская переменная + математический оператор»
    // (напр. индекс «макс», «общ», «доп» или единицы «= 980,5 н/ч») отдаем строкой;
    // если же в одном <m:t> смешаны латинские переменные, операторы и кириллица
    // (напр. «M ≥ Mдоп», «Pотк ≤ Pдоп»), разбираем посимвольно, чтобы сохранить курсив
    // переменных и переносимые операторы в узких ячейках.
    if script_style_fn(scr).is_none()
        && !(in_eqarr && !normal && text.contains('&'))
        && uses_math_text_run(&text, sty, normal)
    {
        let trimmed = text.trim();
        if !normal && sty == Some("p") && is_math_func_word(trimmed) {
            return format!("op({})", esc_math_str(trimmed));
        }
        // Если кириллический/символьный run без m:nor заканчивается на одиночный '=' (напр. «%С=»
        // перед дробью), выносим '=' как полноценный math-оператор отношения, чтобы Typst добавил
        // стандартный интервал relation и не сливал левую часть с числителем дроби.
        // Не трогаем составные операторы (==, !=, <=, >=, :=).
        if !normal && trimmed.chars().count() > 1 {
            if let Some(raw_prefix) = trimmed.strip_suffix('=') {
                let prefix = raw_prefix.trim_end();
                let is_compound = raw_prefix
                    .chars()
                    .last()
                    .map(|c| matches!(c, '=' | '!' | '<' | '>' | ':' | '≠' | '≤' | '≥'))
                    .unwrap_or(false);
                if !is_compound && !prefix.is_empty() && !prefix.contains('=') {
                    let p_esc = esc_math_str(prefix);
                    let p_fmt = match sty {
                        Some("b") => format!("bold({p_esc})"),
                        Some("bi") => format!("bold(italic({p_esc}))"),
                        _ => p_esc,
                    };
                    return format!("{p_fmt} =");
                }
            }
        }
        let escaped = esc_math_str(&text);
        return match sty {
            Some("b") => format!("bold({escaped})"),
            Some("bi") => format!("bold(italic({escaped}))"),
            _ => escaped,
        };
    }

    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let mut out = String::new();
    let mut i = 0;

    while i < n {
        let ch = chars[i];
        if ch.is_whitespace() {
            let mut j = i;
            while j < n && chars[j].is_whitespace() {
                j += 1;
            }
            let ws_len = j - i;
            let prev_alnum = i > 0 && chars[i - 1].is_alphanumeric();
            let next_alnum = j < n && chars[j].is_alphanumeric();
            if prev_alnum && next_alnum {
                if ws_len == 1 {
                    out.push_str(" thin ");
                } else {
                    let _ = std::fmt::Write::write_fmt(
                        &mut out,
                        format_args!(" #h({:.3}em) ", CAMBRIA_MATH_SPACE_EM * ws_len as f64),
                    );
                }
            } else if j < n && ((i > 0 && ws_len >= 2) || ws_len >= 5) {
                let _ = std::fmt::Write::write_fmt(
                    &mut out,
                    format_args!(" #h({:.3}em) ", CAMBRIA_MATH_SPACE_EM * ws_len as f64),
                );
            } else {
                out.push(' ');
            }
            i = j;
            continue;
        }
        if in_eqarr && !normal && ch == '&' {
            out.push_str(" & ");
            i += 1;
            continue;
        }
        if let Some((cls, tok)) = spaced_math_op(ch) {
            if in_frac && ch == '×' {
                out.push_str(" class(\"normal\", times) ");
                i += 1;
                continue;
            }
            let ws_before = i > 0 && chars[i - 1].is_whitespace();
            let ws_after = i + 1 < n && chars[i + 1].is_whitespace();
            if ws_before || ws_after {
                // Калибровка по Cambria Math MS Word (12pt):
                // relation с пробелами (<=, <, >, =) = 12/18em (thick thick thin) -> 44.6 vs 44.7pt;
                // binary с пробелами (+, -) = 11/18 + 10/18em -> 43.3 vs 43.3pt (V - 0,5).
                let (pad_pre, pad_post) = if cls == "relation" {
                    (" thick thick thin ", " thick thick thin ")
                } else {
                    (" thick thick #h(0.056em) ", " thick thick ")
                };
                if ws_before {
                    out.push_str(pad_pre);
                } else {
                    out.push(' ');
                }
                out.push_str(&format!("class(\"{cls}\", {tok})"));
                if ws_after {
                    out.push_str(pad_post);
                } else {
                    out.push(' ');
                }
                i += 1;
                continue;
            }
        }
        if let Some(sym) = sym_map(ch) {
            out.push(' ');
            // В MS Word (OpenType MATH scriptStyle внутри числителя/знаменателя дроби)
            // бинарные отступы вокруг знака умножения не добавляются (5300×5,6 вместо 5300 × 5,6).
            if in_frac && ch == '×' {
                out.push_str("class(\"normal\", times)");
            } else if matches!(ch, '∫' | '∬' | '∭' | '∮')
                && !in_frac && display & (1 | IN_SCRIPT) == 1
            {
                // A literal integral in a math run uses the run-size glyph.
                // Only a structured n-ary operator grows in display style.
                out.push_str(&format!("class(\"normal\", inline({sym}))"));
            } else if ch == '…'
                && [chars[..i].iter().rfind(|c| !c.is_whitespace()),
                    chars[i + 1..].iter().find(|c| !c.is_whitespace())]
                    .into_iter()
                    .flatten()
                    .any(|&neighbor| matches!(spaced_math_op(neighbor), Some(("binary", _))))
            {
                // In a series joined by operators, Word centers the dots on the math axis.
                out.push_str("class(\"binary\", dots.h.c)");
                // Punctuation suppresses Typst's operator spacing, but the
                // dots still take the right-hand math space before a separator.
                if chars.get(i + 1).is_some_and(|next| matches!(next, ',' | ';')) {
                    out.push_str(" thick");
                }
            } else {
                out.push_str(sym);
            }
            out.push(' ');
            i += 1;
            continue;
        }
        if ch.is_ascii_digit() || ch.is_numeric() && ch.is_ascii() {
            let mut j = i;
            while j < n
                && (chars[j].is_ascii_digit()
                    || ((chars[j] == '.' || chars[j] == ',')
                        && j + 1 < n
                        && chars[j + 1].is_ascii_digit()))
            {
                j += 1;
            }
            let tok: String = chars[i..j].iter().collect();
            let num_expr = if tok.contains(',') {
                esc_math_str(&tok)
            } else {
                tok
            };
            if matches!(sty, Some("b") | Some("bi")) {
                out.push_str(&format!("bold({num_expr})"));
            } else {
                out.push_str(&num_expr);
            }
            i = j;
            continue;
        }
        if ch.is_alphabetic() {
            // Кириллический сегмент внутри смешанного <m:t> (напр. «доп» в «M ≥ Mдоп»)
            // собираем целиком в строковый литерал, чтобы не разрывать слово пробелами.
            if ('\u{0400}'..='\u{04ff}').contains(&ch) {
                let mut j = i;
                while j < n && ('\u{0400}'..='\u{04ff}').contains(&chars[j]) {
                    j += 1;
                }
                let cyr: String = chars[i..j].iter().collect();
                let esc = esc_math_str(&cyr);
                match sty {
                    Some("b") => out.push_str(&format!("bold({esc})")),
                    Some("bi") => out.push_str(&format!("bold(italic({esc}))")),
                    _ => out.push_str(&esc),
                }
                if j < n && (chars[j].is_alphabetic() || chars[j].is_ascii_digit()) {
                    out.push(' ');
                }
                i = j;
                continue;
            }
            if let Some(scr_fn) = script_style_fn(scr) {
                match sty {
                    Some("b") | Some("bi") => out.push_str(&format!("bold({scr_fn}({ch}))")),
                    _ => out.push_str(&format!("{scr_fn}({ch})")),
                }
            } else {
                if sty == Some("p") && ch.is_ascii_alphabetic() {
                    let mut j = i;
                    while j < n && chars[j].is_ascii_alphabetic() {
                        j += 1;
                    }
                    if j - i >= 2 {
                        let word: String = chars[i..j].iter().collect();
                        let mut k = j;
                        while k < n && chars[k].is_ascii_digit() {
                            k += 1;
                        }
                        if k == j && is_math_func_word(&word) {
                            out.push_str(&format!(" op({}) ", esc_math_str(&word)));
                            i = j;
                            continue;
                        }
                        // Составное дефисное слово в sty="p" (напр. all−cause, per-person).
                        let mut end = k;
                        let mut has_hyphen_word = false;
                        if end == j
                            && end + 2 < n
                            && matches!(chars[end], '-' | '−')
                            && chars[end + 1].is_ascii_alphabetic()
                            && chars[end + 2].is_ascii_alphabetic()
                        {
                            let mut m = end + 1;
                            while m < n && chars[m].is_ascii_alphabetic() {
                                m += 1;
                            }
                            end = m;
                            has_hyphen_word = true;
                        }
                        // В sty="p" сливаем аббревиатуры (BER, LPF), буквенно-цифровые коды (GBD2023)
                        // и дефисные текстовые слова (all−cause) в единый литерал.
                        let is_word_lit = k > j
                            || has_hyphen_word
                            || word.chars().all(|c| c.is_ascii_uppercase());
                        if is_word_lit {
                            let tok: String = chars[i..end].iter().collect();
                            out.push_str(&format!(" {} ", esc_math_str(&tok)));
                            i = end;
                            continue;
                        }
                    }
                }
                match sty {
                    // OMML bold is upright. Typst otherwise auto-italicizes letters.
                    Some("b") => out.push_str(&format!("bold(upright({ch}))")),
                    Some("bi") => out.push_str(&format!("bold(italic({ch}))")),
                    Some("p") => out.push_str(&format!("upright({ch})")),
                    _ => out.push(ch),
                }
            }
            if i + 1 < n
                && (chars[i + 1].is_alphabetic()
                    || chars[i + 1].is_ascii_digit()
                    || chars[i + 1] == '.')
            {
                out.push(' ');
            }
            i += 1;
            continue;
        }
        if matches!(
            ch,
            '+' | '-' | '=' | '<' | '>' | ',' | ';' | ':' | '!' | '.' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '/' | '*'
        ) {
            match ch {
                '(' => out.push_str(" class(\"opening\", \"(\") "),
                ')' => out.push_str(" class(\"closing\", \")\") "),
                '[' => out.push_str(" class(\"opening\", \"[\") "),
                ']' => out.push_str(" class(\"closing\", \"]\") "),
                '{' => out.push_str(" class(\"opening\", \"{\") "),
                '}' => out.push_str(" class(\"closing\", \"}\") "),
                '/' => {
                    if inline_break {
                        // Allow inline line breaking after linear division `/`
                        // without adding binary-operator spacing: a script-sized
                        // zero-width binary item emits a break opportunity in
                        // Typst's math run builder while keeping 0pt side spacing.
                        out.push_str(" \\/ script(class(\"binary\", #box())) ");
                    } else {
                        out.push_str(" \\/ ");
                    }
                }
                '|' => {
                    let ws_before = i > 0 && chars[i - 1].is_whitespace();
                    let ws_after = i + 1 < n && chars[i + 1].is_whitespace();
                    if ws_before || ws_after {
                        out.push_str(" bar.v ");
                    } else {
                        out.push_str(" class(\"normal\", bar.v) ");
                    }
                }
                ';' => out.push_str(" class(\"punctuation\", \";\") "),
                ',' => out.push_str(" class(\"punctuation\", \",\") "),
                '.' => out.push_str(" class(\"punctuation\", \".\") "),
                _ => {
                    out.push(' ');
                    out.push(ch);
                    out.push(' ');
                }
            }
            i += 1;
            continue;
        }
        if ch == '~' {
            // ASCII '~' (U+007E) renders as a tight ordinary glyph when adjacent
            // to operands without whitespace (`f~GP(0,k)`), and as a spaced
            // relation (`tilde.op`) when surrounded by explicit spaces (`X ~ N`).
            let ws_before = i > 0 && chars[i - 1].is_whitespace();
            let ws_after = i + 1 < n && chars[i + 1].is_whitespace();
            if ws_before || ws_after {
                out.push_str(" tilde.op ");
            } else {
                out.push_str(" class(\"normal\", \\~) ");
            }
            i += 1;
            continue;
        }
        if ch == '‖' || ch == '∥' {
            let ws_before = i > 0 && chars[i - 1].is_whitespace();
            let ws_after = i + 1 < n && chars[i + 1].is_whitespace();
            if ws_before || ws_after {
                out.push_str(" bar.v.double ");
            } else {
                out.push_str(" class(\"normal\", bar.v.double) ");
            }
            i += 1;
            continue;
        }
        let mut s = [0u8; 4];
        out.push_str(&esc_math_str(ch.encode_utf8(&mut s)));
        i += 1;
    }

    out.trim().to_string()
}

fn extract_math_run<'a>(el: Node<'a, '_>) -> (Option<&'a str>, bool, String, bool) {
    let rpr = child_m(el, "rPr");
    let mut sty: Option<&str> = None;
    let mut normal = false;
    if let Some(rp) = rpr {
        if let Some(s_el) = child_m(rp, "sty") {
            sty = attr_m(s_el, "val");
        }
        normal = math_switch(Some(rp), "nor");
    }
    if sty.is_none() {
        if let Some(wrpr) = child_w(el, "rPr") {
            let b = child_w(wrpr, "b");
            let it = child_w(wrpr, "i");
            let is_b = b
                .map(|n| !matches!(attr_w(n, "val"), Some("0") | Some("false")))
                .unwrap_or(false);
            let is_i = it
                .map(|n| !matches!(attr_w(n, "val"), Some("0") | Some("false")))
                .unwrap_or(false);
            if is_b && is_i {
                sty = Some("bi");
            } else if is_b {
                sty = Some("b");
            }
        }
    }
    let mut txt = String::new();
    for ch in el.children() {
        if is_m(ch, "t") || is_w(ch, "t") {
            if let Some(t) = ch.text() {
                txt.push_str(t);
            }
        } else if is_w(ch, "sym") {
            // ECMA-376 §17.3.3.30: <w:sym w:font="Symbol" w:char="F0B4"/> внутри <m:r>
            // (напр. знаки «×» F0B4 и «≈» F0BB в старых формулах Word/Equation Editor).
            let sfont = attr_w(ch, "font").unwrap_or("");
            if let Some(code) = attr_w(ch, "char").and_then(|s| u32::from_str_radix(s.trim(), 16).ok())
            {
                if sfont.eq_ignore_ascii_case("Symbol")
                    || (sfont.is_empty() && (0xF020..=0xF0FF).contains(&code))
                {
                    if let Some(ch_u) = crate::compiler::symbol_char_map((code & 0xFF) as u8) {
                        txt.push(ch_u);
                    }
                } else if let Some(ch_u) = char::from_u32(code) {
                    if (0xF020..=0xF0FF).contains(&code)
                        || sfont.to_ascii_lowercase().contains("wingding")
                        || sfont.to_ascii_lowercase().contains("webding")
                    {
                        let mut buf = [0u8; 4];
                        let mapped = crate::numbering::clean_bullet(
                            ch_u.encode_utf8(&mut buf),
                            Some(sfont),
                        );
                        txt.push_str(&mapped);
                    } else {
                        txt.push(ch_u);
                    }
                }
            }
        }
    }
    let has_br = el.children().any(|c| is_w(c, "br"));
    (sty, normal, txt, has_br)
}

fn is_spaced_single_op(raw: &str, normal: bool) -> bool {
    if normal {
        return false;
    }
    let lead_ws = raw.chars().next().map(|c| c.is_whitespace()).unwrap_or(false);
    let trail_ws = raw.chars().last().map(|c| c.is_whitespace()).unwrap_or(false);
    if !(lead_ws || trail_ws) {
        return false;
    }
    let trimmed = raw.trim();
    trimmed.chars().count() == 1 && spaced_math_op(trimmed.chars().next().unwrap()).is_some()
}

fn children_math(el: Option<Node>, in_frac: bool, display: u16) -> String {
    let Some(node) = el else {
        return String::new();
    };
    let children: Vec<Node> = node.children().filter(|c| c.is_element()).collect();
    math_sequence(&children, in_frac, display)
}

fn has_authored_math_break(node: Node) -> bool {
    // A break in a script, fraction or other argument is local to that
    // argument. It must not split the containing display equation.
    if !node.parent().is_some_and(|parent| is_m(parent, "oMath")) {
        return false;
    }
    let properties = match node.tag_name().name() {
        "r" => "rPr",
        "box" => "boxPr",
        _ => return false,
    };
    child_m(node, properties).and_then(|pr| child_m(pr, "brk")).is_some()
}

fn extract_math_run_scr<'a>(el: Node<'a, '_>) -> Option<&'a str> {
    child_m(el, "rPr")
        .and_then(|rp| child_m(rp, "scr"))
        .and_then(|se| attr_m(se, "val"))
        .filter(|&v| v != "roman")
}

fn node_first_non_ws_char(node: Node) -> Option<char> {
    let tag = node.tag_name().name();
    let target = match tag {
        "sSup" | "sSub" | "sSubSup" => child_m(node, "e"),
        _ => Some(node),
    };
    target?
        .descendants()
        .find(|n| is_m(*n, "t") || is_w(*n, "t"))
        .and_then(|n| n.text())
        .and_then(|s| s.chars().find(|c| !c.is_whitespace()))
}

fn node_starts_with_digit(node: Node) -> bool {
    node_first_non_ws_char(node).is_some_and(|c| c.is_ascii_digit())
}

fn node_starts_with_alpha(node: Node) -> bool {
    node_first_non_ws_char(node).is_some_and(|c| c.is_alphabetic())
}

fn is_safe_math_call_arg(s: &str) -> bool {
    let mut depth = 0i32;
    let mut in_str = false;
    let mut esc = false;
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '(' | '[' => depth += 1,
            ')' | ']' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            // An escaped division slash is a single math token. A bare
            // backslash at this level can end the current equation row.
            '\\' if chars.peek() == Some(&'/') => {
                chars.next();
            }
            ',' | ';' | ':' | '\\' if depth == 0 => return false,
            _ => {}
        }
    }
    !in_str && depth == 0
}

fn math_sequence(children: &[Node], in_frac: bool, display: u16) -> String {
    let in_eqarr = (display & IN_EQARR) != 0;
    let mut parts: Vec<String> = Vec::new();
    let mut idx = 0usize;
    while idx < children.len() {
        let ch = children[idx];
        // Частичная подсветка w:highlight внутри формулы (если не подсвечена вся формула целиком):
        // группируем подряд идущие элементы с одинаковым highlight, чтобы фон был сплошным.
        if (display & IN_HIGHLIGHT) == 0 && !in_eqarr {
            if let Some(hl) = uniform_math_highlight(ch) {
                let mut end = idx + 1;
                while end < children.len() && uniform_math_highlight(children[end]) == Some(hl) {
                    end += 1;
                }
                let has_display_node = children[idx..end].iter().any(|node| {
                    node.descendants().any(|n| {
                        n.tag_name().namespace() == Some(M_NS)
                            && matches!(
                                n.tag_name().name(),
                                "f" | "nary" | "m" | "eqArr" | "rad" | "limLow" | "limUpp"
                            )
                    })
                });
                let sub = math_sequence(&children[idx..end], in_frac, display | IN_HIGHLIGHT);
                if !sub.is_empty() {
                    let wrapped = if (display & IN_SCRIPT) != 0 && in_frac {
                        format!("#box(fill: rgb(\"{hl}\"))[$sscript({sub})$]")
                    } else if (display & IN_SCRIPT) != 0 || (in_frac && (display & 1) == 0) {
                        format!("#box(fill: rgb(\"{hl}\"))[$script({sub})$]")
                    } else if (display & 1) != 0 && !in_frac && has_display_node {
                        format!("#box(fill: rgb(\"{hl}\"))[$display({sub})$]")
                    } else {
                        format!("#box(fill: rgb(\"{hl}\"))[${sub}$]")
                    };
                    parts.push(wrapped);
                }
                idx = end;
                continue;
            }
        }
        // Частичный цвет w:color внутри разноцветной формулы (если вся формула не одного цвета):
        // оборачиваем подряд идущие элементы одного цвета через нативный `text(fill: rgb(...), ...)`,
        // который работает прямо в math-контексте без вложенного `$...$` и сохраняет MathSize/spacing.
        if (display & IN_COLOR) == 0
            && !in_eqarr
            && !(display & 1 != 0 && has_authored_math_break(ch))
            && !ch.descendants().any(|n| is_w(n, "br"))
        {
            if let Some(col) = uniform_math_color(ch) {
                let mut end = idx + 1;
                while end < children.len()
                    && !(display & 1 != 0 && has_authored_math_break(children[end]))
                    && !children[end].descendants().any(|n| is_w(n, "br"))
                    && uniform_math_color(children[end]).as_deref() == Some(col.as_str())
                {
                    end += 1;
                }
                let sub = math_sequence(&children[idx..end], in_frac, display | IN_COLOR);
                if !sub.is_empty() && !sub.contains('\\') {
                    if is_safe_math_call_arg(&sub) {
                        parts.push(format!("text(fill: #rgb(\"#{col}\"), {sub})"));
                    } else {
                        parts.push(format!("#text(fill: rgb(\"#{col}\"))[${sub}$]"));
                    }
                    idx = end;
                    continue;
                }
            }
        }
        // Mixed explicit `<w:sz>` within the same `<m:oMath>`: scale contiguous uniformly-sized
        // sub-expressions relative to the equation's root size using native math `text(size: ...)`
        // so display/inline/script style and math spacing are preserved.
        if (display & IN_SZ_SCALE) == 0
            && !in_eqarr
            && !(display & 1 != 0 && has_authored_math_break(ch))
            && !ch.descendants().any(|n| is_w(n, "br"))
        {
            if let Some(root_sz) = ROOT_MATH_SZ.with(|c| c.get()) {
                if let Some(sz) = uniform_math_sz(ch) {
                    if sz != root_sz {
                        let ratio = f64::from(sz) / f64::from(root_sz);
                        if (0.50..=2.00).contains(&ratio) && (ratio - 1.0).abs() >= 0.02 {
                            let mut end = idx + 1;
                            while end < children.len()
                                && !(display & 1 != 0 && has_authored_math_break(children[end]))
                                && !children[end].descendants().any(|n| is_w(n, "br"))
                                && uniform_math_sz(children[end]) == Some(sz)
                            {
                                end += 1;
                            }
                            let sub =
                                math_sequence(&children[idx..end], in_frac, display | IN_SZ_SCALE);
                            if !sub.is_empty() && !sub.contains('\\') && is_safe_math_call_arg(&sub)
                            {
                                parts.push(format!("text(size: #{ratio:.3}em, {sub})"));
                                idx = end;
                                continue;
                            }
                        }
                    }
                }
            }
        }
        // OMML breaks before the marked run or box. A break at the start of
        // an array row needs no additional line.
        if display & 1 != 0 && has_authored_math_break(ch)
            && parts.last().is_some_and(|part: &String| !part.ends_with("\\"))
        {
            parts.push("\\".to_string());
        }
        // Две соседние матрицы <m:m> подряд (напр. столбцы матрицы, собранной из 1-колоночных <m:m>)
        // в Word разделены стандартным межколоночным интервалом (1em).
        if idx > 0 && is_m(ch, "m") && is_m(children[idx - 1], "m") {
            parts.push("quad".to_string());
        }
        if ch.tag_name().name() == "r" {
            let (sty, normal, mut txt, mut has_br) = extract_math_run(ch);
            let scr = extract_math_run_scr(ch);
            let hl = run_highlight(ch);
            let col = run_color_hex(ch);
            let rsz = run_sz_hp(ch);
            // В OOXML Word часто дробит числа и выражения на несколько смежных <m:r>
            // из-за истории правок (rsidR), напр. <m:r>45</m:r><m:r>5</m:r><m:r>00×</m:r><m:r>3,45</m:r>
            // или <m:r>=</m:r><m:r>980,5</m:r><m:r> н/ч</m:r>. Склеиваем смежные <m:r>
            // с одинаковыми свойствами (sty, scr, normal, hl, col), не содержащие латинских переменных
            // и отдельных операторов с пробелами.
            let mut can_merge = !has_br
                && scr.is_none()
                && !txt.is_empty()
                && txt.chars().any(|c| !c.is_whitespace())
                && !txt.chars().any(|c| c.is_ascii_alphabetic())
                && !is_spaced_single_op(&txt, normal);
            while can_merge && idx + 1 < children.len() && children[idx + 1].tag_name().name() == "r"
            {
                let (ns, nn, ntxt, nbr) = extract_math_run(children[idx + 1]);
                let nscr = extract_math_run_scr(children[idx + 1]);
                let nhl = run_highlight(children[idx + 1]);
                let ncol = run_color_hex(children[idx + 1]);
                let nsz = run_sz_hp(children[idx + 1]);
                if !(display & 1 != 0 && has_authored_math_break(children[idx + 1]))
                    && ns == sty
                    && nscr == scr
                    && nn == normal
                    && nhl == hl
                    && ncol == col
                    && nsz == rsz
                    && !ntxt.is_empty()
                    && !ntxt.chars().any(|c| c.is_ascii_alphabetic())
                    && !is_spaced_single_op(&ntxt, nn)
                {
                    txt.push_str(&ntxt);
                    has_br = nbr;
                    idx += 1;
                    if has_br {
                        can_merge = false;
                    }
                } else {
                    break;
                }
            }
            let is_ws_only_run = !has_br
                && !txt.is_empty()
                && txt.chars().all(|c| c.is_whitespace() && c != '\u{2001}');
            if is_ws_only_run {
                let ws_count = txt.chars().count();
                let is_op_neighbor = |node: Node| -> bool {
                    if !is_m(node, "r") {
                        return false;
                    }
                    let t = iter_text(node);
                    let tr = t.trim();
                    tr.chars().count() == 1
                        && tr
                            .chars()
                            .next()
                            .is_some_and(|c| spaced_math_op(c).is_some())
                };
                if !parts.is_empty()
                    && idx + 1 < children.len()
                    && !(idx > 0 && is_op_neighbor(children[idx - 1]))
                    && !is_op_neighbor(children[idx + 1])
                {
                    if ws_count == 1 {
                        parts.push("thin".to_string());
                    } else {
                        // An upright blank run after punctuation in a display
                        // separates expressions in full math quads.
                        let separates_expressions = display & 1 != 0
                            && !in_frac
                            && !normal
                            && sty == Some("p")
                            && txt.bytes().all(|byte| byte == b' ')
                            && idx.checked_sub(1).is_some_and(|prev| {
                                is_m(children[prev], "r")
                                    && iter_text(children[prev]).trim_end().ends_with([',', ';'])
                            });
                        let advance = if separates_expressions { 1.0 } else { CAMBRIA_MATH_SPACE_EM };
                        parts.push(format!("#h({:.3}em)", advance * ws_count as f64));
                    }
                }
                idx += 1;
                continue;
            }
            let trailing_ws_count = txt.chars().rev().take_while(|c| *c == ' ').count();
            let trailing_multi_space = !normal
                && !has_br
                && !is_spaced_single_op(&txt, normal)
                && trailing_ws_count >= 2
                && idx + 1 < children.len();
            let trailing_after_digit = !normal
                && !has_br
                && !is_spaced_single_op(&txt, normal)
                && !trailing_multi_space
                && txt.ends_with(' ')
                && txt
                    .trim_end()
                    .chars()
                    .last()
                    .is_some_and(|c| c.is_ascii_digit())
                && idx + 1 < children.len();
            let trailing_num_space =
                trailing_after_digit && node_starts_with_digit(children[idx + 1]);
            let trailing_num_alpha_space =
                trailing_after_digit && !trailing_num_space && node_starts_with_alpha(children[idx + 1]);
            let p = if has_br {
                let formatted = if txt.is_empty() {
                    String::new()
                } else {
                    format_math_text_ex(&txt, sty, scr, normal, in_frac, display)
                };
                if display & 1 != 0 {
                    if formatted.is_empty() {
                        "\\".to_string()
                    } else {
                        format!("{formatted} \\")
                    }
                } else {
                    formatted
                }
            } else {
                format_math_text_ex(&txt, sty, scr, normal, in_frac, display)
            };
            if !p.is_empty() {
                parts.push(p);
                if trailing_multi_space {
                    parts.push(format!(
                        "#h({:.3}em)",
                        CAMBRIA_MATH_SPACE_EM * trailing_ws_count as f64
                    ));
                } else if trailing_num_space {
                    parts.push("med".to_string());
                } else if trailing_num_alpha_space {
                    parts.push("thin".to_string());
                }
            }
            idx += 1;
            continue;
        }
        let p = convert_node(ch, in_frac, display);
        if !p.is_empty() {
            parts.push(p);
        }
        idx += 1;
    }
    parts.join(" ")
}

fn node_has_tall_math(node: Option<Node>) -> bool {
    let Some(n) = node else {
        return false;
    };
    n.descendants().any(|d| {
        d.tag_name().namespace() == Some(M_NS)
            && matches!(d.tag_name().name(), "f" | "nary" | "rad" | "m" | "eqArr")
    })
}

fn is_single_letter_argument(node: Option<Node>) -> bool {
    let Some(node) = node else {
        return false;
    };
    let text = iter_text(node);
    let mut letters = text.trim().chars();
    letters.next().is_some_and(char::is_alphabetic)
        && letters.next().is_none()
        && node.children().filter(Node::is_element)
            .all(|n| is_m(n, "r") || is_m(n, "argPr") || is_m(n, "ctrlPr"))
}

fn is_split_compound_exponent(node: Option<Node>) -> bool {
    let Some(node) = node else {
        return false;
    };
    let runs = node.children().filter(|n| is_m(*n, "r") && !iter_text(*n).trim().is_empty());
    if runs.take(2).count() < 2 {
        return false;
    }
    let text = iter_text(node);
    let terms: Vec<char> = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    terms.first().is_some_and(|ch| ch.is_alphanumeric())
        && terms.last().is_some_and(|ch| ch.is_alphanumeric())
        && terms.windows(3).any(|part| {
            part[0].is_alphanumeric() && spaced_math_op(part[1]).is_some()
                && part[2].is_alphanumeric()
        })
        && node.children().filter(Node::is_element)
            .all(|n| is_m(n, "r") || is_m(n, "argPr") || is_m(n, "ctrlPr"))
}

fn split_script_base(
    e_node: Option<Node>,
    in_frac: bool,
    display: u16,
    script_has_tall: bool,
) -> (String, String) {
    let Some(node) = e_node else {
        return (String::new(), String::new());
    };
    let children: Vec<Node> = node
        .children()
        .filter(|c| c.is_element() && !is_m(*c, "argPr") && !is_m(*c, "ctrlPr"))
        .collect();
    // Single non-growing delimiter `<m:d>` (no tall children inside) renders ordinary
    // unstretched parentheses in MS Word. Attach an ordinary (non-tall) script directly to
    // the closing glyph so Typst keeps text-like `superscript_shift_up` instead of lifting
    // the script via composite-frame `ascent - superscript_baseline_drop_max`.
    if !script_has_tall && children.len() == 1 && is_m(children[0], "d") {
        let d_el = children[0];
        let mut beg = "(";
        let mut end = ")";
        if let Some(dpr) = child_m(d_el, "dPr") {
            if let Some(be) = child_m(dpr, "begChr") {
                beg = attr_m(be, "val").unwrap_or("(");
            }
            if let Some(ee) = child_m(dpr, "endChr") {
                end = attr_m(ee, "val").unwrap_or(")");
            }
        }
        let e_nodes: Vec<Node> = d_el.children().filter(|c| is_m(*c, "e")).collect();
        let has_tall = ["m", "eqArr", "nary", "rad"]
            .iter()
            .any(|t| desc_ns(d_el, M_NS, t).is_some())
            || d_el.descendants().any(|n| {
                is_m(n, "f")
                    && !matches!(
                        child_m(n, "fPr")
                            .and_then(|fp| child_m(fp, "type"))
                            .and_then(|te| attr_m(te, "val")),
                        Some("lin") | Some("skw")
                    )
            });
        let has_elevated_inner = ["sSup", "sSubSup", "limUpp", "acc", "bar"]
            .iter()
            .any(|t| desc_ns(d_el, M_NS, t).is_some());
        let nested_linear_fence = (display & 32) != 0
            && (fenced_linear_numerator(d_el).is_some()
                || d_el
                    .parent()
                    .and_then(|n| n.parent())
                    .and_then(fenced_linear_numerator)
                    == Some(d_el));
        if !has_tall
            && ((display & IN_HIGHLIGHT) != 0 || uniform_math_highlight(d_el).is_none())
            && !has_elevated_inner
            && !nested_linear_fence
            && e_nodes.len() == 1
            && matches!(beg, "(" | "[")
            && matches!(end, ")" | "]")
        {
            let inner_disp = display & !IN_EQARR;
            let inner = children_math(Some(e_nodes[0]), in_frac, inner_disp);
            let prefix = format!("class(\"opening\", \"{beg}\") {inner}");
            let base = format!("class(\"closing\", \"{end}\")");
            return (prefix, base);
        }
    }
    let has_tall_prefix = children.len() >= 2
        && children[..children.len() - 1]
            .iter()
            .any(|n| matches!(n.tag_name().name(), "f" | "nary" | "rad" | "m" | "eqArr" | "d"));
    let has_elevated_prefix = has_tall_prefix
        || (children.len() >= 2
            && children[..children.len() - 1].iter().any(|n| {
                matches!(
                    n.tag_name().name(),
                    "sSub" | "sSup" | "sSubSup" | "limLow" | "limUpp" | "acc" | "bar"
                )
            }));
    if has_elevated_prefix {
        let last = *children.last().unwrap();
        let last_tag = last.tag_name().name();
        if last_tag == "r" {
            let (sty, normal, txt, has_br) = extract_math_run(last);
            let scr = extract_math_run_scr(last);
            let trimmed_end = txt.trim_end();
            let last_ch = trimmed_end.chars().last();
            // A literal closing fence run `<m:r>)</m:r>` (unlike `<m:d>`) does not stretch to
            // match preceding fractions or scripts in MS Word; attaching an ordinary script to
            // that literal character keeps it at normal glyph height, whereas a tall script
            // (e.g. a fraction exponent) still clears the full base height.
            let is_literal_closing =
                !script_has_tall && last_ch.is_some_and(|c| matches!(c, ')' | ']' | '}'));
            let is_other_closing = last_ch.is_some_and(|c| {
                matches!(c, '|' | '‖' | '⟩' | '⌋' | '⌉')
            });
            let split_alnum = has_tall_prefix
                && last_ch.is_some_and(|c| c.is_alphanumeric())
                && !is_literal_closing
                && !is_other_closing;
            // Splitting a run into raw atoms would drop its background.
            if !normal
                && !has_br
                && ((display & IN_HIGHLIGHT) != 0 || run_highlight(last).is_none())
                && (split_alnum || is_literal_closing)
            {
                let prefix_head = math_sequence(&children[..children.len() - 1], in_frac, display);
                let mut chars: Vec<char> = trimmed_end.chars().collect();
                let atom_ch = chars.pop().unwrap();
                let rest: String = chars.into_iter().collect();
                let rest_s = if rest.is_empty() {
                    String::new()
                } else {
                    format_math_text_ex(&rest, sty, scr, normal, in_frac, display & !(2 | 16))
                };
                let mut atom_buf = [0u8; 4];
                let atom_s = format_math_text_ex(
                    atom_ch.encode_utf8(&mut atom_buf),
                    sty,
                    scr,
                    normal,
                    in_frac,
                    display & !(2 | 16 | IN_EQARR),
                );
                let mut prefix_parts = Vec::new();
                if !prefix_head.is_empty() {
                    prefix_parts.push(prefix_head);
                }
                if !rest_s.is_empty() {
                    prefix_parts.push(rest_s);
                }
                return (prefix_parts.join(" "), atom_s);
            }
        } else if has_tall_prefix && matches!(last_tag, "sSub" | "sSup" | "sSubSup" | "acc" | "bar") {
            let prefix = math_sequence(&children[..children.len() - 1], in_frac, display);
            let base = if (display & IN_HIGHLIGHT) == 0 && uniform_math_highlight(last).is_some() {
                math_sequence(&[last], in_frac, display & !IN_EQARR)
            } else {
                convert_node(last, in_frac, display & !IN_EQARR)
            };
            return (prefix, base);
        }
    }
    (String::new(), children_math(Some(node), in_frac, display & !IN_EQARR))
}

/// Open substitutes can draw a diagonal or hook beyond the Cambria advance
/// used for an italic capital. Give the first digit of its index clearance
/// only in display equations so inline paragraph line breaks stay unchanged.
fn clear_numeric_subscript(
    base: Option<Node>,
    sub: Option<Node>,
    script: String,
    display: u16,
) -> String {
    if (display & 1) == 0 {
        return script;
    }
    let Some(base) = base else {
        return script;
    };
    if !node_first_non_ws_char(base).is_some_and(|ch| ch.is_ascii_uppercase())
        || !sub.is_some_and(node_starts_with_digit)
        || !is_single_letter_argument(Some(base))
    {
        return script;
    }
    let Some(run) = child_m(base, "r") else {
        return script;
    };
    let (style, normal, _, _) = extract_math_run(run);
    if normal
        || !matches!(style, None | Some("i" | "bi"))
        || !crate::metrics::is_pure_rust()
        || ["Cambria Math", "STIX Two Math", "Libertinus Math"]
            .into_iter()
            .any(crate::metrics::has_exact_font)
    {
        return script;
    }
    format!("#h(0.15em) {script}")
}

fn wrap_arg(expr: &str) -> &str {
    let e = expr.trim();
    if e.is_empty() {
        "\"\""
    } else {
        e
    }
}

/// ECMA-376 §22.1.2.99-101: explicit `<m:sSub>`, `<m:sSup>`, and `<m:sSubSup>`
/// place scripts to the side of the base rather than above/below it. In Typst
/// display math, large operator symbols (e.g. `sum`, `product`) default to
/// under/over limits unless wrapped in `scripts(...)`. Also render a bare
/// large-operator run in `inline(...)` so it matches Word's run size rather
/// than an enlarged `<m:nary>` operator.
fn wrap_script_base(expr: &str) -> String {
    let e = wrap_arg(expr);
    if matches!(
        e,
        "sum" | "product" | "product.co" | "union.big" | "inter.big" | "or.big" | "and.big"
    ) {
        // Explicit `<m:sSub>`/`<m:sSup>` on a bare operator run is not `<m:nary>`:
        // mark it `normal` so Typst does not add extra MathClass::Large operator padding
        // after the side script.
        format!("scripts(class(\"normal\", inline({e})))")
    } else {
        e.to_string()
    }
}

pub fn convert_node(el: Node, in_frac: bool, display: u16) -> String {
    let tag = el.tag_name().name();

    if matches!(
        tag,
        "oMath" | "e" | "num" | "den" | "sub" | "sup" | "deg" | "lim" | "fName"
    ) {
        return children_math(Some(el), in_frac, display);
    }

    if tag == "r" {
        let (sty, normal, txt, has_br) = extract_math_run(el);
        let scr = extract_math_run_scr(el);
        if has_br {
            let formatted = if txt.is_empty() {
                String::new()
            } else {
                format_math_text_ex(&txt, sty, scr, normal, in_frac, display)
            };
            if display & 1 != 0 {
                return if formatted.is_empty() {
                    "\\".to_string()
                } else {
                    format!("{formatted} \\")
                };
            }
            return formatted;
        }
        return format_math_text_ex(&txt, sty, scr, normal, in_frac, display);
    }

    if tag == "f" {
        let ftype = child_m(el, "fPr")
            .and_then(|fp| child_m(fp, "type"))
            .and_then(|te| attr_m(te, "val"));
        let ctrl_sz = child_m(el, "fPr")
            .and_then(|fp| child_m(fp, "ctrlPr"))
            .and_then(|cp| child_w(cp, "rPr"))
            .and_then(|rp| child_w(rp, "sz"))
            .and_then(|s| attr_w(s, "val"))
            .and_then(|v| v.parse::<f64>().ok());
        let branch_scale = |branch_opt: Option<Node>| -> Option<f64> {
            let base_sz = ctrl_sz?;
            if base_sz <= 0.0 {
                return None;
            }
            let branch = branch_opt?;
            let runs: Vec<Node> = branch.children().filter(|c| is_m(*c, "r")).collect();
            if runs.is_empty()
                || branch
                    .children()
                    .any(|c| c.is_element() && !is_m(c, "r") && !is_m(c, "argPr") && !is_m(c, "ctrlPr"))
            {
                return None;
            }
            let mut b_sz: Option<f64> = None;
            for r in runs {
                let rpr = child_w(r, "rPr")?;
                let sz_v = child_w(rpr, "sz")
                    .or_else(|| child_w(rpr, "szCs"))
                    .and_then(|s| attr_w(s, "val"))
                    .and_then(|v| v.parse::<f64>().ok())?;
                match b_sz {
                    None => b_sz = Some(sz_v),
                    Some(prev) if (prev - sz_v).abs() < 0.01 => {}
                    Some(_) => return None,
                }
            }
            let ratio = b_sz? / base_sz;
            if (0.50..=0.96).contains(&ratio) {
                Some(ratio)
            } else {
                None
            }
        };
        let num_node = child_m(el, "num");
        let den_node = child_m(el, "den");
        let frac_disp = if in_frac {
            display & !(IN_EQARR | 1)
        } else {
            display & !IN_EQARR
        };
        let mut num_s = children_math(num_node, true, frac_disp);
        let mut den_s = children_math(den_node, true, frac_disp);
        let has_root_sz_scaling = ROOT_MATH_SZ.with(|c| c.get().is_some());
        if !num_s.is_empty() && !has_root_sz_scaling {
            if let Some(sc) = branch_scale(num_node) {
                num_s = format!("#text(size: {sc:.3}em)[${num_s}$]");
            }
        }
        if !den_s.is_empty() && !has_root_sz_scaling {
            if let Some(sc) = branch_scale(den_node) {
                den_s = format!("#text(size: {sc:.3}em)[${den_s}$]");
            }
        }
        if !matches!(ftype, Some("lin") | Some("skw") | Some("noBar")) {
            num_s = apply_word_script_scale_ex(num_s, in_frac, display, true);
            den_s = apply_word_script_scale_ex(den_s, in_frac, display, true);
        }
        let num = if num_s.is_empty() { "\"\"" } else { &num_s };
        let den = if den_s.is_empty() { "\"\"" } else { &den_s };
        return match ftype {
            Some("lin") => {
                // A linear fraction has no operator gaps around its fraction slash.
                // Keep the slash in the active math size inside scripts and fractions.
                let slash = if in_frac || display & IN_SCRIPT != 0 {
                    r#"text(baseline: #(-0.04em), "⁄")"#
                } else {
                    // Word raises the slash by about 0.04 em. Preserve extra line
                    // clearance around the raised glyph in full-size fractions.
                    "#box(inset: (y: 0.04em))[#move(dy: -0.04em)[$ ⁄ $]]"
                };
                format!("{num} #h(0em) {slash} #h(0em) {den}")
            }
            Some("skw") => format!("{num} \\/ {den}"),
            // ECMA-376 §22.1.2.36: m:f type="noBar" — стек без черты и БЕЗ собственных скобок
            // (скобки при наличии задает внешний <m:d>; если его нет, рендерим чистый стек).
            Some("noBar") => format!("mat(delim: #none, row-gap: #0.20em, {num}; {den})"),
            _ => {
                // В MS Word внутри выносной многоэтажной дроби (<m:oMathPara>)
                // числитель и знаменатель вложенной дроби первого уровня сохраняют
                // полный text-кегль (100%), а компактные сдвиги черты обеспечивает
                // `typst-layout::math::fraction` при `fraction_depth > 0`.
                if in_frac && (display & 1) != 0 {
                    format!("display(frac({num}, {den}))")
                } else {
                    format!("frac({num}, {den})")
                }
            }
        };
    }

    if tag == "rad" {
        let deg = children_math(child_m(el, "deg"), in_frac, display | IN_SCRIPT);
        let body_s = children_math(child_m(el, "e"), in_frac, display);
        let body = if body_s.is_empty() { "\"\"" } else { &body_s };
        if !deg.trim().is_empty() && !math_switch(child_m(el, "radPr"), "degHide") {
            return format!("root({deg}, {body})");
        }
        return format!("sqrt({body})");
    }

    let inner_disp = display & !IN_EQARR;
    let script_disp = (inner_disp & !1) | IN_SCRIPT;

    if tag == "sSup" {
        let sup_node = child_m(el, "sup");
        let (prefix, base_s) =
            split_script_base(child_m(el, "e"), in_frac, display, node_has_tall_math(sup_node));
        let sup_s = apply_word_script_scale(
            children_math(sup_node, in_frac, script_disp),
            in_frac,
            display,
        );
        let att = if sup_s.trim().is_empty() {
            wrap_script_base(&base_s)
        } else {
            format!("attach({}, t: {})", wrap_script_base(&base_s), wrap_arg(&sup_s))
        };
        return if prefix.is_empty() { att } else { format!("{prefix} {att}") };
    }

    if tag == "sSub" {
        let sub_node = child_m(el, "sub");
        let (prefix, base_s) =
            split_script_base(child_m(el, "e"), in_frac, display, node_has_tall_math(sub_node));
        let sub_s = apply_word_script_scale(
            children_math(sub_node, in_frac, script_disp),
            in_frac,
            display,
        );
        let sub_s = clear_numeric_subscript(child_m(el, "e"), sub_node, sub_s, display);
        let att = if sub_s.trim().is_empty() {
            wrap_script_base(&base_s)
        } else {
            format!("attach({}, b: {})", wrap_script_base(&base_s), wrap_arg(&sub_s))
        };
        return if prefix.is_empty() { att } else { format!("{prefix} {att}") };
    }

    if tag == "sSubSup" {
        let sub_node = child_m(el, "sub");
        let sup_node = child_m(el, "sup");
        let tall_script = node_has_tall_math(sub_node) || node_has_tall_math(sup_node);
        let (prefix, base_s) = split_script_base(child_m(el, "e"), in_frac, display, tall_script);
        let sub_s = apply_word_script_scale(
            children_math(sub_node, in_frac, script_disp),
            in_frac,
            display,
        );
        let sup_s = apply_word_script_scale(
            children_math(sup_node, in_frac, script_disp),
            in_frac,
            display,
        );
        // Word clears the italic base beneath a compound exponent split
        // across runs. The lower index fits in the space reserved by the
        // exponent, so ordinary single-run powers can keep their math kern.
        let sub_s = if is_single_letter_argument(child_m(el, "e"))
            && is_single_letter_argument(sub_node)
            && is_split_compound_exponent(sup_node)
        {
            format!("#h(0.20em) {sub_s}")
        } else {
            clear_numeric_subscript(child_m(el, "e"), sub_node, sub_s, display)
        };
        let att = match (sub_s.trim().is_empty(), sup_s.trim().is_empty()) {
            (true, true) => wrap_script_base(&base_s),
            (true, false) => {
                format!("attach({}, t: {})", wrap_script_base(&base_s), wrap_arg(&sup_s))
            }
            (false, true) => {
                format!("attach({}, b: {})", wrap_script_base(&base_s), wrap_arg(&sub_s))
            }
            (false, false) => format!(
                "attach({}, b: {}, t: {})",
                wrap_script_base(&base_s),
                wrap_arg(&sub_s),
                wrap_arg(&sup_s)
            ),
        };
        return if prefix.is_empty() { att } else { format!("{prefix} {att}") };
    }

    if tag == "sPre" {
        let base_s = children_math(child_m(el, "e"), in_frac, display);
        let sub_s = children_math(child_m(el, "sub"), in_frac, script_disp);
        let sup_s = children_math(child_m(el, "sup"), in_frac, script_disp);
        let mut args = Vec::new();
        if !sub_s.trim().is_empty() {
            args.push(format!("bl: {}", wrap_arg(&sub_s)));
        }
        if !sup_s.trim().is_empty() {
            args.push(format!("tl: {}", wrap_arg(&sup_s)));
        }
        if args.is_empty() {
            return if base_s.is_empty() {
                "\"\"".to_string()
            } else {
                base_s
            };
        }
        return format!("attach({}, {})", wrap_arg(&base_s), args.join(", "));
    }

    if tag == "nary" {
        let npr = child_m(el, "naryPr");
        let mut ch = "∫";
        let mut lim_loc: Option<&str> = None;
        let mut grow_on = false;
        if let Some(np) = npr {
            if let Some(v) = child_m(np, "chr").and_then(|c| attr_m(c, "val")) {
                if !v.is_empty() {
                    ch = v;
                }
            }
            if let Some(v) = child_m(np, "limLoc").and_then(|c| attr_m(c, "val")) {
                if !v.is_empty() {
                    lim_loc = Some(v);
                }
            }
            grow_on = math_switch(npr, "grow");
        }
        // По спецификации OpenType MATH / MS Word:
        // - в inline-формулах ((display & 1) == 0) и внутри дробей (in_frac) без явного m:grow="1"
        // пределы n-арных операторов (∑, ∏, ∫) размещаются сбоку (subSup);
        // - в выносных/пронумерованных формулах ((display & 1) == 1) вне дроби и при явном
        // <m:limLoc m:val="undOvr"/> + <m:grow m:val="1"/> — сверху-снизу (undOvr).
        let loc = if in_frac {
            if lim_loc == Some("undOvr") && grow_on {
                "undOvr"
            } else {
                "subSup"
            }
        } else if (display & 1) == 0 {
            "subSup"
        } else {
            lim_loc.unwrap_or_else(|| {
                if matches!(ch, "∫" | "∬" | "∭" | "∮") {
                    "subSup"
                } else {
                    "undOvr"
                }
            })
        };
        let op = nary_map(ch)
            .map(|s| s.to_string())
            .unwrap_or_else(|| esc_math_str(ch));
        let limit = |argument, hidden| {
            if math_switch(npr, hidden) {
                String::new()
            } else {
                children_math(child_m(el, argument), in_frac, display | IN_SCRIPT)
            }
        };
        let sub_s = apply_word_script_scale(limit("sub", "subHide"), in_frac, display);
        let sup_s = apply_word_script_scale(limit("sup", "supHide"), in_frac, display);
        let operand = child_m(el, "e");
        let body = children_math(operand, in_frac, display);
        let op = if grow_on && loc == "subSup" && !in_frac && display & 1 == 0 && body.trim().is_empty() {
            // With an empty operand the growing inline operator fits in the
            // script size, while its side limits keep their own script size.
            let compact = apply_word_script_scale(op, in_frac, display);
            format!("script({compact})")
        } else if grow_on && loc == "subSup" && ch == "∑" && !in_frac
            && el.parent().is_some_and(|parent| is_m(parent, "oMath"))
            && let Some(operand) = operand
        {
            let mut objects = operand.children().filter(|n| n.is_element() && !is_m(*n, "argPr"));
            let fence = objects.next().filter(|n| is_m(*n, "d") && objects.next().is_none());
            let stacked = operand.descendants().any(|n| is_m(n, "limUpp") || is_m(n, "limLow"));
            let sizing_body = if let Some(fence) = fence {
                // Size to the operand before fitting its outer fence pair.
                let inner = children_math(child_m(fence, "e"), in_frac, display);
                (!inner.trim().is_empty()).then_some(inner)
            } else {
                stacked.then(|| body.clone())
            };
            if let Some(sizing_body) = sizing_body {
                // Select the OpenType MATH variant by the operand's physical
                // extent while leaving the limits in the side-script layout.
                format!(
                    r#"#context {{ let operand = text(top-edge: "bounds", bottom-edge: "bounds", ${sizing_body}$); math.stretch(sym.sum, size: measure(operand).height) }}"#
                )
            } else {
                op
            }
        } else {
            op
        };
        let op_expr = if !sub_s.trim().is_empty() || !sup_s.trim().is_empty() {
            let base_op = if loc == "undOvr" {
                format!("limits({op})")
            } else if ch == "∏" && grow_on && !in_frac && display & (1 | 2 | 4 | 16) == 4
                && el.ancestors().skip(1).take(4)
                    .map(|n| (n.tag_name().namespace(), n.tag_name().name()))
                    .eq(["e", "d", "e", "sSup"].map(|name| (Some(M_NS), name)))
            {
                // The fenced base of a superscript uses the display-size product
                // in expanded automatic spacing. Keep the limits as side scripts.
                format!("scripts(display({op}))")
            } else {
                format!("scripts({op})")
            };
            let mut att = Vec::new();
            if !sub_s.trim().is_empty() {
                att.push(format!("b: {}", wrap_arg(&sub_s)));
            }
            if !sup_s.trim().is_empty() {
                att.push(format!("t: {}", wrap_arg(&sup_s)));
            }
            format!("attach({base_op}, {})", att.join(", "))
        } else {
            op
        };
        let has_side_scripts = loc != "undOvr"
            && (!sub_s.trim().is_empty() || !sup_s.trim().is_empty())
            && !body.trim().is_empty();
        let compact_fenced_operand = has_side_scripts
            && in_frac
            && !grow_on
            && el.ancestors().skip(1).find(|node| is_m(*node, "f")).is_some_and(|frac| {
                let kind = child_m(frac, "fPr").and_then(|pr| child_m(pr, "type"))
                    .and_then(|kind| attr_m(kind, "val"));
                !matches!(kind, Some("lin" | "skw" | "noBar"))
            })
            && operand.and_then(|node| {
                node.children().find(|n| n.is_element() && !is_m(*n, "argPr") && !is_m(*n, "ctrlPr"))
            }).is_some_and(|first| {
                let opening = if is_m(first, "d") {
                    child_m(first, "dPr").and_then(|pr| child_m(pr, "begChr"))
                        .map_or(Some('('), |chr| attr_m(chr, "val").and_then(|s| s.chars().next()))
                } else if is_m(first, "r") {
                    node_first_non_ws_char(first)
                } else {
                    None
                };
                matches!(opening, Some('(' | '['))
            });
        // The opening delimiter already provides the gap after a compact
        // side limit in a stacked fraction.
        let sep = if has_side_scripts && !compact_fenced_operand { " thin " } else { " " };
        return format!("{op_expr}{sep}{body}").trim().to_string();
    }

    if tag == "d" {
        let properties = child_m(el, "dPr");
        let character = |name, default| {
            properties
                .and_then(|props| child_m(props, name))
                .map_or(default, |element| attr_m(element, "val").unwrap_or(""))
        };
        let beg = character("begChr", "(");
        let end = character("endChr", ")");
        let sep = character("sepChr", "|");
        let grow = properties
            .and_then(|props| child_m(props, "grow"))
            .is_none_or(|element| !matches!(attr_m(element, "val"), Some("0" | "false" | "off")));
        let e_nodes: Vec<Node> = el.children().filter(|c| is_m(*c, "e")).collect();
        // ECMA-376 §22.1.2.36: биномиальный коэффициент в OMML кодируется как
        // <m:d (...)><m:e><m:f type="noBar">...</m:f></m:e></m:d>.
        // В Typst binom(num, den) уже рисует одиночные OpenType MATH скобки вокруг
        // безлинеечного стека (FractionItem { line: false }), без дублирования ((...)).
        if grow && beg == "(" && end == ")" && e_nodes.len() == 1 {
            let sig_children: Vec<Node> = e_nodes[0]
                .children()
                .filter(|c| c.is_element() && !is_m(*c, "ctrlPr") && !is_m(*c, "argPr"))
                .collect();
            if sig_children.len() == 1 && is_m(sig_children[0], "f") {
                let f_el = sig_children[0];
                let ftype = child_m(f_el, "fPr")
                    .and_then(|fp| child_m(fp, "type"))
                    .and_then(|te| attr_m(te, "val"));
                if ftype == Some("noBar") {
                    let num_s = children_math(child_m(f_el, "num"), true, display);
                    let den_s = children_math(child_m(f_el, "den"), true, display);
                    let num = if num_s.is_empty() { "\"\"" } else { &num_s };
                    let den = if den_s.is_empty() { "\"\"" } else { &den_s };
                    return format!("binom({num}, {den})");
                }
            }
        }
        if grow && (display & (2 | 16)) == 0
            && let Some([upper, lower]) = parenthesized_two_row_matrix_cells(el)
        {
            let top = children_math(Some(upper), true, display | IN_MATRIX);
            let bot = children_math(Some(lower), true, display | IN_MATRIX);
            let top = if top.is_empty() { "\"\"" } else { &top };
            let bot = if bot.is_empty() { "\"\"" } else { &bot };
            if (display & 1) == 0 && el.parent().is_some_and(|parent| is_m(parent, "oMath")) {
                // The surrounding equation supplies the stack metrics and the common
                // baseline. Promote the matrix cells alone to retain their full size.
                return format!("binom(display({top}), display({bot}))");
            }
            return format!(
                "#box(height: 1.90em, baseline: 18%)[#align(horizon)[$display(binom({top}, {bot}))$]]"
            );
        }
        let elems: Vec<String> = e_nodes
            .iter()
            .map(|e| children_math(Some(*e), in_frac, inner_disp))
            .collect();
        let sep_tok = if sep.is_empty() {
            " ".to_string()
        } else if sep.chars().count() == 1 {
            let c = sep.chars().next().unwrap();
            format!(
                " {} ",
                sym_map(c)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| esc_math_str(sep))
            )
        } else {
            format!(" {} ", esc_math_str(sep))
        };
        let mut inner = elems.join(&sep_tok);

        let delim = |dch: &str| -> String {
            if dch.is_empty() {
                return "none".to_string();
            }
            match dch {
                "{" => "\\{".to_string(),
                "}" => "\\}".to_string(),
                "(" | ")" | "[" | "]" | "|" | "‖" | "⟨" | "⟩" | "⌊" | "⌋" | "⌈" | "⌉" => {
                    dch.to_string()
                }
                _ => esc_math_str(dch),
            }
        };

        let lb = delim(beg);
        let rb = delim(end);
        if lb == "none" && rb == "none" {
            return inner;
        }
        if !grow {
            let opening = (!beg.is_empty())
                .then(|| format!("class(\"opening\", {})", esc_math_str(beg)));
            let closing = (!end.is_empty())
                .then(|| format!("class(\"closing\", {})", esc_math_str(end)));
            return opening.into_iter().chain([inner]).chain(closing).collect::<Vec<_>>().join(" ");
        }
        if display & 32 != 0 {
            if fenced_linear_numerator(el).is_some() {
                // Use Cambria Math's DelimitedSubFormulaMinHeight (3000 design
                // units at 2048 UPM), shared with the open-font metric profile.
                // Its large variant encloses the inner fence and its text depth.
                return format!("lr(size: #1.46484375em, ( {inner} ))");
            }
            if el.parent().and_then(|n| n.parent()).and_then(fenced_linear_numerator) == Some(el) {
                return format!("lr(size: #100%, ( {inner} ))");
            }
        }
        let has_tall = ["m", "eqArr", "nary", "rad"]
            .iter()
            .any(|t| desc_ns(el, M_NS, t).is_some())
            || el.descendants().any(|n| {
                is_m(n, "f")
                    && !matches!(
                        child_m(n, "fPr")
                            .and_then(|fp| child_m(fp, "type"))
                            .and_then(|te| attr_m(te, "val")),
                        Some("lin") | Some("skw")
                    )
            });
        if !has_tall && matches!(beg, "(" | "[") && matches!(end, ")" | "]") {
            let balanced = !inner.contains('(') && !inner.contains(')') && !inner.contains('[') && !inner.contains(']');
            if balanced {
                if (display & 2) != 0 && inner.len() <= 24 {
                    // Внутри переносимой формулы в таблице (F(5,n))
                    // Word не разрывает короткий скобочный множитель (n-2) на "(n-" / "2)",
                    // перенося строку перед бинарным оператором '+'/'-'.
                    return format!("#box[$ {beg}{inner}{end} $]");
                }
                return format!("{beg}{inner}{end}");
            }
            return format!("class(\"opening\", \"{beg}\") {inner} class(\"closing\", \"{end}\")");
        }
        // Inside table display equations (where fractions keep full-size operands and
        // Typst's balanced axis-mirrored `relative_to = 2 * max(asc-axis, desc+axis)`
        // exceeds unbalanced body height), `#85%` aligns with Word's ~90% delimiter
        // shortfall and avoids jumping to the next discrete Cambria Math variant (+4..6pt).
        let lr_sz = if matches!(beg, "[" | "⌊" | "⌈") {
            "#78%"
        } else if display & 3 == 3 {
            "#85%"
        } else if display & 3 == 1 && !in_frac && (beg, end) == ("(", ")")
            && let [operand] = e_nodes.as_slice()
            && operand.children().any(|term| {
                is_bar_fraction(term)
                    && ["num", "den"].into_iter().all(|branch| {
                        child_m(term, branch).is_some_and(|argument| child_m(argument, "sSubSup").is_some())
                    })
            })
        {
            // Opposite script extents inflate the axis-balanced height of a
            // fraction. Use the tighter Word delimiter.
            if crate::metrics::is_open_math_fallback() {
                // The substitute opening glyph extends into the fraction's ink.
                inner.insert_str(0, "#h(0.10em) ");
            }
            "#90%"
        } else {
            "#100%"
        };
        // Проверяем баланс скобок внутри inner (вне кавычек), чтобы lr(...) в Typst
        // никогда не падал с "unclosed delimiter" на непарных скобках вроде (x_i - x_c)^2.
        let inner_delims_balanced = {
            let mut in_str = false;
            let mut esc = false;
            let mut d_par: i32 = 0;
            let mut d_brk: i32 = 0;
            let mut ok = true;
            for c in inner.chars() {
                if esc {
                    esc = false;
                    continue;
                }
                if c == '\\' {
                    esc = true;
                    continue;
                }
                if c == '"' {
                    in_str = !in_str;
                    continue;
                }
                if !in_str {
                    match c {
                        '(' => d_par += 1,
                        ')' => {
                            d_par -= 1;
                            if d_par < 0 {
                                ok = false;
                            }
                        }
                        '[' => d_brk += 1,
                        ']' => {
                            d_brk -= 1;
                            if d_brk < 0 {
                                ok = false;
                            }
                        }
                        _ => {}
                    }
                }
            }
            ok && d_par == 0 && d_brk == 0
        };
        let is_cases_array = e_nodes.len() == 1
            && child_m(e_nodes[0], "eqArr").is_some_and(|array| {
                array.children().filter(|n| is_m(*n, "e")).take(2).count() == 2
                    && !array.descendants().any(is_barless_fraction)
            });
        let is_cases_matrix = e_nodes.len() == 1
            && child_m(e_nodes[0], "m").is_some_and(|matrix| {
                matrix.children().filter(|n| is_m(*n, "mr")).take(2).count() == 2
                    && !matrix.descendants().any(is_barless_fraction)
            });
        if inner_delims_balanced && matches!((beg, end), ("{", "") | ("", "}"))
            && el.prev_siblings().skip(1).any(|n| n.is_element())
            && (is_cases_array || is_cases_matrix)
        {
            // Stretch the brace as part of the expression's cases operand.
            // Standalone arrays and rows with barless stacks use separate line metrics.
            let body = if beg.is_empty() {
                format!("{inner} {rb}")
            } else {
                format!("{lb} {inner}")
            };
            // Inside table cells, compact cases rows use Word's 653/2048em row gap;
            // `#85%` prevents Typst's balanced axis-mirrored `lr` from stepping to the
            // next discrete Cambria Math brace variant (+4pt). Outside tables keep `#100%`.
            let cases_lr_sz = if (display & 2) != 0 { "#85%" } else { "#100%" };
            return format!("lr(size: {cases_lr_sz}, {body})");
        }
        if !inner_delims_balanced || lb == "none" || rb == "none" {
            let mut res = String::new();
            if lb != "none" {
                res.push_str(&format!("class(\"opening\", {}) ", esc_math_str(beg)));
            }
            res.push_str(&inner);
            if rb != "none" {
                res.push_str(&format!(" class(\"closing\", {})", esc_math_str(end)));
            }
            return res.trim().to_string();
        }
        return format!("lr(size: {lr_sz}, {lb} {inner} {rb})");
    }

    if tag == "m" {
        // Matrix cells have their own style and baseline, which may already
        // be smaller than the equation size used for display script rounding.
        let cell_disp = inner_disp | IN_MATRIX;
        fn collect_nested_single_col_cells<'a, 'input>(
            m: Node<'a, 'input>,
            out: &mut Vec<Node<'a, 'input>>,
            depth: usize,
        ) -> bool {
            if depth > 12 {
                return false;
            }
            let rows: Vec<Node<'a, 'input>> = m.children().filter(|c| is_m(*c, "mr")).collect();
            if rows.is_empty() {
                return false;
            }
            for row in rows {
                let cells: Vec<Node<'a, 'input>> =
                    row.children().filter(|c| is_m(*c, "e")).collect();
                if cells.len() != 1 {
                    return false;
                }
                let cell = cells[0];
                let sig: Vec<Node<'a, 'input>> = cell
                    .children()
                    .filter(|c| c.is_element() && !is_m(*c, "argPr") && !is_m(*c, "ctrlPr"))
                    .collect();
                if sig.len() == 1 && is_m(sig[0], "m") {
                    if !collect_nested_single_col_cells(sig[0], out, depth + 1) {
                        return false;
                    }
                } else {
                    out.push(cell);
                }
            }
            true
        }

        let matrix_rows: Vec<_> = el.children().filter(|c| is_m(*c, "mr")).collect();
        let has_nested_single_col = matrix_rows.iter().all(|row| {
            row.children().filter(|c| is_m(*c, "e")).count() == 1
        }) && matrix_rows.iter().any(|row| {
            row.children().find(|c| is_m(*c, "e")).is_some_and(|cell| {
                let mut sig = cell
                    .children()
                    .filter(|c| c.is_element() && !is_m(*c, "argPr") && !is_m(*c, "ctrlPr"));
                sig.next().is_some_and(|n| is_m(n, "m")) && sig.next().is_none()
            })
        });
        if has_nested_single_col {
            let mut flat_cells = Vec::new();
            if collect_nested_single_col_cells(el, &mut flat_cells, 0) && !flat_cells.is_empty() {
                let preserve_text_size = !in_frac && (display & 1) == 0;
                let rows: Vec<String> = flat_cells
                    .into_iter()
                    .map(|cell| {
                        let contents = children_math(Some(cell), in_frac, cell_disp);
                        if contents.is_empty() {
                            "\"\"".to_owned()
                        } else if preserve_text_size {
                            format!("inline({contents})")
                        } else {
                            contents
                        }
                    })
                    .collect();
                // Flattened columns already reserve a line box for every row.
                // A snapped paragraph supplies the typographic line gap outside the stack.
                let gap = if display & 4 != 0
                    && el.ancestors().skip(1).find(|n| is_w(*n, "p")).is_some_and(snaps_to_line_grid)
                    && el.descendants().filter(|n| is_m(*n, "m")).all(|matrix| {
                        child_m(matrix, "mPr")
                            .and_then(|pr| child_m(pr, "rSpRule"))
                            .and_then(|rule| attr_m(rule, "val"))
                            .is_none_or(|value| value == "0")
                    })
                {
                    300
                } else {
                    653
                };
                return format!("mat(delim: #none, row-gap: #({gap}em / 2048), {})", rows.join("; "));
            }
        }
        // A matrix that supplies the whole displayed equation keeps display
        // style inside its cells. Typst otherwise gives matrix cells denominator
        // style, shrinking fraction operands and reducing the row advance.
        let standalone_display = display & 3 == 1 && !in_frac
            && el.parent().is_some_and(|equation| {
                is_m(equation, "oMath")
                    && equation.parent().is_some_and(|para| is_m(para, "oMathPara"))
                    && equation.children()
                        .filter(|n| n.is_element() && !is_m(*n, "oMathPr"))
                        .eq(std::iter::once(el))
            });
        let properties = child_m(el, "mPr");
        let default_row_spacing = standalone_display
            && properties.and_then(|p| child_m(p, "rSpRule"))
                .and_then(|n| attr_m(n, "val")).is_none_or(|val| val == "0");
        let is_one_sided_cases_matrix = !in_frac
            && matrix_rows.len() >= 2
            && !el.descendants().any(is_barless_fraction)
            && el.parent().and_then(|p| p.parent()).is_some_and(|gp| {
                is_m(gp, "d")
                    && gp.prev_siblings().skip(1).any(|n| n.is_element())
                    && child_m(gp, "dPr").is_some_and(|dpr| {
                        let beg = child_m(dpr, "begChr").and_then(|n| attr_m(n, "val"));
                        let end = child_m(dpr, "endChr").and_then(|n| attr_m(n, "val"));
                        matches!((beg, end), (Some("{"), Some("")) | (Some(""), Some("}")))
                    })
            });
        // Match the default Word grid using Cambria Math's MATH leading (300)
        // and OS/2 typographic line gap (353) at 2048 units per em.
        let row_gap = if default_row_spacing || is_one_sided_cases_matrix {
            "#(653em / 2048)"
        } else {
            "#0.45em"
        };
        let column_alignments: Vec<_> = if let Some(columns_def) = properties.and_then(|p| child_m(p, "mcs")) {
            let columns = matrix_rows.iter()
                .map(|row| row.children().filter(|n| is_m(*n, "e")).count())
                .max().unwrap_or(0);
            columns_def.children().filter(|n| is_m(*n, "mc"))
                .filter_map(|mc| child_m(mc, "mcPr"))
                .flat_map(|p| {
                    let count = child_m(p, "count").and_then(|n| attr_m(n, "val"))
                        .and_then(|val| val.parse::<usize>().ok()).unwrap_or(1);
                    let alignment = child_m(p, "mcJc").and_then(|n| attr_m(n, "val"));
                    std::iter::repeat_n(alignment, count)
                })
                .take(columns)
                .collect()
        } else {
            Vec::new()
        };
        // A one-cell inline matrix has no adjacent cells that require a
        // different math size. Keep its operand at the surrounding text size.
        let inline_single_cell = !in_frac && display & 1 == 0
            && el.parent().is_some_and(|p| is_m(p, "oMath"))
            && matches!(matrix_rows.as_slice(), [row] if row.children().filter(|n| is_m(*n, "e")).count() == 1);
        let nested_in_matrix = !in_frac && el.ancestors().skip(1).any(|n| is_m(n, "m"));
        let rows: Vec<_> = matrix_rows.iter().map(|row| {
            let cells: Vec<_> = row.children().filter(|c| is_m(*c, "e")).enumerate()
                .map(|(column, cell)| {
                    let contents = children_math(Some(cell), in_frac, cell_disp);
                    let contents = if default_row_spacing && column == 0 {
                        format!("display({MATH_ROW_STRUT}{contents})")
                    } else if contents.is_empty() {
                        "\"\"".to_owned()
                    } else if inline_single_cell || nested_in_matrix || is_one_sided_cases_matrix {
                        format!("inline({contents})")
                    } else if standalone_display {
                        format!("display({contents})")
                    } else {
                        contents
                    };
                    // A Typst cell can use its first or second alignment segment
                    // for right or left justification, independently of other columns.
                    match column_alignments.get(column).copied().flatten() {
                        Some("right") => format!("{contents} &"),
                        Some("left") => format!("& {contents}"),
                        _ => contents,
                    }
                })
                .collect();
            cells.join(", ")
        }).collect();
        let default_column_gap = properties.and_then(|p| child_m(p, "cGpRule"))
            .and_then(|n| attr_m(n, "val")).is_none_or(|val| val == "0");
        let column_gap = if standalone_display && default_column_gap {
            "column-gap: #1em, "
        } else {
            ""
        };
        return format!("mat(delim: #none, row-gap: {row_gap}, {column_gap}{})", rows.join("; "));
    }

    if tag == "eqArr" {
        let e_nodes: Vec<Node> = el.children().filter(|c| is_m(*c, "e")).collect();
        // Если внешний eqArr содержит ровно одну строку, а внутри неё уже вложен eqArr,
        // пробрасываем внутренний eqArr без лишней обёртки mat(...), сжимающей шрифт.
        if e_nodes.len() == 1 {
            let sig: Vec<Node> = e_nodes[0]
                .children()
                .filter(|c| c.is_element() && !is_m(*c, "argPr") && !is_m(*c, "ctrlPr"))
                .collect();
            if sig.len() == 1 && is_m(sig[0], "eqArr") {
                return convert_node(sig[0], in_frac, display);
            }
        }
        let row_disp = if e_nodes.len() >= 2 {
            display | IN_EQARR | IN_MATRIX
        } else {
            inner_disp
        };
        let mut rows: Vec<String> = e_nodes
            .iter()
            .map(|e| {
                let s = children_math(Some(*e), in_frac, row_disp);
                if s.is_empty() { "\"\"".to_string() } else { s }
            })
            .collect();
        // В MS Word eqArr (rSpRule=0 по умолчанию) для одноэтажных строк и обычных дробей
        // добавляет ~0.85em межстрочного интервала, но для строк с биномами (m:f type="noBar"),
        // где Typst binom(...) сам рисует высокие растянутые скобки, row-gap составляет ~0.45em.
        if rows.len() == 1 && !rows[0].contains('&')
            && !el.descendants().any(|node| is_m(node, "aln") || is_m(node, "alnScr"))
        {
            // There is no row gap or common alignment point to lay out.
            // Retain the surrounding math style, including inside fractions.
            return rows.pop().unwrap();
        }
        let has_nobar = el.descendants().any(is_barless_fraction);
        let wide_inline_text = (display & (1 | 2 | 4 | 16)) == (4 | 16);
        let mut compact_inline_cases = false;
        if wide_inline_text
            && !in_frac
            && !has_nobar
            && rows.len() > 1
            && rows.iter().all(|row| !row.contains('&'))
            && is_inline_cases_array(el)
        {
            // A cases operand in a widely spaced text line keeps display
            // row metrics, including the full height of built-up fractions.
            for row in &mut rows {
                *row = format!("display({row})");
            }
        } else if (display & 2) != 0
            && !in_frac
            && !has_nobar
            && rows.len() > 1
            && rows.iter().all(|row| !row.contains('&'))
            && el.parent().and_then(|p| p.parent()).is_some_and(|gp| {
                is_m(gp, "d")
                    && child_m(gp, "dPr").is_some_and(|dpr| {
                        let beg = child_m(dpr, "begChr").and_then(|n| attr_m(n, "val"));
                        let end = child_m(dpr, "endChr").and_then(|n| attr_m(n, "val"));
                        matches!((beg, end), (Some("{"), Some("")) | (Some(""), Some("}")))
                    })
            })
        {
            // One-sided brace cases inside table cells use Word's compact matrix
            // row gap (653/2048 em) rather than the wide 0.85em display array gap.
            for row in &mut rows {
                *row = format!("inline({row})");
            }
            compact_inline_cases = true;
        } else if (display & 1) == 0
            && !in_frac
            && !has_nobar
            && rows.len() > 1
            && rows.iter().all(|row| !row.contains('&'))
            && el.parent().and_then(|p| p.parent()).is_some_and(|gp| {
                is_m(gp, "d")
                    && gp.prev_siblings().skip(1).find(|n| n.is_element()).is_some_and(|prev| {
                        !(is_m(prev, "r")
                            && child_m(prev, "t")
                                .and_then(|text| text.text())
                                .is_some_and(|text| text.trim_end().ends_with(['=', '≔', '≕'])))
                    })
            })
        {
            // Внутри поясняющего inline cases (<m:d begChr="{"><m:e><m:eqArr> после выражения,
            // не оканчивающегося на '=') MS Word оставляет строки в text-размере (100%)
            // со стандартным Word-зазором матрицы (653/2048 em).
            // Short rows in a one-sided cases array still occupy a full
            // math line. Use its strut so the brace encloses the same row
            // extents that the array reserves.
            let row_strut = if is_inline_cases_array(el) { MATH_ROW_STRUT } else { "" };
            for row in &mut rows {
                *row = format!("inline({row_strut}{row})");
            }
            compact_inline_cases = true;
        }
        let rgap = if has_nobar {
            "0.45em"
        } else if compact_inline_cases {
            "(653em / 2048)"
        } else {
            "0.85em"
        };
        return format!("mat(delim: #none, row-gap: #{rgap}, {})", rows.join("; "));
    }

    if tag == "acc" {
        let mark = child_m(el, "accPr")
            .and_then(|pr| child_m(pr, "chr"))
            .map_or("\u{0302}", |chr| attr_m(chr, "val").unwrap_or(""));
        let body = children_math(child_m(el, "e"), in_frac, display);
        if mark.is_empty() || body.is_empty() {
            return body;
        }
        if let Some(function) = accent_map(mark) {
            return format!("{function}({body})");
        }
        // Typst accepts a single custom accent character, including a combining
        // mark. A malformed multi-character value cannot name a glyph.
        return if mark.parse::<char>().is_ok() {
            format!("accent({body}, {})", esc_math_str(mark))
        } else {
            body
        };
    }

    if tag == "bar" {
        let pos = child_m(el, "barPr")
            .and_then(|bp| child_m(bp, "pos"))
            .and_then(|pe| attr_m(pe, "val"))
            .filter(|s| !s.is_empty())
            .unwrap_or("top");
        let body_s = children_math(child_m(el, "e"), in_frac, display);
        let body = if body_s.is_empty() { "\"\"" } else { &body_s };
        return if pos == "bot" {
            format!("underline({body})")
        } else {
            format!("overline({body})")
        };
    }

    if tag == "limLow" {
        let e_node = child_m(el, "e");
        let base_s = children_math(e_node, in_frac, display);
        let lim_s = children_math(child_m(el, "lim"), in_frac, display | IN_SCRIPT);
        let has_grp = e_node
            .map(|n| desc_ns(n, M_NS, "groupChr").is_some())
            .unwrap_or(false);
        if has_grp {
            let lim_body = if lim_s.is_empty() { "\"\"" } else { &lim_s };
            if is_cyrillic_or_word(&lim_s) {
                if display & COMPACT_NESTED_LABEL != 0 && is_underbrace_limit(el) {
                    return format!("attach(limits({}), b: #box[#text(size: 0.70em)[${lim_body}$]])",
                        wrap_arg(&base_s));
                }
                if (display & 3) == 1
                    && e_node.and_then(|n| child_m(n, "groupChr"))
                        .is_some_and(|group| !group_chr_is_overbrace(group))
                {
                    // Typst already reserves the OpenType MATH gap and
                    // the measured depth of the label below the brace.
                    return format!(
                        "attach(limits({}), b: #box[#text(size: 0.72em)[${lim_body}$]])",
                        wrap_arg(&base_s),
                    );
                }
                if (display & 3) == 0
                    && is_underbrace_limit(el)
                    && e_node
                        .and_then(|base| child_m(base, "groupChr"))
                        .and_then(|group| child_m(group, "e"))
                        .is_some_and(|base| base.descendants().any(is_underbrace_limit))
                    && !el.ancestors().skip(1).take_while(|node| !is_m(*node, "oMath"))
                        .any(is_underbrace_limit)
                {
                    // Nested braces already contribute their OpenType lower-limit gaps.
                    // Lift the outer label through its extra top inset while preserving
                    // the measured descent of the full formula for pagination.
                    return format!(
                        "attach(limits({}), b: #box(inset: (top: 0.25em, bottom: 0.15em))[#move(dy: -0.25em)[#text(size: 0.72em)[${lim_body}$]]])",
                        wrap_arg(&base_s),
                    );
                }
                return format!(
                    "attach(limits({}), b: #box(inset: (top: 0.25em, bottom: 0.15em))[#text(size: 0.72em)[${lim_body}$]])",
                    wrap_arg(&base_s),
                );
            }
            let in_tbl = (display & 2) != 0;
            let is_disp = (display & 1) != 0;
            let wide_ls = (display & 4) != 0;
            if in_tbl {
                // В ячейках таблиц MS Word набирает нижний предел под underbrace в script-size
                // (без textstyle-пробелов вокруг операторов), чтобы формулы в узких колонках
                // не рвались на 2-3 строки. При auto >= 1.25x (1.5x)
                // Word масштабирует полную высоту формулы, что компенсируется вертикальным inset.
                if wide_ls {
                    // В MS Word при auto >= 1.25x (1.5x) высота строки с 10pt underbrace
                    // зависит от кегля маркера абзаца (14pt -> ~38.8pt vs 12pt -> ~33.3pt),
                    // поскольку leading масштабирует максимум по всем элементам строки.
                    let (t_em, b_em) = if (display & 8) != 0 {
                        ("0.81em", "0.54em")
                    } else {
                        ("0.42em", "0.28em")
                    };
                    return format!(
                        "attach(limits({}), b: #box(inset: (top: {t_em}, bottom: {b_em}))[${lim_body}$])",
                        wrap_arg(&base_s),
                    );
                }
                // В Cambria Math минимальный глиф underbrace в Typst (~16.2pt при 11pt) на ~4.8pt шире,
                // чем в MS Word (~11.0pt). Отрицательный горизонтальный inset (-0.22em с каждой стороны)
                // возвращает нативный шаг Word для коротких баз (X_i) внутри узкой ячейки таблицы,
                // а #box(width: 0pt) + place(top + center) не дает нижнему пределу sscript расталкивать скобку.
                return format!(
                    "#box(inset: (x: -0.14em, bottom: 0.66em))[$display(attach(limits({}), b: #box(width: 0pt, height: 0.92em, baseline: 0.18em)[#place(top + center)[#box(width: 4em)[#align(center)[$sscript({})$]]]])) $]",
                    wrap_arg(&base_s),
                    wrap_arg(lim_body),
                );
            }
            let in_text_run = (display & 16) != 0;
            if in_text_run && !is_disp {
                // OpenType MATH / MS Word: во встроенной в текстовую строку формуле с underbrace
                // (<m:limLow>) база идет в основном кегле абзаца (напр. 14pt), а нижний предел —
                // в script-размере (~0.50em, 7pt), сохраняя вертикальный шаг Word.
                return format!(
                    "attach(limits({}), b: #box(inset: (top: 0.20em, bottom: 0.08em))[#text(size: 0.50em)[${lim_body}$]])",
                    wrap_arg(&base_s),
                );
            }
            if !is_disp && is_underbrace_limit(el)
                && (el.ancestors().skip(1).take_while(|node| !is_m(*node, "oMath"))
                    .any(is_underbrace_limit)
                    || e_node.is_some_and(|base| base.descendants().any(is_underbrace_limit)))
            {
                // Every level of a nested Word underbrace uses a script-sized
                // label. Typst already adds the gap for each measured label.
                return format!("attach(limits({}), b: script({lim_body}))", wrap_arg(&base_s));
            }
            if in_frac {
                // Inside a fraction (script/sscript style), keep the lower limit in native
                // OpenType MATH script-script sizing instead of resetting it to 100% text size
                // via an embedded `$...$` box with fixed vertical insets.
                return format!("attach(limits({}), b: {})", wrap_arg(&base_s), wrap_arg(&lim_s));
            }
            let (t_em, b_em) = if is_disp {
                ("0.44em", "0.30em")
            } else {
                ("0.28em", "0.20em")
            };
            return format!(
                "attach(limits({}), b: #box(inset: (top: {t_em}, bottom: {b_em}))[${lim_body}$])",
                wrap_arg(&base_s),
            );
        }
        let lim_s = apply_word_script_scale(lim_s, in_frac, display);
        return format!("attach(limits({}), b: {})", wrap_arg(&base_s), wrap_arg(&lim_s));
    }

    if tag == "limUpp" {
        let e_node = child_m(el, "e");
        let base_s = children_math(e_node, in_frac, display);
        let lim_s = children_math(child_m(el, "lim"), in_frac, display | IN_SCRIPT);
        let has_grp = e_node
            .map(|n| desc_ns(n, M_NS, "groupChr").is_some())
            .unwrap_or(false);
        if has_grp && !in_frac {
            return format!(
                "attach(limits({}), t: #box(inset: (top: 0.30em, bottom: 0.25em))[${}$])",
                wrap_arg(&base_s),
                if lim_s.is_empty() { "\"\"" } else { &lim_s }
            );
        }
        let lim_s = apply_word_script_scale(lim_s, in_frac, display);
        return format!("attach(limits({}), t: {})", wrap_arg(&base_s), wrap_arg(&lim_s));
    }

    if tag == "func" {
        let fname = children_math(child_m(el, "fName"), in_frac, display);
        let body = children_math(child_m(el, "e"), in_frac, display);
        let f_expr = if fname.starts_with('"') && fname.ends_with('"') {
            format!("op({fname})")
        } else {
            fname
        };
        return format!("{f_expr} {body}").trim().to_string();
    }

    if matches!(tag, "box" | "borderBox") {
        return children_math(child_m(el, "e"), in_frac, display);
    }

    if tag == "phant" {
        return convert_phantom(el, in_frac, display);
    }

    if tag == "groupChr" {
        let body_s = children_math(child_m(el, "e"), in_frac, display);
        let body = if body_s.is_empty() { "\"\"" } else { &body_s };
        return if group_chr_is_overbrace(el) {
            format!("overbrace({body})")
        } else {
            format!("underbrace({body})")
        };
    }

    if tag == "oMathPara" {
        let mut paragraph = String::new();
        for equation in el.children().filter(|node| is_m(*node, "oMath")) {
            let row = convert_node(equation, false, display | 1);
            if row.is_empty() {
                continue;
            }
            if !paragraph.is_empty() {
                // A manual line break at the end of the preceding equation
                // already separates these two rows of the same math paragraph.
                if paragraph.trim_end().strip_suffix('\\')
                    .is_some_and(|rest| !rest.ends_with('\\'))
                {
                    paragraph.push(' ');
                } else {
                    paragraph.push_str(" \\ ");
                }
            }
            paragraph.push_str(&row);
        }
        return paragraph;
    }

    children_math(Some(el), false, display)
}

fn phantom_flag(el: Node, name: &str, default: bool) -> bool {
    child_m(el, "phantPr")
        .and_then(|pr| child_m(pr, name))
        .map_or(default, |node| {
            !matches!(attr_m(node, "val"), Some("0" | "false" | "off"))
        })
}

fn convert_phantom(el: Node, in_frac: bool, display: u16) -> String {
    let e_node = child_m(el, "e");
    let body = children_math(e_node, in_frac, display);
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // ECMA-376 §22.1.2.96 `show` defaults to on (visible) when omitted;
    // `zeroWid`, `zeroAsc`, and `zeroDesc` default to off.
    let show = phantom_flag(el, "show", true);
    let zero_wid = phantom_flag(el, "zeroWid", false);
    let zero_asc = phantom_flag(el, "zeroAsc", false);
    let zero_desc = phantom_flag(el, "zeroDesc", false);
    let zero_height = zero_asc && zero_desc;

    if !show && zero_wid && zero_height {
        return String::new();
    }
    if show && !zero_wid && !zero_height {
        return trimmed.to_string();
    }

    let has_display_node = e_node.is_some_and(|e| {
        e.descendants().any(|n| {
            n.tag_name().namespace() == Some(M_NS)
                && matches!(
                    n.tag_name().name(),
                    "f" | "nary" | "m" | "eqArr" | "rad" | "limLow" | "limUpp"
                )
        })
    });
    let math_content = if (display & 1) != 0
        && !in_frac
        && has_display_node
        && is_safe_math_call_arg(trimmed)
    {
        format!("$display({trimmed})$")
    } else {
        format!("${trimmed}$")
    };
    let inner = if show {
        math_content
    } else {
        format!("#hide[{math_content}]")
    };

    if zero_wid && zero_height {
        format!("#box(width: 0pt, height: 0pt, baseline: 0pt)[#box[{inner}]]")
    } else if zero_wid {
        format!("#box(width: 0pt)[#box[{inner}]]")
    } else if zero_height {
        format!("#box(height: 0pt, baseline: 0pt)[{inner}]")
    } else {
        inner
    }
}

#[cfg(test)]
pub fn omml_to_typst(el: Node, display: bool, allow_wrap: bool) -> String {
    omml_to_typst_ex(el, display, allow_wrap, false, false)
}

#[cfg(test)]
pub fn omml_to_typst_ex(
    el: Node,
    display: bool,
    allow_wrap: bool,
    wide_line_spacing: bool,
    large_para_sz: bool,
) -> String {
    omml_to_typst_ctx(el, display, allow_wrap, wide_line_spacing, large_para_sz, false)
}

fn estimate_omml_node_em(el: Node) -> f64 {
    let tag = el.tag_name().name();
    match tag {
        "r" => {
            let txt = iter_text(el);
            let mut w = 0.0f64;
            for ch in txt.chars() {
                if matches!(ch, '+' | '-' | '−' | '=' | '×' | '·' | '∙' | '⋅') {
                    w += 0.90;
                } else if ch.is_whitespace() {
                    w += 0.25;
                } else if matches!(ch, '.' | ',' | ';' | ':' | 'i' | 'l' | '1') {
                    w += 0.36;
                } else {
                    w += 0.56;
                }
            }
            w
        }
        "sSub" | "sSup" => {
            let base = child_m(el, "e").map(estimate_omml_node_em).unwrap_or(0.0);
            let scr = child_m(el, if tag == "sSub" { "sub" } else { "sup" })
                .map(estimate_omml_node_em)
                .unwrap_or(0.0);
            base + scr * 0.72
        }
        "sSubSup" => {
            let base = child_m(el, "e").map(estimate_omml_node_em).unwrap_or(0.0);
            let sub = child_m(el, "sub").map(estimate_omml_node_em).unwrap_or(0.0);
            let sup = child_m(el, "sup").map(estimate_omml_node_em).unwrap_or(0.0);
            base + sub.max(sup) * 0.72
        }
        "f" => {
            let n = child_m(el, "num").map(estimate_omml_node_em).unwrap_or(0.0);
            let d = child_m(el, "den").map(estimate_omml_node_em).unwrap_or(0.0);
            n.max(d) + 0.5
        }
        "d" => {
            let inner: f64 = el
                .children()
                .filter(|c| is_m(*c, "e"))
                .map(estimate_omml_node_em)
                .sum();
            inner + 1.0
        }
        "rad" => {
            let inner = child_m(el, "e").map(estimate_omml_node_em).unwrap_or(0.0);
            inner + 1.1
        }
        "nary" => {
            let sub = child_m(el, "sub").map(estimate_omml_node_em).unwrap_or(0.0);
            let sup = child_m(el, "sup").map(estimate_omml_node_em).unwrap_or(0.0);
            let body = child_m(el, "e").map(estimate_omml_node_em).unwrap_or(0.0);
            let lim_w = sub.max(sup) * 0.72;
            let loc = child_m(el, "naryPr")
                .and_then(|p| child_m(p, "limLoc"))
                .and_then(|l| attr_m(l, "val"));
            let op_w = if loc == Some("subSup") {
                1.3 + lim_w
            } else {
                1.3_f64.max(lim_w)
            };
            op_w + body + 0.3
        }
        "phant" => {
            if phantom_flag(el, "zeroWid", false) {
                0.0
            } else {
                child_m(el, "e").map(estimate_omml_node_em).unwrap_or(0.0)
            }
        }
        _ => el
            .children()
            .filter(|c| c.is_element())
            .map(estimate_omml_node_em)
            .sum(),
    }
}

fn is_omath_breakable_op(el: Node) -> bool {
    let t = iter_text(el);
    let tr = t.trim();
    if matches!(tr, "+" | "-" | "−" | "=") {
        return true;
    }
    tr.starts_with('+') || tr.starts_with('−')
}

/// Keep each additive product together when Word breaks before binary operators.
/// Once a product forms a single box its individual factors can be shaped together.
fn wrap_additive_products(nodes: &[Node], natural: &str, width: f64) -> Option<String> {
    let is_fenced_product = |term: &[Node]| {
        term.first().is_some_and(|n| is_m(*n, "d"))
            && term.last().is_some_and(|n| is_m(*n, "d"))
            && term.windows(3).all(|group| {
                let middle = group[1];
                is_m(middle, "d")
                    || (is_m(group[0], "d")
                        && is_m(group[2], "d")
                        && is_m(middle, "r")
                        && matches!(iter_text(middle).trim(), "\u{00d7}" | "\u{00b7}" | "\u{22c5}" | "\u{2219}"))
            })
    };
    let operator = |n: Node| {
        if !is_m(n, "r") { return None; }
        match iter_text(n).trim() {
            "+" => Some("+"),
            "-" | "−" => Some("−"),
            _ => None,
        }
    };
    let equal = nodes.iter().position(|&n| is_m(n, "r") && iter_text(n).trim() == "=")?;
    let terms = &nodes[equal + 1..];
    let first_end = terms.iter().position(|&n| operator(n).is_some())?;
    if !is_fenced_product(&terms[..first_end]) {
        return None;
    }
    let first = math_sequence(&nodes[..equal + 1 + first_end], false, 1);
    let mut parts = vec![format!("$display({first})$")];
    // A linear run at the end can contain literal fences and break within
    // them. Structured products before it stay atomic at a binary operator.
    let mut tail = &terms[first_end..];
    let mut linear_tail = None;
    if let Some((&last, structured)) = tail.split_last() {
        let raw = iter_text(last);
        let raw = raw.trim();
        if is_m(last, "r") && raw.starts_with("+(") && raw.ends_with(')')
            && raw.chars().try_fold(0_u32, |depth,c| match c {
                '(' => depth.checked_add(1),
                ')' => depth.checked_sub(1),
                _ => Some(depth),
            }) == Some(0)
        {
            let rendered = math_sequence(&[last], false, 1);
            linear_tail = Some(format!("$display(class(\"binary\", \"+\") {})$",
                rendered.trim_start().strip_prefix('+')?));
            tail = structured;
        }
    }
    while let Some((&op, rest)) = tail.split_first() {
        let sign = operator(op)?;
        let end = rest.iter().position(|&n| operator(n).is_some()).unwrap_or(rest.len());
        if !is_fenced_product(&rest[..end]) {
            return None;
        }
        let product = math_sequence(&rest[..end], false, 1);
        parts.push(format!("$display(class(\"binary\", \"{sign}\") {product})$"));
        tail = &rest[end..];
    }
    if let Some(last) = linear_tail {
        let mut fragments: Vec<_> = parts.iter().map(|term| format!("#box[{term}]")).collect();
        fragments.push(last);
        let wrapped = fragments.join("#h(0pt, weak: true) ");
        return Some(format!(
            "#context {{ let original = [{natural}]; if measure(original).width <= {width:.3}pt {{ original }} else {{ [{wrapped}] }} }}"
        ));
    }
    let parts = parts.join(", ");
    Some(format!(
        "#context {{ let original = [{natural}]; let terms = ({parts}); \
         let width = {width:.3}pt; let indent = calc.min(72pt, width * 0.30); \
         if measure(original).width <= width or measure(terms.first()).width > width \
         or terms.slice(1).any(t => measure(t).width > width - indent) {{ original }} else {{ \
         let row(x) = box(text(top-edge: 0.72em, bottom-edge: -0.22em, x)); \
         terms.map(row).join([#h(0pt, weak: true) ]) }} }}"
    ))
}

/// A distributed equation row can end with a numbering separator. Center the
/// equation in the paragraph and align the label with the right text margin.
pub(crate) fn numbered_display_row(para: Node, width: f64) -> Option<String> {
    if !is_m(para, "oMathPara") || width <= 0.0 {
        return None;
    }
    let mut equations = para.children().filter(|n| is_m(*n, "oMath"));
    let equation = equations.next()?;
    let mut objects = equation.children().filter(Node::is_element);
    let array = objects.next().filter(|n| is_m(*n, "eqArr"))?;
    let props = child_m(array, "eqArrPr")?;
    let spread = child_m(props, "maxDist")?;
    if equations.next().is_some() || objects.next().is_some()
        || !matches!(attr_m(spread, "val"), None | Some("1" | "true" | "on"))
    {
        return None;
    }
    let mut rows = array.children().filter(|n| is_m(*n, "e"));
    let row = rows.next()?;
    if rows.next().is_some() || row.descendants().any(|n| is_m(n, "aln") || is_m(n, "brk")) {
        return None;
    }
    let parts: Vec<_> = row.children().filter(Node::is_element).collect();
    let is_unquoted_run = |run: Node| {
        is_m(run, "r")
            && child_m(run, "rPr")
                .is_none_or(|pr| child_m(pr, "lit").is_none() && child_m(pr, "nor").is_none())
    };
    let mut marker_idx = None;
    for (idx, &part) in parts.iter().enumerate() {
        if !is_unquoted_run(part) {
            continue;
        }
        let (_, _, txt, has_br) = extract_math_run(part);
        let hashes = txt.matches('#').count();
        if hashes == 0 {
            continue;
        }
        if has_br || hashes > 1 || marker_idx.is_some() {
            return None;
        }
        marker_idx = Some(idx);
    }
    let index = marker_idx?;
    let marker_run = parts[index];
    let (sty, normal, txt, _) = extract_math_run(marker_run);
    let scr = extract_math_run_scr(marker_run);
    let (before_hash, after_hash) = txt.split_once('#')?;
    let left_nodes = &parts[..index];
    let right_nodes = &parts[index + 1..];

    let mut expr_parts = Vec::new();
    let left_seq = math_sequence(left_nodes, false, 1);
    if !left_seq.is_empty() {
        expr_parts.push(left_seq);
    }
    if !before_hash.is_empty() {
        let before_fmt = format_math_text_ex(before_hash, sty, scr, normal, false, 1);
        if !before_fmt.is_empty() {
            expr_parts.push(before_fmt);
        }
    }
    let mut num_parts = Vec::new();
    if !after_hash.is_empty() {
        let after_fmt = format_math_text_ex(after_hash, sty, scr, normal, false, 1);
        if !after_fmt.is_empty() {
            num_parts.push(after_fmt);
        }
    }
    let right_seq = math_sequence(right_nodes, false, 1);
    if !right_seq.is_empty() {
        num_parts.push(right_seq);
    }
    let expression = expr_parts.join(" ");
    let number = num_parts.join(" ");
    if expression.is_empty() || number.is_empty() {
        return None;
    }
    Some(format!(
        "#context {{ let equation = box[$ display({expression}) $]; \
         let number = box[$display({number})$]; let width = {width:.3}pt; \
         let eq_w = measure(equation).width; let num_w = measure(number).width; \
         let gap = (width - eq_w) / 2; \
         if num_w <= gap {{ box(width: width)[#h(gap)#equation#h(1fr)#number] }} \
         else if eq_w + num_w <= width {{ box(width: width)[#h((width - eq_w - num_w) / 2)#equation#h(1fr)#number] }} \
         else {{ block(width: width, above: 0pt, below: 0pt)[#align(center, equation)#align(right, number)] }} }}"
    ))
}

// Try a break within a parenthesized sum of fractions that cannot fit on one
// line. Keep the fractions and any nested delimiters intact on the two rows.
fn wrap_table_fenced_sum(
    equation: Node,
    nodes: &[Node],
    natural: &str,
    width: f64,
) -> Option<String> {
    let (fence, prefix) = nodes.split_last()?;
    if !is_m(*fence, "d") || prefix.is_empty() {
        return None;
    }
    let props = child_m(*fence, "dPr");
    let symbol = |name| props.and_then(|p| child_m(p, name)).and_then(|n| attr_m(n, "val"));
    if symbol("begChr").is_some_and(|value| value != "(")
        || symbol("endChr").is_some_and(|value| value != ")")
        || matches!(symbol("grow"), Some("0" | "false" | "off"))
    {
        return None;
    }
    let mut args = fence.children().filter(|n| is_m(*n, "e"));
    let arg = args.next()?;
    if args.next().is_some() {
        return None;
    }
    let terms: Vec<_> = arg.children().filter(|n| {
        n.is_element() && !is_m(*n, "argPr") && !is_m(*n, "ctrlPr")
    }).collect();
    let stacked_fraction = |node| {
        is_m(node, "f")
            && child_m(node, "fPr")
                .and_then(|pr| child_m(pr, "type"))
                .and_then(|ty| attr_m(ty, "val"))
                .is_none_or(|value| value == "bar")
    };
    let split = terms.windows(3).position(|part| {
        stacked_fraction(part[0])
            && is_m(part[1], "r")
            && matches!(iter_text(part[1]).trim(), "+" | "-" | "−")
            && stacked_fraction(part[2])
    })? + 1;

    let _size = RootMathSzGuard::enter(
        mixed_math_root_sz(equation),
        display_script_size(equation, first_explicit_math_sz(equation)),
        false,
    );
    let lhs = math_sequence(prefix, false, 3);
    let sum = math_sequence(&terms, false, 3);
    let first = math_sequence(&terms[..split], false, 3);
    let last = math_sequence(&terms[split..], false, 3);
    // The default centered group has a common origin. Word uses a 72 pt
    // continuation indent when the second row has room for it.
    let center_group = equation.parent()
        .and_then(|para| child_m(para, "oMathParaPr"))
        .and_then(|pr| child_m(pr, "jc"))
        .and_then(|jc| attr_m(jc, "val"))
        .is_none_or(|jc| jc == "centerGroup");
    // Reserve the MATH leading (300) in addition to the typographic line gap
    // (353) for a separately composed group, even when it fits on one line.
    let (row_gap, wrapped) = if center_group {
        (
            653,
            "let continuation = calc.min(72pt, width - last_width); \
             let group_width = calc.max(first_width, continuation + last_width); \
             box(width: group_width)[#align(left)[#first#linebreak()#h(continuation)#last]]",
        )
    } else {
        (353, "[#first#linebreak()#last]")
    };

    // The smaller table delimiter variant compensates for Typst's vertical
    // sizing. Include the full delimiter advance in the line-fit check.
    Some(format!(
        "#context {{ let original = [{natural}]; let width = {width:.3}pt; \
         let full = box($display({lhs} lr(size: #100%, ( {sum} )))$); \
         let row(x) = box(inset: (y: {row_gap}em / 4096), text(top-edge: \"bounds\", bottom-edge: \"bounds\", x)); \
         if calc.max(measure(box(original)).width, measure(full).width) <= width {{ row(original) }} else {{ \
         let first = row($display({lhs} class(\"opening\", \"(\") {first})$); \
         let last = row($display({last} class(\"closing\", \")\"))$); \
         let first_width = measure(first).width; let last_width = measure(last).width; \
         if first_width > width or last_width > width {{ original }} \
         else {{ {wrapped} }} }} }}"
    ))
}

/// Break an overflowing product at the outer operator before splitting its fenced sum.
/// The natural one-line expression remains authoritative whenever it fits the cell.
pub(crate) fn break_fenced_table_product(
    paragraph: Node,
    natural: &str,
    width_pt: f64,
) -> Option<String> {
    if !is_m(paragraph, "oMathPara") || width_pt <= 0.0
        || paragraph.descendants().any(|n| is_m(n, "brk") || is_w(n, "br"))
    {
        return None;
    }
    let mut equations = paragraph.children().filter(|n| is_m(*n, "oMath"));
    let equation = equations.next()?;
    if equations.next().is_some() {
        return None;
    }
    let nodes: Vec<_> = equation.children().filter(Node::is_element).collect();
    if let Some(wrapped) = wrap_additive_products(&nodes, natural, width_pt)
        .or_else(|| wrap_table_fenced_sum(equation, &nodes, natural, width_pt))
    {
        return Some(wrapped);
    }
    let [prefix @ .., factor, operator, sum] = nodes.as_slice() else { return None };
    if !is_m(*factor, "d") || !is_m(*sum, "d") || !is_m(*operator, "r")
        || !matches!(iter_text(*operator).trim(), "×" | "·" | "⋅")
    {
        return None;
    }
    // Only flatten a single pair of ordinary parentheses. Matrices, tall
    // objects, multi-argument fences and author-defined breaks retain their
    // original delimiter construction.
    let props = child_m(*sum, "dPr");
    let symbol = |name| props.and_then(|p| child_m(p, name)).and_then(|n| attr_m(n, "val"));
    let mut args = sum.children().filter(|n| is_m(*n, "e"));
    let arg = args.next()?;
    if args.next().is_some() || symbol("begChr").is_some_and(|s| s != "(")
        || symbol("endChr").is_some_and(|s| s != ")")
        || arg.descendants().any(|n| n.tag_name().namespace() == Some(M_NS)
            && matches!(n.tag_name().name(), "m" | "rad" | "f" | "eqArr" | "nary" | "sSup" | "sSub" | "sSubSup" | "limLow" | "limUpp"))
    {
        return None;
    }
    let terms: Vec<_> = arg.children().filter(Node::is_element)
        .filter(|n| !is_m(*n, "argPr") && !is_m(*n, "ctrlPr")).collect();
    let mut groups = Vec::new();
    let mut start = 0;
    for (i, node) in terms.iter().enumerate().skip(1) {
        if is_m(*node, "r") && iter_text(*node).trim_start().starts_with(['+', '-', '−']) {
            groups.push(&terms[start..i]);
            start = i;
        }
    }
    if groups.is_empty() || !terms.iter().any(|n| is_m(*n, "d")) {
        return None;
    }
    groups.push(&terms[start..]);
    let mode = 3; // Display style, with indivisible short factors in a table.
    let lhs = math_sequence(&nodes[..prefix.len() + 1], false, mode);
    let op = convert_node(*operator, false, mode);
    let mut parts = Vec::new();
    for (i, group) in groups.iter().enumerate() {
        let mut term = math_sequence(group, false, mode);
        if i == 0 {
            term = format!("{op} class(\"opening\", \"(\") {term}");
        }
        if i + 1 == groups.len() {
            term.push_str(" class(\"closing\", \")\")");
        }
        parts.push(format!("#row($display({term})$)"));
    }
    let continuation = parts.join("#h(0pt, weak: true) ");
    // Half the Cambria Math typographic line gap (353 design units, 2048 UPM)
    // on each edge of a separately shaped equation line.
    Some(format!(
        "#context {{ let original = [{natural}]; let lhs = $display({lhs})$; \
         if measure(original).width <= {width_pt:.3}pt or measure(lhs).width > {width_pt:.3}pt \
         {{ original }} else {{ let row(x) = box(inset: (y: 353em / 4096), \
         text(top-edge: \"bounds\", bottom-edge: \"bounds\", x)); \
         [#row(lhs)#linebreak(){continuation}] }} }}"
    ))
}

/// Center a wrapped display as a group. The measured advances include the
/// limits of large operators, whose width can exceed their base glyphs.
fn measured_center_group(
    equation: Node,
    children: &[Node],
    mode: u16,
    max_em: f64,
    fallback: &str,
) -> Option<String> {
    let properties = equation.parent().and_then(|p| child_m(p, "oMathParaPr"));
    if properties.and_then(|pr| child_m(pr, "jc"))
        .and_then(|jc| attr_m(jc, "val"))
        .is_some_and(|jc| jc != "centerGroup")
    {
        return None;
    }
    let has_limits = |node| {
        is_m(node, "nary")
            && child_m(node, "naryPr")
                .and_then(|pr| child_m(pr, "limLoc"))
                .and_then(|loc| attr_m(loc, "val"))
                == Some("undOvr")
    };
    if children.iter().copied().filter(|&node| has_limits(node)).take(2).count() < 2 {
        return None;
    }

    let rows: Vec<_> = children
        .iter()
        .map(|&node| convert_node(node, false, mode))
        .collect();
    let candidates: Vec<_> = children
        .iter()
        .enumerate()
        .skip(1)
        .rev()
        .filter(|&(index, &node)| {
            index + 1 < children.len()
                && is_m(node, "r")
                && matches!(iter_text(node).trim(), "+" | "-" | "−")
        })
        .map(|(index, _)| {
            let first = rows[..index].join(" ");
            let last = rows[index..].join(" ");
            format!("($display({first})$, $display({last})$),")
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }

    // The default wrapIndent is 1440 twips (ECMA-376 §22.1.2.120).
    let original = rows.join(" ");
    let candidates = candidates.join(" ");
    Some(format!(
        "#context {{ let width = text.size * {max_em:.4}; let original = box($ display({original}) $); \
         if measure(original).width <= width {{ original }} else {{ \
         let row(x) = box(text(top-edge: \"bounds\", bottom-edge: \"bounds\", x)); \
         let pair = ({candidates}).find(p => p.all(x => measure(row(x)).width <= width)); \
         if pair == none {{ [{fallback}] }} else {{ \
         let first = row(pair.first()); let last = row(pair.last()); \
         let last_width = measure(last).width; \
         let indent = calc.min(72pt, width - last_width); \
         let group_width = calc.max(measure(first).width, indent + last_width); \
         box(width: group_width)[#align(left)[#first#linebreak()#h(indent)#last]] \
         }} }} }}"
    ))
}

fn convert_omath_wrapped(omath: Node, mode: u16, max_em: f64) -> Option<String> {
    if max_em < 20.0 || omath.descendants().any(|n| is_w(n, "br"))
        || omath.children().any(has_authored_math_break)
    {
        return None;
    }
    let children: Vec<Node> = omath.children().filter(|c| c.is_element()).collect();
    if children.len() < 4 {
        return None;
    }
    let widths: Vec<f64> = children.iter().map(|&c| estimate_omml_node_em(c)).collect();
    let total_em: f64 = widths.iter().sum();
    if total_em <= max_em * 1.08 {
        return None;
    }
    // ECMA-376 §22.1.2.78: длинная выносная формула (<m:oMathPara>), не помещающаяся
    // в ширину полосы набора, автоматически переносится в MS Word по верхнеуровневым
    // бинарным операторам ('+', '−', '=').
    let mut lines: Vec<Vec<String>> = Vec::new();
    let mut cur_parts: Vec<String> = Vec::new();
    let mut cur_em = 0.0f64;
    let limit = max_em * 0.90;
    for (idx, &ch) in children.iter().enumerate() {
        let w = widths[idx];
        if !cur_parts.is_empty() && cur_em + w > limit && is_omath_breakable_op(ch) {
            lines.push(std::mem::take(&mut cur_parts));
            cur_em = 0.0;
        }
        let s = convert_node(ch, false, mode);
        if !s.is_empty() {
            cur_parts.push(s);
        }
        cur_em += w;
    }
    if !cur_parts.is_empty() {
        lines.push(cur_parts);
    }
    if lines.len() <= 1 {
        return None;
    }
    let lines = lines
        .into_iter()
        .map(|line| format!("display({})", line.join(" ")))
        .collect::<Vec<_>>()
        .join(" \\ ");
    let fallback = format!("#box[$ {lines} $]");
    Some(measured_center_group(omath, &children, mode, max_em, &fallback).unwrap_or(fallback))
}

pub fn omml_to_typst_ctx(
    el: Node,
    display: bool,
    allow_wrap: bool,
    wide_line_spacing: bool,
    large_para_sz: bool,
    inline_in_text: bool,
) -> String {
    omml_to_typst_ctx_ex(
        el,
        display,
        allow_wrap,
        wide_line_spacing,
        large_para_sz,
        inline_in_text,
        None,
        false,
    )
}

fn inline_balance_boundary_pad_em(el: Node) -> (f64, f64) {
    let text_only_run_str = |n: Node| -> Option<String> {
        if !is_w(n, "r") {
            return None;
        }
        if !n.children().all(|c| !c.is_element() || is_w(c, "rPr") || is_w(c, "t")) {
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
        .find(|n| n.is_element() && !math_paragraph_metadata(*n));
    let lead_sp = if let Some(p) = prev {
        if let Some(txt) = text_only_run_str(p) {
            if is_pure_multi_space(&txt) {
                0
            } else if txt == " " {
                // If this single space separates two inline `<m:oMath>` nodes,
                // the preceding `<m:oMath>` already accounted for it as its trailing pad.
                let before_p = p
                    .prev_siblings()
                    .skip(1)
                    .find(|n| n.is_element() && !math_paragraph_metadata(*n));
                if before_p.is_some_and(|b| is_m(b, "oMath")) { 0 } else { 1 }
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
        .find(|n| n.is_element() && !math_paragraph_metadata(*n));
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

fn math_paragraph_metadata(n: Node) -> bool {
    is_w(n, "pPr")
        || is_w(n, "bookmarkStart")
        || is_w(n, "bookmarkEnd")
        || is_w(n, "proofErr")
        || is_w(n, "permStart")
        || is_w(n, "permEnd")
        || is_w(n, "commentRangeStart")
        || is_w(n, "commentRangeEnd")
}

fn snaps_to_line_grid(paragraph: Node) -> bool {
    if !paragraph.parent().is_some_and(|n| is_w(n, "body"))
        || child_w(paragraph, "pPr")
            .and_then(|pr| child_w(pr, "snapToGrid"))
            .and_then(|snap| attr_w(snap, "val"))
            .is_some_and(|value| matches!(value, "0" | "false" | "off"))
    {
        return false;
    }

    let section = paragraph.next_siblings().find_map(|node| {
        if is_w(node, "sectPr") {
            Some(node)
        } else {
            child_w(node, "pPr").and_then(|pr| child_w(pr, "sectPr"))
        }
    });
    section.and_then(|section| child_w(section, "docGrid")).is_some_and(|grid| {
        matches!(attr_w(grid, "type"), Some("lines" | "linesAndChars"))
            && attr_w(grid, "linePitch")
                .and_then(|pitch| pitch.parse::<u32>().ok())
                .is_some_and(|pitch| pitch > 0)
    })
}

/// The text strut in the paragraph already reserves space around compact
/// displays. Share those edges with the equation box while preserving its ink.
fn display_strut_overlap(el: Node, wide_line_spacing: bool) -> Option<u16> {
    let paragraph = el.parent().filter(|n| is_w(*n, "p"))?;
    if !is_m(el, "oMathPara")
        || !paragraph.parent().is_some_and(|n| is_w(n, "body"))
        || !paragraph.children().filter(|n| n.is_element() && !math_paragraph_metadata(*n))
            .eq(std::iter::once(el))
        || child_w(paragraph, "pPr")
            .and_then(|pr| child_w(pr, "spacing"))
            .and_then(|spacing| attr_w(spacing, "lineRule")) == Some("exact")
        || el.descendants().any(|n| is_m(n, "brk") || is_w(n, "br") || is_w(n, "cr"))
    {
        return None;
    }
    let mut equations = el.children().filter(|n| is_m(*n, "oMath"));
    let equation = equations.next()?;
    if equations.next().is_some() {
        return None;
    }

    let snapped = wide_line_spacing && snaps_to_line_grid(paragraph);
    if snapped && equation.descendants().any(|n| {
        is_m(n, "m") && n.ancestors().skip(1).any(|ancestor| is_m(ancestor, "m"))
    }) {
        // A matrix brings its own descent. Share only the text ascent below it.
        return Some(1420);
    }

    let mut fractions = equation.descendants().filter(|n| is_m(*n, "f"));
    let fraction = fractions.next()?;
    if fraction.parent() != Some(equation)
        || !is_bar_fraction(fraction)
        || equation.descendants().any(|n| {
            n.tag_name().namespace() == Some(M_NS)
                && matches!(n.tag_name().name(), "eqArr" | "m" | "nary" | "limLow" | "limUpp")
        })
    {
        return None;
    }

    let sole_fraction = equation.children().filter(|n| n.is_element() && !is_m(*n, "oMathPr"))
        .eq(std::iter::once(fraction));
    if let Some(inner) = fractions.next() {
        // A standalone two-level bar stack already receives vertical padding
        // from the paragraph's display line. Share its math leading above the
        // numerator and part of the text descent below the denominator.
        return (!wide_line_spacing && sole_fraction && is_bar_fraction(inner)
            && fractions.next().is_none()).then_some(212);
    }

    let isolated = !wide_line_spacing
        && sole_fraction
        && [paragraph.prev_sibling_element(), paragraph.next_sibling_element()]
            .into_iter().all(|neighbor| {
                neighbor.is_some_and(|p| {
                    is_w(p, "p") && child_m(p, "oMathPara").is_none()
                        && p.children().filter(|n| is_w(*n, "r")).any(|run| {
                            child_w(run, "t").and_then(|text| text.text())
                                .is_some_and(|text| !text.trim().is_empty())
                        })
                })
            });
    // A compact fraction can share both the ascent and descent of the strut.
    (snapped || isolated).then_some(1420 + 442)
}

/// Find a single body equation on a line of its own. Trailing whitespace
/// and sentence marks can leave a bare oMath in text style.
fn compact_equation_line<'a, 'input>(paragraph: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    if !is_w(paragraph, "p") || !paragraph.parent().is_some_and(|p| is_w(p, "body")) {
        return None;
    }
    let properties = child_w(paragraph, "pPr");
    if properties.is_some_and(|p| {
        child_w(p, "pageBreakBefore").is_some()
            || child_w(p, "numPr").is_some()
            || child_w(p, "spacing").is_some_and(|spacing| {
                attr_w(spacing, "lineRule").is_some_and(|v| v != "auto")
                    || attr_w(spacing, "line").is_some_and(|v| v != "240")
            })
    }) {
        return None;
    }

    let mut contents = paragraph
        .children()
        .filter(|n| n.is_element() && !math_paragraph_metadata(*n));
    let equation = contents.next()?;
    if equation.descendants().any(|n| {
        is_m(n, "brk") || is_m(n, "eqArr") || is_w(n, "br") || is_w(n, "cr")
    }) {
        return None;
    }
    if is_m(equation, "oMathPara") {
        return (contents.next().is_none()
            && equation.children().filter(|n| is_m(*n, "oMath")).count() == 1)
            .then_some(equation);
    }
    if !is_m(equation, "oMath") || !equation.children().any(is_bar_fraction) {
        return None;
    }

    let mut tail = String::new();
    for run in contents {
        if !is_w(run, "r")
            || run.children().any(|n| n.is_element() && !is_w(n, "rPr") && !is_w(n, "t"))
        {
            return None;
        }
        tail.push_str(&iter_text(run));
    }
    matches!(tail.trim(), "" | "," | ";" | "." | ":" | "!" | "?").then_some(equation)
}

/// A stacked expression at the start of a body paragraph may have an
/// ordinary Word text run for its equation number instead of an oMathPara.
fn is_labeled_fenced_fraction_line(equation: Node) -> bool {
    let Some(paragraph) = equation.parent().filter(|n| is_w(*n, "p")) else {
        return false;
    };
    if !is_m(equation, "oMath")
        || !paragraph.parent().is_some_and(|n| is_w(n, "body"))
        || child_w(paragraph, "pPr").is_some_and(|pr| {
            child_w(pr, "numPr").is_some()
                || child_w(pr, "spacing").is_some_and(|spacing| {
                    attr_w(spacing, "lineRule").is_some_and(|rule| rule != "auto")
                        || attr_w(spacing, "line").is_some_and(|line| line != "240")
                })
        })
        || !equation.children().any(|fence| {
            is_m(fence, "d")
                && !child_m(fence, "dPr").and_then(|pr| child_m(pr, "grow"))
                    .and_then(|grow| attr_m(grow, "val"))
                    .is_some_and(|value| matches!(value, "0" | "false" | "off"))
                && fence.descendants().any(is_bar_fraction)
        })
        || equation.descendants().any(|n| is_m(n, "brk") || is_w(n, "br") || is_w(n, "cr"))
    {
        return false;
    }

    let mut contents = paragraph.children()
        .filter(|n| n.is_element() && !math_paragraph_metadata(*n));
    if contents.next() != Some(equation) {
        return false;
    }
    let mut tail = String::new();
    for run in contents {
        if !is_w(run, "r") || run.children().any(|n| {
            n.is_element() && !is_w(n, "rPr") && !is_w(n, "t")
        }) {
            return false;
        }
        tail.push_str(&iter_text(run));
    }

    tail.trim().strip_prefix('(').and_then(|text| text.strip_suffix(')'))
        .is_some_and(|label| {
            label.ends_with(|ch: char| ch.is_ascii_digit())
                && label.chars().all(|ch| ch.is_alphanumeric() || matches!(ch, ' ' | '.' | '-'))
        })
}

pub fn omml_to_typst_ctx_ex(
    el: Node,
    display: bool,
    allow_wrap: bool,
    wide_line_spacing: bool,
    large_para_sz: bool,
    inline_in_text: bool,
    max_em: Option<f64>,
    preserve_nested_fence: bool,
) -> String {
    let promoted_display = !display
        && !allow_wrap
        && is_m(el, "oMath")
        && el.parent().is_some_and(|p| {
            crate::styles::is_sole_visible_body_omath(p)
                && !p
                    .children()
                    .filter(|c| is_w(*c, "pPr"))
                    .any(|ppr| child_w(ppr, "numPr").is_some())
                && !p
                    .children()
                    .filter(|c| is_w(*c, "pPr"))
                    .filter_map(|ppr| ppr.children().filter(|c| is_w(*c, "jc")).last())
                    .last()
                    .and_then(|j| attr_w(j, "val"))
                    .is_some_and(|v| matches!(v, "left" | "start" | "right" | "end"))
        });
    let effective_display = display || promoted_display;
    let eq_sz = first_explicit_math_sz(el);
    let allow_dynamic_sz = eq_sz.is_none()
        && !effective_display
        && el.ancestors().skip(1).any(|n| is_w(n, "p"))
        && !el.descendants().any(|n| {
            is_m(n, "m")
                || (is_m(n, "f")
                    && child_m(n, "fPr")
                        .and_then(|fp| child_m(fp, "type"))
                        .and_then(|t| attr_m(t, "val"))
                        == Some("noBar"))
        });
    let script_sz = if effective_display { display_script_size(el, eq_sz) } else { eq_sz };
    let _sz_guard = RootMathSzGuard::enter(mixed_math_root_sz(el), script_sz, allow_dynamic_sz);
    let whole_hl = uniform_math_highlight(el);
    let whole_col = uniform_math_color(el);
    let mode: u16 = (if effective_display { 1 } else { 0 })
        | (if allow_wrap { 2 } else { 0 })
        | (if wide_line_spacing { 4 } else { 0 })
        | (if large_para_sz { 8 } else { 0 })
        | (if inline_in_text { 16 } else { 0 })
        | (if preserve_nested_fence { 32 } else { 0 })
        | (if whole_hl.is_some() { IN_HIGHLIGHT } else { 0 })
        | (if whole_col.is_some() { IN_COLOR } else { 0 });
    let wrapped = if effective_display && !allow_wrap && is_m(el, "oMathPara") {
        let mut maths = el.children().filter(|&node| is_m(node, "oMath"));
        let equation = maths.next().filter(|_| maths.next().is_none());
        max_em.and_then(|width| convert_omath_wrapped(equation?, mode, width))
    } else {
        None
    };
    let expr = wrapped.is_none().then(|| convert_node(el, false, mode));
    let mut trimmed = expr.as_deref().unwrap_or("").trim();
    while let Some(rest) = trimmed.strip_suffix('\\') {
        if rest.ends_with('\\') {
            break;
        }
        trimmed = rest.trim_end();
    }
    if wrapped.is_none() && trimmed.is_empty() {
        let plain = iter_text(el);
        let pt = plain.trim();
        if pt.is_empty() {
            return String::new();
        }
        return esc_math_str(pt);
    }
    let wrapped_display = wrapped.is_some();
    let mut out = if let Some(wrapped) = wrapped {
        wrapped
    } else if effective_display {
        if allow_wrap {
            format!("$display({trimmed})$")
        } else if let Some(bottom) = display_strut_overlap(el, wide_line_spacing) {
            format!("#box(inset: (top: -300em / 2048, bottom: -{bottom}em / 2048))[$ display({trimmed}) $]")
        } else {
            format!("#box[$ display({trimmed}) $]")
        }
    } else {
        // Under ECMA-376 §17.15.3.2 (`balanceSingleByteDoubleByteWidth`) in Chinese
        // layouts (`zh-*`), MS Word balances ASCII spaces immediately bordering an
        // inline `<m:oMath>` object from `0.25em` to `0.50em` (`+0.25em` per space).
        // Pure-space runs of 2+ spaces are already expanded in `styles::resolve_run`.
        let (lead_pad_em, trail_pad_em) = if inline_in_text
            && is_m(el, "oMath")
            && crate::styles::balance_east_asia_spaces()
        {
            inline_balance_boundary_pad_em(el)
        } else {
            (0.0, 0.0)
        };
        let mut inner = String::new();
        if lead_pad_em > 0.0 {
            let _ = std::fmt::Write::write_fmt(&mut inner, format_args!("#h({lead_pad_em:.3}em) "));
        }
        inner.push_str(trimmed);
        if trail_pad_em > 0.0 {
            let _ = std::fmt::Write::write_fmt(&mut inner, format_args!(" #h({trail_pad_em:.3}em)"));
        }
        format!("${inner}$")
    };
    if USED_DYNAMIC_SCRIPT_SCALE.with(|c| c.get()) {
        out = format!(
            "$#context {{ let _hp = calc.round(text.size.pt() * 2); let _r = if _hp >= 12 and _hp <= 48 {{ calc.floor(_hp * 73 / 100) / (_hp * 0.73) }} else {{ 1.0 }}; let _ws = if _r >= 0.90 and _r <= 0.975 {{ _r }} else {{ 1.0 }}; {out} }}$"
        );
    }
    if !effective_display && inline_in_text {
        // Inline `m:limLow`/`m:limUpp` without `m:groupChr` (e.g. `arg max_s`, underbar)
        // extends beyond the standard body-line edges; expose its true vertical bounds.
        let has_plain_lim_low = el.descendants().any(|n| {
            is_m(n, "limLow")
                && child_m(n, "e")
                    .and_then(|e| desc_ns(e, M_NS, "groupChr"))
                    .is_none()
        });
        let has_plain_lim_upp = el.descendants().any(|n| {
            is_m(n, "limUpp")
                && child_m(n, "e")
                    .and_then(|e| desc_ns(e, M_NS, "groupChr"))
                    .is_none()
        });
        match (has_plain_lim_upp, has_plain_lim_low) {
            (true, true) => {
                out = format!("#text(top-edge: \"bounds\", bottom-edge: \"bounds\")[{out}]");
            }
            (false, true) => {
                out = format!("#text(bottom-edge: \"bounds\")[{out}]");
            }
            (true, false) => {
                out = format!("#text(top-edge: \"bounds\")[{out}]");
            }
            (false, false) => {}
        }
    }
    if let Some(col) = whole_col {
        out = format!("#text(fill: rgb(\"#{col}\"))[{out}]");
    }
    if let Some(hl) = whole_hl {
        out = format!("#box(fill: rgb(\"{hl}\"))[{out}]");
    }
    if !effective_display && !allow_wrap && !wide_line_spacing
        && is_labeled_fenced_fraction_line(el)
    {
        // Allow both edges of an unpromoted equation line to clear the
        // surrounding text. Reserve MathLeading plus half the font line gap.
        out = format!("#box(inset: (y: 953em / 4096))[{out}]");
    }
    if !allow_wrap
        && !wide_line_spacing
        && !wrapped_display
        && el.parent().is_some_and(|p| {
            compact_equation_line(p) == Some(el)
                && p.prev_sibling_element().and_then(compact_equation_line).is_some()
        })
    {
        // Adjacent equations share the Cambria Math leading of 300/2048 em.
        // The display block has its own spacing allowance, so remove a quarter
        // from the following display line and a half from a punctuated fraction.
        let divisor = if effective_display { 8192 } else { 4096 };
        out = format!("#box(inset: (top: -300em / {divisor}))[{out}]");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use roxmltree::Document;

    const M_NS_DECL: &str = r#"xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main""#;

    fn parse_omml(inner: &str) -> String {
        let xml = format!("<m:oMath {M_NS_DECL}>{inner}</m:oMath>");
        let doc = Document::parse(&xml).unwrap();
        convert_node(doc.root_element(), false, 0)
    }

    #[test]
    fn math_run_bold_and_bold_italic_are_distinct() {
        let run = |style| {
            parse_omml(&format!(
                r#"<m:r><m:rPr><m:sty m:val="{style}"/></m:rPr><m:t>I2</m:t></m:r>"#,
            ))
        };
        assert_eq!(run("b"), "bold(upright(I)) bold(2)");
        assert_eq!(run("bi"), "bold(italic(I)) bold(2)");
    }

    #[test]
    fn normal_math_text_honors_the_on_off_value() {
        let run = |flag| {
            parse_omml(&format!(
                r#"<m:r><m:rPr>{flag}</m:rPr><m:t>x</m:t></m:r>"#,
            ))
        };
        assert_eq!(run("<m:nor/>"), r#""x""#);
        assert_eq!(run(r#"<m:nor m:val="true"/>"#), r#""x""#);
        assert_eq!(run(r#"<m:nor m:val="false"/>"#), "x");
        assert_eq!(run(r#"<m:nor m:val="0"/>"#), "x");
    }

    #[test]
    fn adjacent_single_spaced_equation_lines_share_math_leading() {
        let expression = r#"<m:f><m:num><m:r><m:t>1</m:t></m:r></m:num>
            <m:den><m:r><m:t>d</m:t></m:r></m:den></m:f>"#;
        let display = format!("<m:oMathPara><m:oMath>{expression}</m:oMath></m:oMathPara>");
        let punctuated = format!("<m:oMath>{expression}</m:oMath><w:r><w:t>;</w:t></w:r>");
        let blank_tail = format!(r#"<m:oMath>{expression}</m:oMath><w:r><w:t xml:space="preserve"> </w:t></w:r>"#);
        for (row, is_display, divisor) in [
            (&display, true, 8192),
            (&punctuated, false, 4096),
            (&blank_tail, false, 4096),
        ] {
            let render = |preceding, properties: &str| {
                let xml = format!(
                    "<w:body {M_NS_DECL}><w:p>{preceding}</w:p><w:p>{properties}{row}</w:p></w:body>"
                );
                let doc = Document::parse(&xml).unwrap();
                let paragraph = doc.root_element().last_child().unwrap();
                let equation = if is_display {
                    child_m(paragraph, "oMathPara").unwrap()
                } else {
                    child_m(paragraph, "oMath").unwrap()
                };
                omml_to_typst_ctx_ex(equation, is_display, false, false, false, false, None, false)
            };
            let prefix = format!("#box(inset: (top: -300em / {divisor}))");
            assert!(render(row.as_str(), "").starts_with(&prefix));
            assert!(!render("<w:r><w:t>Prose</w:t></w:r>", "").starts_with(&prefix));
            assert!(
                !render(
                    row.as_str(),
                    r#"<w:pPr><w:spacing w:lineRule="exact" w:line="320"/></w:pPr>"#,
                )
                .starts_with(&prefix)
            );
            let broken = row.replacen("</m:oMath>", "<m:r><w:br/></m:r></m:oMath>", 1);
            assert!(!render(broken.as_str(), "").starts_with(&prefix));
        }
    }

    #[test]
    fn single_display_fraction_shares_the_snapped_paragraph_strut() {
        let frac = r#"<m:f><m:num><m:r><m:t>x</m:t></m:r></m:num>
            <m:den><m:r><m:t>y</m:t></m:r></m:den></m:f>"#;
        let render = |properties, math: &str, wide| {
            let xml = format!(
                r#"<w:body {M_NS_DECL}><w:p><w:r><w:t>Before</w:t></w:r></w:p>
                <w:p><w:pPr>{properties}</w:pPr>
                <m:oMathPara><m:oMath>{math}</m:oMath></m:oMathPara></w:p>
                <w:p><w:r><w:t>After</w:t></w:r></w:p>
                <w:sectPr><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr></w:body>"#,
            );
            let doc = Document::parse(&xml).unwrap();
            let para = doc.root_element().children().find(|p| child_m(*p, "oMathPara").is_some()).unwrap();
            let equation = child_m(para, "oMathPara").unwrap();
            omml_to_typst_ctx_ex(equation, true, false, wide, false, false, None, false)
        };
        let with_terms = format!("<m:r><m:t>k=</m:t></m:r>{frac}");
        assert!(render("", &with_terms, true).contains("bottom: -1862em / 2048"));
        assert!(!render(r#"<w:snapToGrid w:val="0"/>"#, &with_terms, true).contains("inset:"));
        assert!(render("", frac, false).contains("bottom: -1862em / 2048"));
        assert!(!render(r#"<w:spacing w:lineRule="exact"/>"#, frac, false).contains("inset:"));
        let skewed = frac.replace("<m:f>", r#"<m:f><m:fPr><m:type m:val="skw"/></m:fPr>"#);
        assert!(!render("", &skewed, true).contains("inset:"));
    }

    #[test]
    fn standalone_nested_bar_fraction_shares_display_line_padding() {
        let render = |paragraph_properties: &str, fraction_type: &str, wide| {
            let xml = format!(
                r#"<w:body {M_NS_DECL}><w:p>{paragraph_properties}
                <m:oMathPara><m:oMath><m:f>
                  <m:num><m:r><m:t>x</m:t></m:r></m:num>
                  <m:den><m:r><m:t>1 + </m:t></m:r><m:f>
                    <m:fPr><m:type m:val="{fraction_type}"/></m:fPr>
                    <m:num><m:r><m:t>y</m:t></m:r></m:num>
                    <m:den><m:r><m:t>z</m:t></m:r></m:den>
                  </m:f></m:den>
                </m:f></m:oMath></m:oMathPara></w:p></w:body>"#,
            );
            let doc = Document::parse(&xml).unwrap();
            let para = child_w(doc.root_element(), "p").unwrap();
            let equation = child_m(para, "oMathPara").unwrap();
            omml_to_typst_ctx_ex(equation, true, false, wide, false, false, None, false)
        };
        let inset = "top: -300em / 2048, bottom: -212em / 2048";
        assert!(render("", "bar", false).contains(inset));
        assert!(!render("", "bar", true).contains(inset));
        assert!(!render("", "noBar", false).contains(inset));
        assert!(!render(r#"<w:pPr><w:spacing w:lineRule="exact"/></w:pPr>"#, "bar", false)
            .contains(inset));
    }

    #[test]
    fn display_parentheses_fit_fractions_with_scripts_on_both_branches() {
        let scripted = r#"<m:sSubSup><m:e><m:r><m:t>x</m:t></m:r></m:e>
            <m:sub><m:r><m:t>i</m:t></m:r></m:sub>
            <m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSubSup>"#;
        let render = |denominator: &str, mode| {
            let xml = format!(
                r#"<m:d {M_NS_DECL}><m:e><m:f><m:num>{scripted}</m:num>
                <m:den>{denominator}</m:den></m:f></m:e></m:d>"#,
            );
            let doc = Document::parse(&xml).unwrap();
            convert_node(doc.root_element(), false, mode)
        };
        assert!(render(scripted, 1).starts_with("lr(size: #90%"));
        assert!(render(scripted, 0).starts_with("lr(size: #100%"));
        assert!(render("<m:r><m:t>1</m:t></m:r>", 1).starts_with("lr(size: #100%"));
    }

    #[test]
    fn inline_fenced_linear_division_stretches_nested_parentheses() {
        const DIVISION: &str = r#"<m:d><m:dPr><m:grow m:val="1"/></m:dPr><m:e>
            <m:d><m:dPr><m:grow m:val="1"/></m:dPr><m:e>
                <m:sSub><m:e><m:r><m:t>x</m:t></m:r></m:e><m:sub>
                    <m:r><m:rPr><m:nor/></m:rPr><m:t>avg</m:t></m:r>
                </m:sub></m:sSub>
            </m:e></m:d>
            <m:r><m:t> / </m:t></m:r><m:r><m:t>y</m:t></m:r>
        </m:e></m:d>"#;

        let render = |body: &str, inline_in_text| {
            let xml = format!("<m:oMath {M_NS_DECL}>{body}</m:oMath>");
            let doc = Document::parse(&xml).unwrap();
            let equation = doc.root_element();
            (
                has_nested_linear_division_fence(equation),
                omml_to_typst_ctx_ex(
                    equation, false, false, false, false, inline_in_text, None, inline_in_text,
                ),
            )
        };

        let (grows, inline) = render(DIVISION, true);
        assert!(grows);
        assert!(inline.contains("lr(size: #1.46484375em, ( lr(size: #100%"), "{inline}");
        for source in [
            DIVISION.replace(" / ", " + "),
            DIVISION.replacen(r#"m:grow m:val="1""#, r#"m:grow m:val="0""#, 1),
            DIVISION.replace("avg", "8").replace("<m:rPr><m:nor/></m:rPr>", ""),
        ] {
            let (grows, rendered) = render(&source, true);
            assert!(!grows, "{rendered}");
            assert!(!rendered.contains("1.46484375em"), "{rendered}");
        }
        assert!(!render(DIVISION, false).1.contains("1.46484375em"));
    }

    #[test]
    fn adjacent_equations_share_a_manual_break_at_the_boundary() {
        for trailing in ["", "<m:r><w:br/></m:r>"] {
            let xml = format!(
                "<m:oMathPara {M_NS_DECL}><m:oMath><m:r><m:t>x</m:t></m:r>{trailing}</m:oMath>\
                 <m:oMath><m:r><m:t>y</m:t></m:r></m:oMath></m:oMathPara>"
            );
            let doc = Document::parse(&xml).unwrap();
            let rendered = convert_node(doc.root_element(), false, 1);
            assert_eq!(rendered.matches('\\').count(), 1, "{rendered}");
        }
    }

    #[test]
    fn paired_script_leaves_room_beside_an_italic_base_for_compound_powers() {
        let notation = r"<m:sSubSup>
            <m:e><m:r><m:t>g</m:t></m:r></m:e>
            <m:sub><m:r><m:t>m</m:t></m:r></m:sub>
            <m:sup><m:r><m:t>2-</m:t></m:r><m:r><m:t>x</m:t></m:r></m:sup>
        </m:sSubSup>";
        let compound = parse_omml(notation);
        assert!(compound.contains("b: #h(0.20em) m"), "{compound}");
        let joined = parse_omml(&notation.replace("2-</m:t></m:r><m:r><m:t>x", "2-x"));
        assert!(!joined.contains("#h(0.20em)"), "{joined}");
    }

    #[test]
    fn omml_standard_fraction_and_linear_fraction() {
        let bar = parse_omml(
            "<m:f><m:num><m:r><m:t>a</m:t></m:r></m:num><m:den><m:r><m:t>b</m:t></m:r></m:den></m:f>",
        );
        assert!(bar.contains("frac("), "expected frac(), got: {bar}");
        assert!(bar.contains("a") && bar.contains("b"));

        let lin = parse_omml(
            "<m:f><m:fPr><m:type m:val=\"lin\"/></m:fPr><m:num><m:r><m:t>x</m:t></m:r></m:num><m:den><m:r><m:t>y</m:t></m:r></m:den></m:f>",
        );
        assert!(lin.contains('⁄') && !lin.contains("frac("), "expected linear fraction, got: {lin}");

        let skewed = parse_omml(
            r#"<m:f><m:fPr><m:type m:val="skw"/></m:fPr><m:num><m:r><m:t>x</m:t></m:r></m:num><m:den><m:r><m:t>y</m:t></m:r></m:den></m:f>"#,
        );
        assert!(skewed.contains('/') && !skewed.contains("frac("), "{skewed}");
    }

    #[test]
    fn linear_fraction_in_superscript_uses_word_script_size() {
        let xml = format!(
            r#"<m:oMath {M_NS_DECL}><m:sSup>
                <m:e><m:r><w:rPr><w:sz w:val="24"/></w:rPr><m:t>x</m:t></m:r></m:e>
                <m:sup><m:f><m:fPr><m:type m:val="lin"/></m:fPr>
                    <m:num><m:r><m:t>1</m:t></m:r></m:num>
                    <m:den><m:r><m:t>2</m:t></m:r></m:den>
                </m:f></m:sup></m:sSup></m:oMath>"#,
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(
            out.contains(r#"t: text(size: #0.970em, 1 #h(0em) text(baseline: #(-0.04em), "⁄") #h(0em) 2)"#),
            "{out}"
        );
    }

    #[test]
    fn linear_fraction_distinguishes_fraction_slash_from_run_text() {
        let math = parse_omml(
            r#"<m:f><m:fPr><m:type m:val="lin"/></m:fPr>
                <m:num><m:r><m:t>x</m:t></m:r></m:num>
                <m:den><m:r><m:t>y</m:t></m:r></m:den></m:f>
                <m:r><m:t>/</m:t></m:r>"#,
        );
        assert!(
            math.contains("x #h(0em) #box(inset: (y: 0.04em))[#move(dy: -0.04em)[$ ⁄ $]] #h(0em) y"),
            "{math}"
        );
        assert!(math.contains(r"\/"), "{math}");
    }

    #[test]
    fn linear_fraction_keeps_both_operands_on_one_baseline() {
        use typst::layout::{Frame, FrameItem, Point};

        fn operand_baselines(frame: &Frame, origin: Point, result: &mut Vec<f64>) {
            for (position, item) in frame.items() {
                let position = origin + *position;
                match item {
                    FrameItem::Group(group) => operand_baselines(&group.frame, position, result),
                    FrameItem::Text(run) => {
                        for _ in run.text.chars().filter(|ch| matches!(ch, '1' | '2')) {
                            result.push(position.y.to_pt());
                        }
                    }
                    _ => {}
                }
            }
        }

        let math = parse_omml(
            r#"<m:f><m:fPr><m:type m:val="lin"/></m:fPr>
                <m:num><m:r><m:t>1</m:t></m:r></m:num>
                <m:den><m:r><m:t>2</m:t></m:r></m:den></m:f>"#,
        );
        let env = crate::world::SharedTypstEnv::init();
        let document = env
            .compile_to_document(format!("${math}$"), Default::default(), &[], 14, 0.0)
            .unwrap();
        let mut baselines = Vec::new();
        operand_baselines(&document.pages()[0].frame, Point::zero(), &mut baselines);
        assert_eq!(baselines.len(), 2, "{baselines:?}");
        assert!((baselines[0] - baselines[1]).abs() < 0.01, "{baselines:?}");
    }

    #[test]
    fn math_call_argument_accepts_literal_slash_but_rejects_row_break() {
        assert!(is_safe_math_call_arg(r"1 \/ 2"));
        assert!(!is_safe_math_call_arg(r"1 \ 2"));
    }

    #[test]
    fn operator_series_use_centered_ellipsis() {
        let series = format_math_text("x + …, ", None, false, false);
        assert!(series.contains("dots.h.c"), "{series}");
        assert!(series.contains("dots.h.c) thick"), "{series}");
        let list = format_math_text("x, …, y", None, false, false);
        assert!(list.contains("dots.h)") && !list.contains("dots.h.c"), "{list}");
    }

    #[test]
    fn compact_side_limit_uses_the_delimiter_spacing_in_stacked_fractions() {
        let nary = r#"<m:nary><m:naryPr><m:chr m:val="∑"/><m:supHide m:val="1"/></m:naryPr>
            <m:sub><m:r><m:t>i</m:t></m:r></m:sub>
            <m:e><m:d><m:e><m:r><m:t>x</m:t></m:r></m:e></m:d></m:e>
            </m:nary>"#;
        let fraction = |props: &str| parse_omml(&format!(
            "<m:f>{props}<m:num>{nary}</m:num><m:den><m:r><m:t>y</m:t></m:r></m:den></m:f>"
        ));
        assert!(parse_omml(nary).contains("b: i) thin "));
        let compact = fraction("");
        assert!(compact.contains("b: i)") && !compact.contains("b: i) thin"), "{compact}");
        assert!(fraction(r#"<m:fPr><m:type m:val="skw"/></m:fPr>"#)
            .contains("b: i) thin "));
    }

    #[test]
    fn inline_numeric_subscript_skips_horizontal_clearance() {
        let xml = format!(
            r#"<m:oMath {M_NS_DECL}><m:sSub><m:e><m:r><m:t>X</m:t></m:r></m:e><m:sub><m:r><m:t>1</m:t></m:r></m:sub></m:sSub></m:oMath>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let node = doc.root_element();
        let sub = child_m(node, "sSub").unwrap();
        let kept = clear_numeric_subscript(child_m(sub, "e"), child_m(sub, "sub"), "1".to_string(), 0);
        assert_eq!(kept, "1");
        let inline = convert_node(node, false, 0);
        assert!(!inline.contains("#h(0.15em)"), "{inline}");
    }

    #[test]
    fn display_index_rounding_respects_the_current_section_line_numbering() {
        let xml = format!(
            r#"<w:body {M_NS_DECL}>
                <w:p><m:oMathPara><m:oMath><m:sSub><m:e>
                <m:r><w:rPr><w:sz w:val="24"/></w:rPr><m:t>x</m:t></m:r>
                </m:e><m:sub><m:r><m:t>1</m:t></m:r></m:sub></m:sSub></m:oMath></m:oMathPara></w:p>
                <w:p><w:pPr><w:sectPr><w:lnNumType/></w:sectPr></w:pPr></w:p>
                <w:p><m:oMathPara><m:oMath><m:sSub><m:e>
                <m:r><w:rPr><w:sz w:val="24"/></w:rPr><m:t>x</m:t></m:r>
                </m:e><m:sub><m:r><m:t>1</m:t></m:r></m:sub></m:sSub></m:oMath></m:oMathPara></w:p>
                <w:sectPr/>
            </w:body>"#,
        );
        let doc = Document::parse(&xml).unwrap();
        let mut equations = doc.root_element().descendants().filter(|node| is_m(*node, "oMathPara"));
        let numbered = omml_to_typst(equations.next().unwrap(), true, false);
        let unnumbered = omml_to_typst(equations.next().unwrap(), true, false);
        assert!(numbered.contains("attach(x, b: 1)"), "{numbered}");
        assert!(unnumbered.contains("attach(x, b: text(size: #0.970em, 1))"), "{unnumbered}");
    }

    #[test]
    fn fixed_delimiter_keeps_a_single_glyph_beside_a_stacked_fraction() {
        let result = parse_omml(
            r#"<m:d><m:dPr><m:begChr/><m:grow m:val="off"/></m:dPr><m:e><m:f><m:num><m:r><m:t>x</m:t></m:r></m:num><m:den><m:r><m:t>y</m:t></m:r></m:den></m:f></m:e></m:d>"#,
        );
        assert!(result.contains(r#"frac(x, y) class("closing", ")")"#), "{result}");
        assert!(!result.contains(r#"class("opening""#) && !result.contains("lr("), "{result}");
    }

    #[test]
    fn omml_nobar_fraction_and_delimited_binomial() {
        let nobar = parse_omml(
            "<m:f><m:fPr><m:type m:val=\"noBar\"/></m:fPr><m:num><m:r><m:t>n</m:t></m:r></m:num><m:den><m:r><m:t>k</m:t></m:r></m:den></m:f>",
        );
        assert!(
            nobar.contains("binom(") || nobar.contains("mat(") || nobar.contains("stack("),
            "expected noBar stacked structure, got: {nobar}"
        );

        let delim_mat = parse_omml(
            "<m:d><m:e><m:m><m:mr><m:e><m:r><m:t>n</m:t></m:r></m:e></m:mr><m:mr><m:e><m:r><m:t>k</m:t></m:r></m:e></m:mr></m:m></m:e></m:d>",
        );
        assert!(delim_mat.contains("n") && delim_mat.contains("k"));
        assert!(!delim_mat.contains("lr((lr(("), "no double parens: {delim_mat}");
    }

    #[test]
    fn omml_single_cell_and_single_equation_keep_parent_math_style() {
        let frac = "<m:f><m:num><m:r><m:t>a</m:t></m:r></m:num><m:den><m:r><m:t>b</m:t></m:r></m:den></m:f>";
        let row = format!("<m:e>{frac}</m:e>");
        let matrix = parse_omml(&format!("<m:m><m:mr>{row}</m:mr></m:m>"));
        assert!(matrix.contains("inline(frac(a, b))"), "{matrix}");
        let equation = parse_omml(&format!("<m:eqArr>{row}</m:eqArr>"));
        assert!(equation.contains("frac(a, b)") && !equation.contains("mat("), "{equation}");
        let aligned = parse_omml(&format!("<m:eqArr>{row}{row}</m:eqArr>"));
        assert!(aligned.contains("mat(") && aligned.contains(';'), "{aligned}");
    }

    #[test]
    fn omml_standalone_display_matrix_keeps_full_size_fractions_and_column_alignment() {
        let matrix = r#"<m:m><m:mPr><m:mcs>
            <m:mc><m:mcPr><m:count m:val="2"/><m:mcJc m:val="right"/></m:mcPr></m:mc>
            <m:mc><m:mcPr><m:mcJc m:val="left"/></m:mcPr></m:mc>
            </m:mcs></m:mPr>
            <m:mr><m:e><m:f><m:num><m:r><m:t>a</m:t></m:r></m:num>
                <m:den><m:r><m:t>b</m:t></m:r></m:den></m:f></m:e>
                <m:e><m:r><m:t>x</m:t></m:r></m:e><m:e><m:r><m:t>y</m:t></m:r></m:e></m:mr>
            <m:mr><m:e/><m:e/><m:e><m:r><m:t>z</m:t></m:r></m:e></m:mr></m:m>"#;
        let xml = format!("<m:oMathPara {M_NS_DECL}><m:oMath>{matrix}</m:oMath></m:oMathPara>");
        let doc = Document::parse(&xml).unwrap();
        let body = omml_to_typst(doc.root_element(), true, false);
        assert!(body.contains("column-gap: #1em"), "{body}");
        assert!(body.contains("row-gap: #(653em / 2048)"), "{body}");
        assert!(body.contains("frac(a, b)) &, display(x) &, & display(y)"), "{body}");
        assert!(body.contains(r#"[]) &, "" &, & display(z)"#), "{body}");

        let explicit = xml.replace("<m:mPr>", r#"<m:mPr><m:rSpRule m:val="3"/>"#);
        let explicit = Document::parse(&explicit).unwrap();
        let explicit = omml_to_typst(explicit.root_element(), true, false);
        assert!(explicit.contains("row-gap: #0.45em"), "{explicit}");
        assert!(!explicit.contains("height: 2401em"), "{explicit}");

        let in_cell = omml_to_typst(doc.root_element(), true, true);
        assert!(!in_cell.contains("display(frac("), "{in_cell}");
        let inline = parse_omml(matrix);
        assert!(!inline.contains("display(frac("), "{inline}");
    }

    #[test]
    #[cfg(windows)]
    fn omml_display_matrix_fraction_size_and_baseline_step() {
        use typst::layout::{Frame, FrameItem, Point};

        fn glyphs(frame: &Frame, offset: Point, output: &mut Vec<(String, Point, f64)>) {
            for (position, item) in frame.items() {
                match item {
                    FrameItem::Group(group) => glyphs(&group.frame, offset + *position, output),
                    FrameItem::Text(run) => {
                        output.push((run.text.to_string(), offset + *position, run.size.to_pt()));
                    }
                    _ => {}
                }
            }
        }

        let mut rows = String::new();
        for fraction in [Some((1, 3)), Some((2, 4)), None, Some((5, 6))] {
            rows.push_str("<m:mr><m:e>");
            if let Some((numerator, denominator)) = fraction {
                rows.push_str(&format!(
                    "<m:f><m:num><m:r><m:t>{numerator}</m:t></m:r></m:num>\
                     <m:den><m:r><m:t>{denominator}</m:t></m:r></m:den></m:f>"
                ));
            }
            rows.push_str("</m:e><m:e><m:r><m:t>=</m:t></m:r></m:e></m:mr>");
        }
        let xml = format!(
            "<m:oMathPara {M_NS_DECL}><m:oMath><m:m>{rows}</m:m></m:oMath></m:oMathPara>"
        );
        let doc = Document::parse(&xml).unwrap();
        let math = omml_to_typst(doc.root_element(), true, false);
        let env = crate::world::SharedTypstEnv::init();
        let source = format!(
            "#set text(size: 12pt)\n#show math.equation: set text(font: \"Cambria Math\")\n{math}"
        );
        let compiled = env
            .compile_to_document(source, Default::default(), &[], 14, 0.0)
            .unwrap();
        let mut output = Vec::new();
        glyphs(&compiled.pages()[0].frame, Point::zero(), &mut output);
        let numerator_size = output.iter().find(|(text, _, _)| text == "1").unwrap().2;
        assert!((numerator_size - 12.0).abs() < 0.01, "{numerator_size}");

        let mut equals: Vec<_> = output.iter().filter(|(text, _, _)| text == "=")
            .map(|(_, pt, _)| pt.y.to_pt()).collect();
        assert_eq!(equals.len(), 4, "{output:?}");
        equals.sort_by(f64::total_cmp);
        for (pair, expected) in equals.windows(2).zip([29.121, 22.222, 24.993]) {
            assert!((pair[1] - pair[0] - expected).abs() < 0.03, "{equals:?}");
        }
    }

    #[test]
    fn omml_eqarr_system_of_equations() {
        let eq = parse_omml(
            "<m:eqArr><m:e><m:r><m:t>x=1</m:t></m:r></m:e><m:e><m:r><m:t>y=2</m:t></m:r></m:e></m:eqArr>",
        );
        assert!(
            eq.contains("mat(delim: #none") && eq.contains(';'),
            "expected matrix eqArr with row separator ';', got: {eq}"
        );
        assert!(eq.contains("x") && eq.contains("y"));
    }

    #[test]
    fn em_quad_preserves_explicit_math_advance() {
        assert_eq!(format_math_text("\u{2001}\u{2001}", None, false, false), "quad  quad");
        assert_eq!(format_math_text("4\u{2001}\u{0438}\u{2001}", None, false, false), "4 quad \"\u{0438}\" quad");
        assert_ne!(format_math_text("x\u{2001}y", None, true, false), "x quad y");
    }

    #[test]
    fn display_math_breaks_before_the_marked_run_or_box() {
        let xml = format!(r#"<m:oMath {M_NS_DECL}>
            <m:r><m:rPr><m:brk/></m:rPr><m:t>1</m:t></m:r>
            <m:r><m:rPr><m:brk/></m:rPr><m:t>2</m:t></m:r>
            <m:box><m:boxPr><m:brk/></m:boxPr><m:e><m:r><m:t>x</m:t></m:r></m:e></m:box>
            </m:oMath>"#);
        let doc = Document::parse(&xml).unwrap();
        let equation = doc.root_element();
        let displayed = convert_node(equation, false, 1);
        assert_eq!(displayed.split('\\').map(str::trim).collect::<Vec<_>>(), ["1", "2", "x"]);
        assert_eq!(convert_node(equation, false, 0), "12 x");

        let nested = format!(r#"<m:oMath {M_NS_DECL}><m:sSup><m:e>
            <m:r><m:t>a</m:t></m:r><m:r><m:rPr><m:brk/></m:rPr><m:t>b</m:t></m:r>
            </m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup></m:oMath>"#);
        let nested = Document::parse(&nested).unwrap();
        assert!(!convert_node(nested.root_element(), false, 1).contains('\\'));
    }

    #[test]
    fn hidden_math_arguments_can_keep_their_source_runs() {
        let nary = r#"<m:nary><m:naryPr><m:subHide/><m:supHide m:val="off"/></m:naryPr>
            <m:sub><m:r><m:t>7</m:t></m:r></m:sub><m:sup><m:r><m:t>9</m:t></m:r></m:sup>
            <m:e><m:r><m:t>x</m:t></m:r></m:e></m:nary>"#;
        let math = parse_omml(nary);
        assert!(!math.contains('7') && math.contains('9'));
        let radical = r#"<m:rad><m:radPr><m:degHide m:val="on"/></m:radPr>
            <m:deg><m:r><m:t>7</m:t></m:r></m:deg><m:e><m:r><m:t>x</m:t></m:r></m:e></m:rad>"#;
        assert!(parse_omml(radical).contains("sqrt(x)"));
        assert!(parse_omml(&radical.replace("on", "off")).contains("root(7, x)"));
    }

    #[test]
    fn omml_nary_sum_and_radicals() {
        let s = parse_omml(
            "<m:nary><m:naryPr><m:chr m:val=\"∑\"/></m:naryPr><m:sub><m:r><m:t>i=1</m:t></m:r></m:sub><m:sup><m:r><m:t>N</m:t></m:r></m:sup><m:e><m:r><m:t>x</m:t></m:r></m:e></m:nary>",
        );
        assert!(s.contains("sum"), "expected sum, got: {s}");
        assert!(s.contains("N") && s.contains("x"));

        let sq = parse_omml("<m:rad><m:radPr><m:degHide m:val=\"1\"/></m:radPr><m:deg/><m:e><m:r><m:t>a</m:t></m:r></m:e></m:rad>");
        assert!(sq.contains("sqrt("), "expected sqrt, got: {sq}");

        let cube = parse_omml("<m:rad><m:deg><m:r><m:t>3</m:t></m:r></m:deg><m:e><m:r><m:t>x</m:t></m:r></m:e></m:rad>");
        assert!(cube.contains("root("), "expected root(3, x), got: {cube}");
    }

    #[test]
    fn omml_subsup_and_cyrillic_text_quoting() {
        let expr = parse_omml(
            "<m:sSubSup><m:e><m:r><m:t>P</m:t></m:r></m:e><m:sub><m:r><m:t>макс</m:t></m:r></m:sub><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSubSup>",
        );
        assert!(expr.contains("\"макс\""), "cyrillic must be quoted: {expr}");
        assert!(
            expr.contains("attach(") && expr.contains("b:") && expr.contains("t:"),
            "expected attach(..., b: ..., t: ...), got: {expr}"
        );
    }

    #[test]
    fn omml_to_typst_respects_display_and_allow_wrap() {
        let xml = format!("<m:oMath {M_NS_DECL}><m:r><m:t>a+b=c</m:t></m:r></m:oMath>");
        let doc = Document::parse(&xml).unwrap();
        let root = doc.root_element();

        let boxed = omml_to_typst(root, true, false);
        assert!(boxed.starts_with("#box[$ display(") && boxed.ends_with(") $]"));

        let wrappable = omml_to_typst(root, true, true);
        assert!(wrappable.starts_with("$display(") && wrappable.ends_with(")$"));

        let inline = omml_to_typst(root, false, false);
        assert!(inline.starts_with('$') && inline.ends_with('$') && !inline.contains("display("));
    }

    #[test]
    fn esc_math_str_escapes_quotes_and_backslashes() {
        assert_eq!(esc_math_str(r#"a"b\c"#), r#""a\"b\\c""#);
    }

    #[test]
    fn omml_table_groupchr_limlow_uses_script_and_scales_by_line_spacing() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}><m:limLow><m:e><m:groupChr><m:e><m:r><m:t>X</m:t></m:r></m:e></m:groupChr></m:e><m:lim><m:r><m:t>n-1</m:t></m:r></m:lim></m:limLow></m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let root = doc.root_element();

        let compact = omml_to_typst_ex(root, true, true, false, false);
        assert!(compact.contains("sscript(") || compact.contains("script("), "table limLow must use script: {compact}");
        assert!(compact.contains("width: 0pt"), "1.0x..1.15x table limLow must preserve native compact width: {compact}");

        let wide_std = omml_to_typst_ex(root, true, true, true, false);
        assert!(wide_std.contains("top: 0.42em"), "1.5x table limLow (12pt para) must use 0.42em inset: {wide_std}");

        let wide_large = omml_to_typst_ex(root, true, true, true, true);
        assert!(wide_large.contains("top: 0.81em"), "1.5x table limLow (14pt para) must use 0.81em inset: {wide_large}");
    }

    #[test]
    fn omml_inline_in_text_groupchr_limlow_uses_compact_script_limit() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}><m:limLow><m:e><m:groupChr><m:groupChrPr><m:chr m:val=\"⏟\"/><m:pos m:val=\"bot\"/></m:groupChrPr><m:e><m:r><m:t>a+b</m:t></m:r></m:e></m:groupChr></m:e><m:lim><m:r><m:t>k</m:t></m:r></m:lim></m:limLow></m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let root = doc.root_element();

        let in_text = omml_to_typst_ctx(root, false, false, false, false, true);
        assert!(
            in_text.contains("size: 0.50em") && in_text.contains("inset: (top: 0.20em, bottom: 0.08em)"),
            "inline text groupChr limLow must use 0.50em script limit, got: {in_text}"
        );

        let standalone = omml_to_typst_ctx(root, false, false, false, false, false);
        assert!(
            !standalone.contains("size: 0.50em") && standalone.contains("top: 0.28em"),
            "standalone inline groupChr must keep default inset, got: {standalone}"
        );
    }

    #[test]
    fn omml_display_underbrace_uses_measured_text_label_height() {
        let group = r#"<m:groupChr><m:e><m:r><m:t>x</m:t></m:r></m:e></m:groupChr>"#;
        let render = |brace, display, in_table| {
            let xml = format!(
                r#"<m:oMath {M_NS_DECL}><m:limLow><m:e>{brace}</m:e><m:lim><m:r><m:t>Тип</m:t></m:r></m:lim></m:limLow></m:oMath>"#
            );
            let doc = Document::parse(&xml).unwrap();
            omml_to_typst_ex(doc.root_element(), display, in_table, true, false)
        };
        let measured = render(group, true, false);
        assert!(measured.contains("underbrace(x)") && measured.contains("#box[#text(size: 0.72em)"), "{measured}");
        for preserved in [render(group, false, false), render(group, true, true)] {
            assert!(preserved.contains("top: 0.25em, bottom: 0.15em"), "{preserved}");
        }
        let above = group.replace("<m:groupChr>", r#"<m:groupChr><m:groupChrPr><m:pos m:val="top"/></m:groupChrPr>"#);
        let retained = render(above.as_str(), true, false);
        assert!(retained.contains("overbrace(x)") && retained.contains("top: 0.25em"), "{retained}");
    }

    #[test]
    fn distributed_numbered_row_separates_the_label_from_the_math_content() {
        let make = |mode, run_properties: &str| {
            let input = format!(r#"<m:oMathPara {M_NS_DECL}><m:oMath><m:eqArr>
                <m:eqArrPr><m:maxDist m:val="{mode}"/></m:eqArrPr><m:e>
                <m:r><m:t>x</m:t></m:r><m:r>{run_properties}<m:t>#</m:t></m:r>
                <m:d><m:e><m:r><m:t>7</m:t></m:r></m:e></m:d>
                </m:e></m:eqArr></m:oMath></m:oMathPara>"#);
            let doc = Document::parse(&input).unwrap();
            numbered_display_row(doc.root_element(), 300.0)
        };
        let code = make("1", "").unwrap();
        assert!(
            code.contains("box[$ display(x) $]")
                && !code.contains("mat(delim: #none,")
                && code.contains("display((7))"),
            "{code}"
        );
        assert!(make("0", "").is_none());
        assert!(make("1", "<m:rPr><m:lit/></m:rPr>").is_none());
    }

    #[test]
    fn math_punctuation_and_braces_use_explicit_classes_without_breaking_decimals() {
        let semi = parse_omml("<m:r><m:t>x&lt;0; y&gt;0.</m:t></m:r>");
        assert!(semi.contains(r#"class("punctuation", ";")"#), "{semi}");
        assert!(semi.contains(r#"class("punctuation", ".")"#), "{semi}");

        let braces = parse_omml("<m:r><m:t>{a+b}.</m:t></m:r>");
        assert!(braces.contains(r#"class("opening", "{")"#), "{braces}");
        assert!(braces.contains(r#"class("closing", "}")"#), "{braces}");
        assert!(braces.contains(r#"class("punctuation", ".")"#), "{braces}");

        let dec = parse_omml("<m:r><m:t>3.14+0.5</m:t></m:r>");
        assert!(dec.contains("3.14") && dec.contains("0.5"), "{dec}");
        assert!(!dec.contains(r#"class("punctuation", ".")"#), "{dec}");
    }

    #[test]
    fn table_cell_one_sided_cases_array_uses_compact_matrix_row_gap() {
        let xml = format!(
            "<m:oMathPara {M_NS_DECL}><m:oMath><m:r><m:t>x=</m:t></m:r>\
             <m:d><m:dPr><m:begChr m:val=\"&#x7b;\"/><m:endChr m:val=\"\"/></m:dPr>\
             <m:e><m:eqArr><m:e><m:r><m:t>a=1</m:t></m:r></m:e><m:e><m:r><m:t>b=2</m:t></m:r></m:e></m:eqArr></m:e></m:d>\
             </m:oMath></m:oMathPara>"
        );
        let doc = Document::parse(&xml).unwrap();
        let in_table = omml_to_typst(doc.root_element(), true, true);
        assert!(in_table.contains("row-gap: #(653em / 2048)"), "{in_table}");
        let outside_table = omml_to_typst(doc.root_element(), true, false);
        assert!(outside_table.contains("row-gap: #0.85em"), "{outside_table}");
    }

    #[test]
    fn omml_one_sided_cases_brace_spans_the_equation_array() {
        let x = "<m:e><m:r><m:t>x=1</m:t></m:r></m:e>";
        let y = "<m:e><m:r><m:t>y=2</m:t></m:r></m:e>";
        let array = |beg, end, rows, prefix| {
            parse_omml(&format!(
                r#"{prefix}<m:d><m:dPr><m:begChr m:val="{beg}"/><m:endChr m:val="{end}"/></m:dPr><m:e><m:eqArr>{rows}</m:eqArr></m:e></m:d>"#
            ))
        };
        let rows = format!("{x}{y}");
        let relation = "<m:r><m:t>f=</m:t></m:r>";
        let left = array("{", "", rows.as_str(), relation);
        let right = array("", "}", rows.as_str(), relation);
        assert!(left.contains(r"lr(size: #100%, \{ mat("), "{left}");
        assert!(right.contains(r" \})"), "{right}");
        assert!(left.contains("row-gap: #0.85em") && right.contains("row-gap: #0.85em"));
        let one = array("{", "", x, relation);
        assert!(one.contains(r#"class("opening", "{") x = 1"#), "{one}");
        let standalone = array("{", "", rows.as_str(), "");
        assert!(standalone.contains(r#"class("opening", "{") mat("#), "{standalone}");
        let stack = format!(r#"{x}<m:e><m:f><m:fPr><m:type m:val="noBar"/></m:fPr><m:num><m:r><m:t>n</m:t></m:r></m:num><m:den><m:r><m:t>k</m:t></m:r></m:den></m:f></m:e>"#);
        let preserved = array("{", "", stack.as_str(), relation);
        assert!(preserved.contains(r#"class("opening", "{") mat("#) && preserved.contains("row-gap: #0.45em"), "{preserved}");
    }

    #[test]
    fn omml_widely_spaced_inline_cases_keep_display_row_metrics() {
        let frac = "<m:f><m:num><m:r><m:t>a</m:t></m:r></m:num><m:den><m:r><m:t>b</m:t></m:r></m:den></m:f>";
        let rows = format!("<m:e>{frac}</m:e><m:e><m:r><m:t>c</m:t></m:r></m:e>");
        let render = |rows, closing, display, table, wide, inline| {
            let xml = format!(
                r#"<m:oMath {M_NS_DECL}><m:d><m:dPr><m:begChr m:val="{{"/><m:endChr m:val="{closing}"/></m:dPr><m:e><m:eqArr>{rows}</m:eqArr></m:e></m:d></m:oMath>"#
            );
            let doc = Document::parse(&xml).unwrap();
            omml_to_typst_ctx(doc.root_element(), display, table, wide, false, inline)
        };
        let expanded = render(rows.as_str(), "", false, false, true, true);
        assert!(expanded.contains("display(frac(") && expanded.contains("; display(c)"), "{expanded}");
        for compact in [
            render(rows.as_str(), "", false, false, false, true),
            render(rows.as_str(), "", false, false, true, false),
            render(rows.as_str(), "", true, false, true, false),
            render(rows.as_str(), "", false, true, true, false),
            render(rows.as_str(), "}", false, false, true, true),
        ] {
            assert!(!compact.contains("display(frac(") && !compact.contains("; display(c)"), "{compact}");
        }
    }

    #[test]
    fn omml_large_para_sz_groupchr_uses_dedicated_vertical_inset() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}><m:limLow><m:e><m:groupChr><m:e><m:r><m:t>Z</m:t></m:r></m:e></m:groupChr></m:e><m:lim><m:r><m:t>m</m:t></m:r></m:lim></m:limLow></m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let root = doc.root_element();

        let large = omml_to_typst_ex(root, true, true, true, true);
        assert!(
            large.contains("attach(limits(") && !large.is_empty(),
            "large_para_sz limLow must compile cleanly: {large}"
        );
    }

    #[test]
    fn omml_display_para_wraps_overlong_equation_at_top_level_operators() {
        let terms: String = (1..=12)
            .map(|i| format!("<m:r><m:t>+k{i}P{i}</m:t></m:r>"))
            .collect();
        let xml = format!(
            "<m:oMathPara {M_NS_DECL}><m:oMath><m:r><m:t>P</m:t></m:r><m:r><m:t>=</m:t></m:r>{terms}</m:oMath></m:oMathPara>"
        );
        let doc = Document::parse(&xml).unwrap();
        let root = doc.root_element();

        let wrapped = omml_to_typst_ctx_ex(root, true, false, false, false, false, Some(22.0), false);
        assert!(
            wrapped.contains(" \\ "),
            "overlong oMathPara exceeding max_em must wrap at top-level operators: {wrapped}"
        );

        let spaced = omml_to_typst_ctx_ex(root, true, false, true, false, false, Some(22.0), false);
        assert_eq!(spaced, wrapped, "wrapped rows already apply the paragraph leading");

        let wide = omml_to_typst_ctx_ex(root, true, false, false, false, false, Some(120.0), false);
        assert!(
            !wide.contains(" \\ "),
            "equation fitting inside max_em must stay on a single line: {wide}"
        );
    }

    #[test]
    fn fenced_fraction_with_equation_label_reserves_display_leading() {
        let convert = |before, after| {
            let xml = format!(
                r#"<w:body {M_NS_DECL}><w:p>{before}<m:oMath><m:d><m:e>
                    <m:f><m:num><m:r><m:t>x</m:t></m:r></m:num>
                         <m:den><m:r><m:t>y</m:t></m:r></m:den></m:f>
                </m:e></m:d></m:oMath>{after}</w:p></w:body>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let equation = doc.descendants().find(|n| is_m(*n, "oMath")).unwrap();
            omml_to_typst_ctx_ex(equation, false, false, false, false, true, None, false)
        };
        let label = "<w:r><w:t>(Appendix </w:t></w:r><w:r><w:t>A.3)</w:t></w:r>";
        assert!(convert("", label).contains("y: 953em / 4096"));
        assert!(!convert("<w:r><w:t>Let </w:t></w:r>", label).contains("953em"));
        assert!(!convert("", "<w:r><w:t> is the ratio.</w:t></w:r>").contains("953em"));
    }

    #[test]
    fn table_fraction_continuation_keeps_default_group_alignment() {
        let fraction = "<m:f><m:num><m:r><m:t>a</m:t></m:r></m:num>\
                        <m:den><m:r><m:t>b</m:t></m:r></m:den></m:f>";
        let wrap = |properties| {
            let xml = format!(
                r#"<m:oMathPara {M_NS_DECL}>{properties}<m:oMath>
                    <m:r><m:t>x=</m:t></m:r>
                    <m:d><m:e>{fraction}<m:r><m:t>+</m:t></m:r>{fraction}</m:e></m:d>
                </m:oMath></m:oMathPara>"#
            );
            let doc = Document::parse(&xml).unwrap();
            break_fenced_table_product(doc.root_element(), "$x$", 80.0).unwrap()
        };
        let default_jc = wrap("");
        assert!(
            default_jc.contains("calc.min(72pt, width - last_width)")
                && default_jc.contains("box(width: group_width)")
                && default_jc.contains("#linebreak()#h(continuation)#last")
                && default_jc.contains("653em / 4096"),
            "{default_jc}"
        );
        let explicit_center = wrap(r#"<m:oMathParaPr><m:jc m:val="center"/></m:oMathParaPr>"#);
        assert!(explicit_center.contains("[#first#linebreak()#last]"), "{explicit_center}");
        assert!(!explicit_center.contains("group_width"), "{explicit_center}");
    }

    #[test]
    fn wrapped_display_measures_additive_breaks_and_indents_the_group() {
        let term = r#"<m:nary><m:naryPr><m:limLoc m:val="undOvr"/>
            <m:supHide m:val="1"/></m:naryPr><m:sub><m:r><m:t>i</m:t></m:r></m:sub>
            <m:sup/><m:e><m:r><m:t>abcdefghij</m:t></m:r></m:e></m:nary>"#;
        for (properties, group) in [
            ("", true),
            (r#"<m:oMathParaPr><m:jc m:val="centerGroup"/></m:oMathParaPr>"#, true),
            (r#"<m:oMathParaPr><m:jc m:val="center"/></m:oMathParaPr>"#, false),
        ] {
            let xml = format!(
                r#"<m:oMathPara {M_NS_DECL}>{properties}<m:oMath>{term}
                    <m:r><m:t>+</m:t></m:r>{term}<m:r><m:t>+</m:t></m:r>{term}
                </m:oMath></m:oMathPara>"#,
            );
            let doc = Document::parse(&xml).unwrap();
            let para = doc.root_element();
            let equation = child_m(para, "oMath").unwrap();
            let children: Vec<_> = equation.children().filter(Node::is_element).collect();
            let measured = measured_center_group(equation, &children, 1, 25.0, "$fallback$");
            assert_eq!(measured.is_some(), group);
            if let Some(output) = measured {
                assert!(output.contains("measure(original).width <= width"), "{output}");
                assert!(output.contains("calc.min(72pt, width - last_width)"), "{output}");
                assert!(output.contains("#align(left)[#first#linebreak()#h(indent)#last]"));
                assert!(output.contains("[$fallback$]"), "{output}");
            }
        }
    }

    #[test]
    fn table_fenced_fraction_keeps_leading_when_it_fits() {
        let term = "<m:f><m:num><m:r><m:t>a</m:t></m:r></m:num>\
                    <m:den><m:r><m:t>b</m:t></m:r></m:den></m:f>";
        let xml = format!(
            r#"<m:oMathPara {M_NS_DECL}><m:oMath><m:r><m:t>x=</m:t></m:r>
                <m:d><m:e>{term}<m:r><m:t>+</m:t></m:r>{term}</m:e></m:d>
            </m:oMath></m:oMathPara>"#,
        );
        let doc = Document::parse(&xml).unwrap();
        let paragraph = doc.root_element();
        let natural = omml_to_typst(paragraph, true, true);
        let equation = break_fenced_table_product(paragraph, &natural, 120.0).unwrap();
        assert!(
            equation.contains("let row(x) = box(inset: (y: 653em / 4096)")
                && equation.contains("<= width { row(original) }")
                && equation.contains("let first = row(")
                && equation.contains("let last = row("),
            "{equation}"
        );
    }

    #[test]
    fn omml_decodes_w_sym_inside_math_run() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:t>a</m:t><w:sym w:font=\"Symbol\" w:char=\"F0B4\"/><m:t>b</m:t><w:sym w:font=\"Symbol\" w:char=\"F0BB\"/><m:t>c</m:t></m:r>\
             </m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(
            out.contains("times") && out.contains("approx"),
            "w:sym F0B4/F0BB inside <m:r> must decode to times and approx: {out}"
        );
    }

    #[test]
    fn omml_cyrillic_run_detaches_trailing_equals_operator() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}><m:r><m:t>%С=</m:t></m:r><m:f><m:num><m:r><m:t>1</m:t></m:r></m:num><m:den><m:r><m:t>2</m:t></m:r></m:den></m:f></m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(
            out.contains("\"%С\" ="),
            "trailing '=' in Cyrillic math run must detach as math operator: {out}"
        );
    }

    #[test]
    fn nested_standalone_underbrace_uses_intrinsic_script_labels() {
        let brace = |base: &str, label: &str| format!(
            r#"<m:limLow><m:e><m:groupChr><m:e>{base}</m:e></m:groupChr></m:e>
                <m:lim><m:r><m:t>{label}</m:t></m:r></m:lim></m:limLow>"#
        );
        let single = brace("<m:r><m:t>x</m:t></m:r>", "n");
        let nested = brace(&single, "k");
        let math = format!(r#"<m:oMath {M_NS_DECL}>{nested}</m:oMath>"#);
        let doc = Document::parse(&math).unwrap();
        let node = doc.root_element();
        let body = omml_to_typst_ctx_ex(node, false, false, false, false, false, None, false);
        assert_eq!(body.matches("b: script(").count(), 2, "{body}");
        for (table, prose) in [(true, false), (false, true)] {
            let output = omml_to_typst_ctx_ex(node, false, table, false, false, prose, None, false);
            assert!(!output.contains("b: script("), "{output}");
        }
        let siblings = parse_omml(&format!("{single}{single}"));
        assert!(!siblings.contains("b: script("), "{siblings}");
    }

    #[test]
    fn nested_text_underbrace_rises_only_at_the_outer_limit() {
        let brace = |base: &str| format!(
            r#"<m:limLow><m:e><m:groupChr><m:e>{base}</m:e></m:groupChr></m:e>
                <m:lim><m:r><m:t>Метка</m:t></m:r></m:lim></m:limLow>"#
        );
        let first = brace("<m:r><m:t>x</m:t></m:r>");
        let three = brace(&brace(&first));
        let math = format!(r#"<m:oMath {M_NS_DECL}>{three}</m:oMath>"#);
        let doc = Document::parse(&math).unwrap();
        let node = doc.root_element();
        let body = omml_to_typst_ctx_ex(node, false, false, false, false, false, None, false);
        assert_eq!(body.matches("#move(dy: -0.25em)").count(), 1, "{body}");
        assert_eq!(body.matches("bottom: 0.15em").count(), 3, "{body}");
        assert!(!parse_omml(&format!("{first}{first}")).contains("#move(dy:"));
        for (display, table) in [(true, false), (false, true)] {
            let body = omml_to_typst_ctx_ex(node, display, table, false, false, false, None, false);
            assert!(!body.contains("#move(dy:"), "{body}");
        }
    }

    #[test]
    fn omml_text_style_matrix_keeps_full_size_cells_and_a_shared_baseline() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}><m:d><m:e><m:m>\
             <m:mr><m:e><m:r><m:t>m</m:t></m:r></m:e></m:mr>\
             <m:mr><m:e><m:r><m:t>2</m:t></m:r></m:e></m:mr>\
             </m:m></m:e></m:d></m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let root = doc.root_element();

        let standalone = omml_to_typst_ctx_ex(root, false, false, false, false, false, None, false);
        assert!(has_text_style_matrix_stack(root));
        assert!(
            standalone.contains("binom(display(m), display(2))") && !standalone.contains("#box("),
            "text-style matrix must keep full-size cells on the equation baseline: {standalone}"
        );
        let display = omml_to_typst_ctx_ex(root, true, false, false, false, false, None, false);
        assert!(display.contains("display(binom(m, 2))"), "{display}");

        let inline_text = omml_to_typst_ctx_ex(root, false, false, false, false, true, None, false);
        assert!(
            inline_text.contains("mat(") && !inline_text.contains("display(binom("),
            "inline-in-text 2x1 <m:d><m:m> must keep mat(...) layout: {inline_text}"
        );

        let in_table = omml_to_typst_ctx_ex(root, false, true, false, false, false, None, false);
        assert!(
            in_table.contains("mat(") && !in_table.contains("display(binom("),
            "in-table 2x1 <m:d><m:m> must keep mat(...) layout: {in_table}"
        );
    }

    #[test]
    fn omml_preserves_double_equals_and_compound_operators_in_cyrillic_run() {
        for (xml_txt, expected) in [
            ("С==", "С=="),
            ("С:=", "С:="),
            ("С!=", "С!="),
            ("С&lt;=", "С<="),
            ("С&gt;=", "С>="),
        ] {
            let xml = format!("<m:oMath {M_NS_DECL}><m:r><m:t>{xml_txt}</m:t></m:r></m:oMath>");
            let doc = Document::parse(&xml).unwrap();
            let out = omml_to_typst(doc.root_element(), false, false);
            assert!(
                out.contains(expected),
                "compound operator '{expected}' must not be mangled or lose '=': {out}"
            );
        }
    }

    #[test]
    fn omml_w_sym_wingdings_uses_clean_bullet_not_symbol_map() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}><m:r><w:sym w:font=\"Wingdings\" w:char=\"F0A7\"/></m:r></m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        // Wingdings F0A7 -> '▪' (а не '♣' из Symbol 0xA7!).
        assert!(
            out.contains('▪') && !out.contains('♣'),
            "Wingdings F0A7 inside <m:r> must map via clean_bullet, not Symbol map: {out}"
        );
    }

    #[test]
    fn omml_2x1_matrix_with_nested_fraction_skips_fixed_height_box() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}><m:d><m:e><m:m>\
             <m:mr><m:e><m:f><m:num><m:r><m:t>a</m:t></m:r></m:num><m:den><m:r><m:t>b</m:t></m:r></m:den></m:f></m:e></m:mr>\
             <m:mr><m:e><m:r><m:t>c</m:t></m:r></m:e></m:mr>\
             </m:m></m:e></m:d></m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst_ctx_ex(doc.root_element(), false, false, false, false, false, None, false);
        assert!(
            !out.contains("height: 1.90em") && out.contains("mat("),
            "2x1 matrix containing nested fraction must not be clipped by fixed 1.90em box: {out}"
        );
    }

    #[test]
    fn omml_fraction_branch_scales_smaller_run_size_relative_to_ctrl_sz() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}><m:f>\
             <m:fPr><m:ctrlPr><w:rPr><w:sz w:val=\"26\"/><w:szCs w:val=\"26\"/></w:rPr></m:ctrlPr></m:fPr>\
             <m:num><m:r><w:rPr><w:szCs w:val=\"24\"/></w:rPr><m:t>1232,74-1210,48</m:t></m:r></m:num>\
             <m:den><m:r><w:rPr><w:sz w:val=\"26\"/><w:szCs w:val=\"26\"/></w:rPr><m:t>1232,74</m:t></m:r></m:den>\
             </m:f></m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(
            out.contains("#text(size: 0.923em)"),
            "fraction numerator with 12pt run size under 13pt ctrlPr must scale to 0.923em: {out}"
        );
    }

    #[test]
    fn omml_script_alphabet_maps_to_typst_math_variants() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:rPr><m:scr m:val=\"script\"/></m:rPr><m:t>L</m:t></m:r>\
             <m:r><m:rPr><m:scr m:val=\"double-struck\"/></m:rPr><m:t>R</m:t></m:r>\
             <m:r><m:rPr><m:scr m:val=\"fraktur\"/></m:rPr><m:t>g</m:t></m:r>\
             </m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(out.contains("cal(L)"), "script L must map to cal(L): {out}");
        assert!(out.contains("bb(R)"), "double-struck R must map to bb(R): {out}");
        assert!(out.contains("frak(g)"), "fraktur g must map to frak(g): {out}");
    }

    #[test]
    fn omml_uniform_and_partial_highlight_and_color_wrap_runs() {
        let uniform = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><w:rPr><w:highlight w:val=\"yellow\"/><w:color w:val=\"C00000\"/></w:rPr><m:t>a+b</m:t></m:r>\
             </m:oMath>"
        );
        let doc = Document::parse(&uniform).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(
            out.contains("#box(fill: rgb(\"#FFFF00\"))") && out.contains("#text(fill: rgb(\"#C00000\"))"),
            "uniform highlight and color must wrap the equation: {out}"
        );

        let partial = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:t>x=</m:t></m:r>\
             <m:r><w:rPr><w:highlight w:val=\"yellow\"/></w:rPr><m:t>y</m:t></m:r>\
             <m:r><w:rPr><w:highlight w:val=\"yellow\"/></w:rPr><m:t>+1</m:t></m:r>\
             </m:oMath>"
        );
        let doc2 = Document::parse(&partial).unwrap();
        let out2 = omml_to_typst(doc2.root_element(), false, false);
        assert_eq!(
            out2.matches("#box(fill: rgb(\"#FFFF00\"))").count(),
            1,
            "adjacent highlighted runs must coalesce into a single box: {out2}"
        );
    }

    #[test]
    fn omml_eqarr_alignment_ampersand_and_nested_unwrap() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}><m:eqArr><m:e><m:eqArr>\
             <m:e><m:r><m:t>a&amp;=1</m:t></m:r></m:e>\
             <m:e><m:r><m:t>b&amp;=2</m:t></m:r></m:e>\
             </m:eqArr></m:e></m:eqArr></m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), true, false);
        assert_eq!(out.matches("mat(").count(), 1, "single-row wrapper eqArr must unwrap: {out}");
        assert!(out.contains(" & "), "eqArr must preserve alignment '&': {out}");
    }

    #[test]
    fn omml_nested_single_column_matrices_flatten_with_quad_between_columns() {
        let col = "<m:m><m:mr><m:e><m:r><m:t>0</m:t></m:r></m:e></m:mr>\
                   <m:mr><m:e><m:m><m:mr><m:e><m:r><m:t>1</m:t></m:r></m:e></m:mr>\
                   <m:mr><m:e><m:r><m:t>2</m:t></m:r></m:e></m:mr></m:m></m:e></m:mr></m:m>";
        let xml = format!("<m:oMath {M_NS_DECL}>{col}{col}</m:oMath>");
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(
            out.contains("row-gap: #(653em / 2048)") && out.contains(" quad "),
            "nested single-col matrices must flatten and separate adjacent columns with quad: {out}"
        );
        assert_eq!(out.matches("mat(").count(), 2, "inner single-col matrix must be flattened: {out}");
    }

    #[test]
    fn omml_compound_script_base_splits_tall_prefix_from_trailing_variable() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}><m:sSup>\
             <m:e><m:f><m:num><m:r><m:t>1</m:t></m:r></m:num><m:den><m:r><m:t>2</m:t></m:r></m:den></m:f><m:r><m:t>v</m:t></m:r></m:e>\
             <m:sup><m:r><m:t>2</m:t></m:r></m:sup>\
             </m:sSup></m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(
            out.contains("frac(1, 2) attach(v, t: 2)"),
            "superscript must attach to trailing variable v rather than fraction+v: {out}"
        );
    }

    #[test]
    fn omml_open_brace_inline_cases_stretches_and_uses_compact_row_gap() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:t>x</m:t></m:r>\
             <m:d><m:dPr><m:begChr m:val=\"{{\"/><m:endChr m:val=\"\"/></m:dPr><m:e><m:eqArr>\
             <m:e><m:r><m:t>a=1</m:t></m:r></m:e>\
             <m:e><m:r><m:t>b=2</m:t></m:r></m:e>\
             </m:eqArr></m:e></m:d></m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(
            out.contains(r"lr(size: #100%, \{")
                && out.contains("row-gap: #(653em / 2048)")
                && out.contains("inline("),
            "open brace cases after preceding element must stretch and use compact inline row-gap: {out}"
        );
    }

    #[test]
    fn omml_trailing_space_between_digits_inserts_med_space() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:t xml:space=\"preserve\">3.6 </m:t></m:r>\
             <m:sSup><m:e><m:r><m:t>10</m:t></m:r></m:e><m:sup><m:r><m:t>6</m:t></m:r></m:sup></m:sSup>\
             </m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(
            out.contains("3.6 med attach(10, t: 6)"),
            "explicit space between adjacent numeric runs must be preserved with med: {out}"
        );
    }

    #[test]
    fn omml_preserves_explicit_spaces_in_runs_and_between_words() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:t>For</m:t></m:r>\
             <m:r><m:t xml:space=\"preserve\"> </m:t></m:r>\
             <m:r><m:t>α</m:t></m:r>\
             <m:d><m:dPr><m:begChr m:val=\"[\"/><m:endChr m:val=\"]\"/></m:dPr>\
             <m:e><m:r><m:t>per kg</m:t></m:r></m:e></m:d>\
             </m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(
            out.contains("thin α") && out.contains("r thin k"),
            "explicit whitespace runs and inter-word spaces must emit thin: {out}"
        );
    }

    #[test]
    fn omml_plain_style_keeps_alphanumeric_codes_and_words_together() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:sSubSup>\
               <m:e><m:r><m:rPr><m:sty m:val=\"p\"/></m:rPr><m:t>N</m:t></m:r></m:e>\
               <m:sub><m:r><m:rPr><m:sty m:val=\"p\"/></m:rPr><m:t>l a s,2023</m:t></m:r></m:sub>\
               <m:sup><m:r><m:rPr><m:sty m:val=\"p\"/></m:rPr><m:t>GBD2023</m:t></m:r></m:sup>\
             </m:sSubSup>\
             <m:r><m:rPr><m:sty m:val=\"p\"/></m:rPr><m:t xml:space=\"preserve\">;    </m:t></m:r>\
             <m:r><m:rPr><m:sty m:val=\"p\"/></m:rPr><m:t>all−cause</m:t></m:r>\
             </m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(
            out.contains("\"GBD2023\"")
                && out.contains("\"all−cause\"")
                && out.contains("#h(0.881em)"),
            "plain style must keep GBD2023 and hyphenated all−cause intact and preserve multi-space gaps: {out}"
        );
    }

    #[test]
    fn omml_partial_highlight_in_subscript_does_not_promote_to_display() {
        let xml = format!(
            "<m:oMathPara {M_NS_DECL}>\
             <m:oMath>\
             <m:r><w:rPr><w:highlight w:val=\"yellow\"/></w:rPr><m:t>.</m:t></m:r>\
             <m:sSub>\
               <m:e><m:r><w:rPr><w:highlight w:val=\"yellow\"/></w:rPr><m:t>Q</m:t></m:r></m:e>\
               <m:sub>\
                 <m:r><w:rPr><w:highlight w:val=\"yellow\"/></w:rPr><m:t>BoP</m:t></m:r>\
                 <m:r><m:t>,EL</m:t></m:r>\
               </m:sub>\
             </m:sSub>\
             </m:oMath></m:oMathPara>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), true, false);
        assert!(
            !out.contains("#box(fill: rgb(\"#FFFF00\"))[$display("),
            "partial highlight on simple run/subscript must not wrap in display(): {out}"
        );
    }

    #[test]
    fn omml_preserves_leading_and_pre_paren_multi_space_equation_numbers() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:t>x</m:t></m:r>\
             <m:r><m:t xml:space=\"preserve\">          (2)</m:t></m:r>\
             <m:r><m:t xml:space=\"preserve\">+C      (4)</m:t></m:r>\
             </m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(
            out.contains("#h(2.202em)") && out.contains("#h(1.321em)"),
            "multi-space equation number gaps must be preserved: {out}"
        );
    }

    #[test]
    fn omml_mixed_run_colors_preserve_per_segment_color_and_compile_in_typst() {
        let xml = format!(
            "<m:oMathPara {M_NS_DECL}><m:oMath>\
             <m:sSub><m:e><m:r><m:t>EC</m:t></m:r></m:e><m:sub><m:r><m:t>r,GV</m:t></m:r></m:sub></m:sSub>\
             <m:r><m:t>=</m:t></m:r>\
             <m:f>\
               <m:num>\
                 <m:sSub><m:e><m:r><w:rPr><w:color w:val=\"4472C4\"/></w:rPr><m:t>r</m:t></m:r></m:e>\
                 <m:sub><m:r><w:rPr><w:color w:val=\"4472C4\"/></w:rPr><m:t>0</m:t></m:r></m:sub></m:sSub>\
                 <m:r><w:rPr><w:color w:val=\"4472C4\"/></w:rPr><m:t>Mg</m:t></m:r>\
                 <m:sSub><m:e><m:r><w:rPr><w:color w:val=\"ED7D31\"/></w:rPr><m:t>J</m:t></m:r></m:e>\
                 <m:sub><m:r><w:rPr><w:color w:val=\"ED7D31\"/></w:rPr><m:t>1,GV</m:t></m:r></m:sub></m:sSub>\
               </m:num>\
               <m:den>\
                 <m:sSub><m:e><m:r><w:rPr><w:color w:val=\"808080\"/></w:rPr><m:t>Λ</m:t></m:r></m:e>\
                 <m:sub><m:r><w:rPr><w:color w:val=\"808080\"/></w:rPr><m:t>GV</m:t></m:r></m:sub></m:sSub>\
               </m:den>\
             </m:f>\
             </m:oMath></m:oMathPara>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), true, false);
        assert!(
            out.contains("#rgb(\"#4472C4\")")
                && out.contains("#rgb(\"#ED7D31\")")
                && out.contains("#rgb(\"#808080\")"),
            "mixed run colors must all be emitted: {out}"
        );
        let env = crate::world::SharedTypstEnv::init();
        let compiled = env.compile_to_document(
            format!("#set page(width: 240pt, height: 120pt)\n{out}"),
            std::collections::HashMap::new(),
            &[],
            15,
            0.0,
        );
        assert!(
            compiled.is_ok(),
            "mixed-color math must compile cleanly in Typst: {:?}\nsource={out}",
            compiled.err()
        );
        // Colon at top level must fall back to #text(fill: rgb(...))[$...$] so Typst does not parse named arg.
        let colon_xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:t>f</m:t></m:r>\
             <m:r><w:rPr><w:color w:val=\"4472C4\"/></w:rPr><m:t>a:b</m:t></m:r>\
             </m:oMath>"
        );
        let cdoc = Document::parse(&colon_xml).unwrap();
        let cout = omml_to_typst(cdoc.root_element(), false, false);
        let ccomp = env.compile_to_document(
            format!("#set page(width: 240pt, height: 120pt)\n{cout}"),
            std::collections::HashMap::new(),
            &[],
            15,
            0.0,
        );
        assert!(
            ccomp.is_ok(),
            "mixed-color math with top-level colon must compile cleanly: {:?}\nsource={cout}",
            ccomp.err()
        );
    }

    #[test]
    fn omml_phantom_handles_show_zero_metrics_empty_and_compiles_to_pdf() {
        let env = crate::world::SharedTypstEnv::init();

        // Hidden phantom (m:show="0"): emits #hide[$...$] and compiles cleanly to PDF.
        let hidden_xml = format!(
            "<m:oMathPara {M_NS_DECL}><m:oMath>\
             <m:r><m:t>a+</m:t></m:r>\
             <m:phant><m:phantPr><m:show m:val=\"0\"/></m:phantPr>\
             <m:e><m:f><m:num><m:r><m:t>1</m:t></m:r></m:num><m:den><m:r><m:t>2</m:t></m:r></m:den></m:f></m:e></m:phant>\
             <m:r><m:t>=b</m:t></m:r>\
             </m:oMath></m:oMathPara>"
        );
        let hidden_doc = Document::parse(&hidden_xml).unwrap();
        let hidden_out = omml_to_typst(hidden_doc.root_element(), true, false);
        assert!(
            hidden_out.contains("#hide[$display(") && !hidden_out.contains(" hide("),
            "hidden phantom must use #hide[...] in Typst math mode: {hidden_out}"
        );
        let (pdf, pages) = env
            .compile_to_pdf_with_stats(
                format!("#set page(width: 240pt, height: 120pt)\n{hidden_out}"),
                std::collections::HashMap::new(),
                15,
            )
            .expect("hidden phantom must compile to PDF");
        assert!(pdf.starts_with(b"%PDF-1.") && pages == 1);

        // Omitted m:show (ECMA-376 §22.1.2.96 default = shown) and explicit m:show="1".
        for pr in ["", "<m:phantPr/>", "<m:phantPr><m:show m:val=\"1\"/></m:phantPr>"] {
            let shown_xml = format!(
                "<m:oMath {M_NS_DECL}><m:phant>{pr}<m:e><m:r><m:t>x+y</m:t></m:r></m:e></m:phant></m:oMath>"
            );
            let doc = Document::parse(&shown_xml).unwrap();
            let out = omml_to_typst(doc.root_element(), false, false);
            assert!(
                !out.contains("hide"),
                "visible phantom ({pr}) must not wrap in #hide: {out}"
            );
            let (pdf, pages) = env
                .compile_to_pdf_with_stats(
                    format!("#set page(width: 240pt, height: 120pt)\n{out}"),
                    std::collections::HashMap::new(),
                    15,
                )
                .expect("visible phantom must compile to PDF");
            assert!(pdf.starts_with(b"%PDF-1.") && pages == 1);
        }

        // Zero-width hidden phantom (\vphantom) and zero-height hidden phantom (\hphantom).
        let vphant_xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:t>A</m:t></m:r>\
             <m:phant><m:phantPr><m:show m:val=\"0\"/><m:zeroWid m:val=\"1\"/></m:phantPr>\
             <m:e><m:r><m:t>MMMMM</m:t></m:r></m:e></m:phant>\
             <m:r><m:t>B</m:t></m:r>\
             </m:oMath>"
        );
        let vdoc = Document::parse(&vphant_xml).unwrap();
        let vout = omml_to_typst(vdoc.root_element(), false, false);
        assert!(
            vout.contains("#box(width: 0pt)[#box[#hide[") && !vout.contains(" hide("),
            "zeroWid phantom must emit zero-width hidden box: {vout}"
        );
        let (vpdf, vpages) = env
            .compile_to_pdf_with_stats(
                format!("#set page(width: 240pt, height: 120pt)\n{vout}"),
                std::collections::HashMap::new(),
                15,
            )
            .expect("zeroWid phantom must compile to PDF");
        assert!(vpdf.starts_with(b"%PDF-1.") && vpages == 1);

        let hphant_xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:phant><m:phantPr><m:show m:val=\"0\"/><m:zeroAsc/><m:zeroDesc/></m:phantPr>\
             <m:e><m:r><m:t>x</m:t></m:r></m:e></m:phant>\
             </m:oMath>"
        );
        let hdoc = Document::parse(&hphant_xml).unwrap();
        let hout = omml_to_typst(hdoc.root_element(), false, false);
        assert!(
            hout.contains("#box(height: 0pt, baseline: 0pt)[#hide["),
            "zeroAsc+zeroDesc phantom must emit zero-height hidden box: {hout}"
        );
        let (hpdf, hpages) = env
            .compile_to_pdf_with_stats(
                format!("#set page(width: 240pt, height: 120pt)\n{hout}"),
                std::collections::HashMap::new(),
                15,
            )
            .expect("zeroAsc+zeroDesc phantom must compile to PDF");
        assert!(hpdf.starts_with(b"%PDF-1.") && hpages == 1);

        // Verify layout geometry: hidden phantom preserves horizontal width while zeroWid collapses it.
        let max_text_x = |src: String| -> f64 {
            fn walk(frame: &typst::layout::Frame, ox: f64, out: &mut f64) {
                for (pt, item) in frame.items() {
                    let x = ox + pt.x.to_pt();
                    match item {
                        typst::layout::FrameItem::Text(_) => *out = out.max(x),
                        typst::layout::FrameItem::Group(g) => walk(&g.frame, x, out),
                        _ => {}
                    }
                }
            }
            let doc = env
                .compile_to_document(
                    format!("#set page(width: 240pt, height: 120pt)\n{src}"),
                    std::collections::HashMap::new(),
                    &[],
                    15,
                    0.0,
                )
                .expect("phantom layout probe");
            let mut max_x = 0.0_f64;
            walk(&doc.pages()[0].frame, 0.0, &mut max_x);
            max_x
        };
        let wide_hidden_xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:t>A</m:t></m:r>\
             <m:phant><m:phantPr><m:show m:val=\"0\"/></m:phantPr>\
             <m:e><m:r><m:t>MMMMM</m:t></m:r></m:e></m:phant>\
             <m:r><m:t>B</m:t></m:r>\
             </m:oMath>"
        );
        let wide_doc = Document::parse(&wide_hidden_xml).unwrap();
        let wide_out = omml_to_typst(wide_doc.root_element(), false, false);
        let x_with_width = max_text_x(wide_out);
        let x_zero_width = max_text_x(vout);
        assert!(
            x_with_width > x_zero_width + 15.0,
            "hidden phantom must reserve horizontal advance while zeroWid collapses it: {x_with_width:.2} vs {x_zero_width:.2}"
        );

        // Nested phantom inside fraction and subscript must also compile cleanly to PDF.
        let nested_xml = format!(
            "<m:oMathPara {M_NS_DECL}><m:oMath>\
             <m:f>\
               <m:num><m:phant><m:phantPr><m:show m:val=\"0\"/></m:phantPr><m:e><m:r><m:t>a,b</m:t></m:r></m:e></m:phant></m:num>\
               <m:den><m:sSub><m:e><m:r><m:t>x</m:t></m:r></m:e><m:sub><m:phant><m:phantPr><m:show m:val=\"0\"/></m:phantPr><m:e><m:r><m:t>k</m:t></m:r></m:e></m:phant></m:sub></m:sSub></m:den>\
             </m:f>\
             </m:oMath></m:oMathPara>"
        );
        let ndoc = Document::parse(&nested_xml).unwrap();
        let nout = omml_to_typst(ndoc.root_element(), true, false);
        let (npdf, npages) = env
            .compile_to_pdf_with_stats(
                format!("#set page(width: 240pt, height: 120pt)\n{nout}"),
                std::collections::HashMap::new(),
                15,
            )
            .expect("nested phantom in fraction/subscript must compile to PDF");
        assert!(npdf.starts_with(b"%PDF-1.") && npages == 1);

        // Empty phantom body must produce empty output without crashing.
        let empty_xml = format!(
            "<m:oMath {M_NS_DECL}><m:r><m:t>z=</m:t></m:r>\
             <m:phant><m:phantPr><m:show m:val=\"0\"/></m:phantPr><m:e/></m:phant>\
             <m:r><m:t>1</m:t></m:r></m:oMath>"
        );
        let edoc = Document::parse(&empty_xml).unwrap();
        let eout = omml_to_typst(edoc.root_element(), false, false);
        assert!(!eout.contains("hide"), "empty phantom must omit #hide: {eout}");
        let (epdf, epages) = env
            .compile_to_pdf_with_stats(
                format!("#set page(width: 240pt, height: 120pt)\n{eout}"),
                std::collections::HashMap::new(),
                15,
            )
            .expect("empty phantom must compile to PDF");
        assert!(epdf.starts_with(b"%PDF-1.") && epages == 1);
    }

    #[test]
    fn nested_fraction_in_display_equation_uses_full_size_inner_and_compact_third_level() {
        let nested_xml = format!(
            "<m:oMathPara {M_NS_DECL}><m:oMath>\
             <m:f>\
               <m:num><m:f><m:num><m:r><m:t>a</m:t></m:r></m:num><m:den><m:r><m:t>b</m:t></m:r></m:den></m:f></m:num>\
               <m:den><m:r><m:t>c</m:t></m:r></m:den>\
             </m:f>\
             </m:oMath></m:oMathPara>"
        );
        let doc = Document::parse(&nested_xml).unwrap();
        let display_out = omml_to_typst(doc.root_element(), true, false);
        assert!(
            display_out.contains("display(frac(a, b))"),
            "first-level nested fraction in display equation must use display(frac(...)): {display_out}"
        );

        let inline_xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:f>\
               <m:num><m:f><m:num><m:r><m:t>a</m:t></m:r></m:num><m:den><m:r><m:t>b</m:t></m:r></m:den></m:f></m:num>\
               <m:den><m:r><m:t>c</m:t></m:r></m:den>\
             </m:f>\
             </m:oMath>"
        );
        let idoc = Document::parse(&inline_xml).unwrap();
        let inline_out = omml_to_typst(idoc.root_element(), false, false);
        assert!(
            !inline_out.contains("display(frac("),
            "inline equation must keep compact nested fraction without display(): {inline_out}"
        );

        let triple_xml = format!(
            "<m:oMathPara {M_NS_DECL}><m:oMath>\
             <m:f>\
               <m:num><m:f>\
                 <m:num><m:f><m:num><m:r><m:t>p</m:t></m:r></m:num><m:den><m:r><m:t>q</m:t></m:r></m:den></m:f></m:num>\
                 <m:den><m:r><m:t>r</m:t></m:r></m:den>\
               </m:f></m:num>\
               <m:den><m:r><m:t>s</m:t></m:r></m:den>\
             </m:f>\
             </m:oMath></m:oMathPara>"
        );
        let tdoc = Document::parse(&triple_xml).unwrap();
        let triple_out = omml_to_typst(tdoc.root_element(), true, false);
        assert!(
            triple_out.contains("display(frac(frac(p, q), r))"),
            "third-level fraction must not re-promote to display(frac(...)): {triple_out}"
        );
    }

    #[test]
    fn accent_preserves_authored_character_and_distinguishes_empty_from_default() {
        for (properties, expected) in [
            ("", "hat(x)"),
            ("<m:accPr><m:chr/></m:accPr>", "x"),
            (r#"<m:accPr><m:chr m:val=""/></m:accPr>"#, "x"),
            (
                r#"<m:accPr><m:chr m:val="&#x0301;"/></m:accPr>"#,
                "accent(x, \"\u{0301}\")",
            ),
        ] {
            let expression = format!(
                "<m:acc>{properties}<m:e><m:r><m:t>x</m:t></m:r></m:e></m:acc>"
            );
            assert_eq!(parse_omml(&expression), expected);
        }
    }

    #[test]
    fn math_accents_and_bars_keep_distinct_marks() {
        let acc_xml = format!(
            "<m:oMath {M_NS_DECL}><m:acc><m:accPr><m:chr m:val=\"\u{00AF}\"/></m:accPr><m:e><m:r><m:t>Y</m:t></m:r></m:e></m:acc></m:oMath>"
        );
        let acc_doc = Document::parse(&acc_xml).unwrap();
        let acc_out = omml_to_typst(acc_doc.root_element(), false, false);
        assert!(
            acc_out.contains("macron(Y)") && !acc_out.contains("overline("),
            "U+00AF in m:acc must map to macron(): {acc_out}"
        );

        let overline_xml = acc_xml.replace('\u{00AF}', "\u{203E}");
        let overline_doc = Document::parse(&overline_xml).unwrap();
        let overline_out = omml_to_typst(overline_doc.root_element(), false, false);
        assert!(overline_out.contains("overline(Y)"), "{overline_out}");

        let bar_xml = format!(
            "<m:oMath {M_NS_DECL}><m:bar><m:barPr><m:pos m:val=\"top\"/></m:barPr><m:e><m:r><m:t>Y</m:t></m:r></m:e></m:bar></m:oMath>"
        );
        let bar_doc = Document::parse(&bar_xml).unwrap();
        let bar_out = omml_to_typst(bar_doc.root_element(), false, false);
        assert!(
            bar_out.contains("overline(Y)"),
            "m:bar pos=top must continue mapping to overline(): {bar_out}"
        );
    }

    #[test]
    fn nested_display_fraction_layout_uses_full_size_with_compact_rule_gap() {
        let env = crate::world::SharedTypstEnv::init();
        let measure_nested = |body: &str| -> (f64, Vec<f64>) {
            fn walk(frame: &typst::layout::Frame, oy: f64, min_y: &mut f64, max_y: &mut f64, sizes: &mut Vec<f64>) {
                for (pt, item) in frame.items() {
                    let y = oy + pt.y.to_pt();
                    match item {
                        typst::layout::FrameItem::Text(t) => {
                            let sz = t.size.to_pt();
                            sizes.push(sz);
                            *min_y = min_y.min(y - sz);
                            *max_y = max_y.max(y);
                        }
                        typst::layout::FrameItem::Group(g) => walk(&g.frame, y, min_y, max_y, sizes),
                        _ => {}
                    }
                }
            }
            let src = format!(
                "#set page(width: 240pt, height: 180pt, margin: 10pt)\n#set text(size: 12pt)\n{body}"
            );
            let doc = env
                .compile_to_document(src, std::collections::HashMap::new(), &[], 15, 0.0)
                .expect("nested fraction layout probe");
            let mut min_y = f64::INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            let mut sizes = Vec::new();
            walk(&doc.pages()[0].frame, 0.0, &mut min_y, &mut max_y, &mut sizes);
            (max_y - min_y, sizes)
        };

        let (h_nested, sizes_nested) = measure_nested("$ display(frac(display(frac(a, b)), display(frac(c, d)))) $");
        let (h_script, sizes_script) = measure_nested("$ display(frac(inline(frac(a, b)), inline(frac(c, d)))) $");
        let (h_single, _) = measure_nested("$ display(frac(a, b)) $");

        // All four glyphs inside the nested display fraction must stay at 100% (12pt),
        // unlike inline(frac(...)) which shrinks them to script size (~8.4-8.8pt).
        assert!(
            sizes_nested.len() == 4 && sizes_nested.iter().all(|&s| (s - 12.0).abs() < 0.2),
            "nested display fraction must keep 100% text size: {sizes_nested:?}"
        );
        assert!(
            sizes_script.iter().all(|&s| s < 10.5),
            "inline nested fraction shrinks to script size: {sizes_script:?}"
        );
        // Because typst-layout uses compact inline rule shifts for fraction_depth > 0,
        // the stacked two-level fraction must be strictly more compact than twice a
        // full display fraction's height.
        assert!(
            h_nested > h_script && h_nested < 2.0 * h_single + 6.0,
            "unexpected nested fraction vertical span: nested={h_nested:.2} script={h_script:.2} single={h_single:.2}"
        );
    }

    #[test]
    fn numbered_display_row_splits_inline_hash_marker_inside_single_run() {
        let xml = format!(
            "<m:oMathPara {M_NS_DECL}><m:oMath><m:eqArr>\
             <m:eqArrPr><m:maxDist m:val=\"1\"/></m:eqArrPr>\
             <m:e><m:r><m:t>x=y+1</m:t></m:r><m:r><m:t>#(5)</m:t></m:r></m:e>\
             </m:eqArr></m:oMath></m:oMathPara>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = numbered_display_row(doc.root_element(), 450.0)
            .expect("inline # in single math run must produce a numbered display row");
        assert!(
            out.contains("let equation = box[$ display(x = y + 1) $]")
                && out.contains("let number = box[$display(")
                && out.contains(" 5 "),
            "expected split equation and number in output: {out}"
        );
        assert!(
            !out.contains("\"#\""),
            "hash separator must not be emitted literally: {out}"
        );
        assert!(
            out.contains("eq_w + num_w <= width"),
            "expected middle branch for equations fitting alongside number: {out}"
        );
    }

    #[test]
    fn only_a_stacked_denominator_lowers_a_text_index() {
        let check = |kind: &str, branch: &str, index: &str, props: &str| {
            let xml = format!(
                r#"<m:oMath {M_NS_DECL}><m:f><m:fPr><m:type m:val="{kind}"/></m:fPr>
                <m:{branch}><m:sSub><m:e><m:r><m:t>v</m:t></m:r></m:e>
                  <m:sub><m:r><m:rPr>{props}</m:rPr><m:t>{index}</m:t></m:r></m:sub>
                </m:sSub></m:{branch}></m:f></m:oMath>"#
            );
            let doc = Document::parse(&xml).unwrap();
            has_lowered_text_subscript(doc.root_element())
        };
        assert!(check("bar", "den", "phase", "<m:nor/>"));
        assert!(check("noBar", "den", "phase", "<m:nor/>"));
        assert!(!check("lin", "den", "phase", "<m:nor/>"));
        assert!(!check("bar", "num", "phase", "<m:nor/>"));
        assert!(!check("bar", "den", "2", "<m:nor/>"));
        assert!(!check("bar", "den", "phase", r#"<m:sty m:val="p"/>"#));
        assert!(!check("bar", "den", "phase", r#"<m:nor m:val="off"/>"#));
    }

    #[test]
    fn run_integrals_keep_text_size_in_display_equations() {
        for (symbol, name) in [
            ("∫", "integral"), ("∬", "integral.double"),
            ("∭", "integral.triple"), ("∮", "integral.cont"),
        ] {
            let xml = format!(
                r#"<m:oMath {M_NS_DECL}><m:r><m:t>={symbol}</m:t></m:r>
                <m:r><m:t>x</m:t></m:r></m:oMath>"#
            );
            let doc = Document::parse(&xml).unwrap();
            let math = doc.root_element();
            let literal = format!("class(\"normal\", inline({name}))");
            assert!(convert_node(math, false, 1).contains(&literal));
            for (fraction, style) in [(false, 0), (true, 1), (false, IN_SCRIPT)] {
                assert!(!convert_node(math, fraction, style).contains(&literal));
            }
        }
        let xml = format!(
            r#"<m:oMath {M_NS_DECL}><m:nary><m:naryPr><m:chr m:val="∫"/></m:naryPr>
            <m:e><m:r><m:t>x</m:t></m:r></m:e></m:nary></m:oMath>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let structured = convert_node(doc.root_element(), false, 1);
        assert!(structured.contains("integral") && !structured.contains("inline(integral)"));
    }

    #[test]
    fn script_nodes_on_large_operator_force_side_scripts_in_display_mode() {
        for (tag, extra) in [
            ("sSub", "<m:sub><m:r><m:t>i</m:t></m:r></m:sub>"),
            ("sSup", "<m:sup><m:r><m:t>n</m:t></m:r></m:sup>"),
            ("sSubSup", "<m:sub><m:r><m:t>i</m:t></m:r></m:sub><m:sup><m:r><m:t>n</m:t></m:r></m:sup>"),
        ] {
            let xml = format!(
                "<m:oMath {M_NS_DECL}><m:{tag}><m:e><m:r><m:t>∑</m:t></m:r></m:e>{extra}</m:{tag}></m:oMath>"
            );
            let doc = Document::parse(&xml).unwrap();
            let out = omml_to_typst(doc.root_element(), true, false);
            assert!(
                out.contains("scripts(class(\"normal\", inline(sum)))"),
                "m:{tag} over ∑ in display mode must keep side scripts without large-op padding: {out}"
            );
        }
    }

    #[test]
    fn underbrace_and_overbrace_inside_fraction_keep_native_script_limit() {
        let low_xml = format!(
            "<m:oMath {M_NS_DECL}><m:f>\
             <m:num><m:limLow>\
               <m:e><m:groupChr><m:groupChrPr><m:chr m:val=\"⏟\"/><m:pos m:val=\"bot\"/></m:groupChrPr>\
                 <m:e><m:f><m:num><m:r><m:t>a</m:t></m:r></m:num><m:den><m:r><m:t>b</m:t></m:r></m:den></m:f></m:e>\
               </m:groupChr></m:e>\
               <m:lim><m:r><m:t>&lt;0</m:t></m:r></m:lim>\
             </m:limLow></m:num>\
             <m:den><m:r><m:t>c</m:t></m:r></m:den>\
             </m:f></m:oMath>"
        );
        let low_doc = Document::parse(&low_xml).unwrap();
        let low_out = omml_to_typst(low_doc.root_element(), false, false);
        assert!(
            low_out.contains("attach(limits(underbrace(frac(a, b))), b: < 0)")
                && !low_out.contains("#box(inset:"),
            "underbrace inside fraction must keep native script limit without box inset: {low_out}"
        );

        let upp_xml = format!(
            "<m:oMath {M_NS_DECL}><m:f>\
             <m:num><m:limUpp>\
               <m:e><m:groupChr><m:groupChrPr><m:chr m:val=\"⏞\"/><m:pos m:val=\"top\"/></m:groupChrPr>\
                 <m:e><m:r><m:t>x</m:t></m:r></m:e>\
               </m:groupChr></m:e>\
               <m:lim><m:r><m:t>k</m:t></m:r></m:lim>\
             </m:limUpp></m:num>\
             <m:den><m:r><m:t>y</m:t></m:r></m:den>\
             </m:f></m:oMath>"
        );
        let upp_doc = Document::parse(&upp_xml).unwrap();
        let upp_out = omml_to_typst(upp_doc.root_element(), false, false);
        assert!(
            upp_out.contains("attach(limits(overbrace(x)), t: k)")
                && !upp_out.contains("#box(inset:"),
            "overbrace inside fraction must keep native script limit without box inset: {upp_out}"
        );
    }

    #[test]
    fn split_script_base_detaches_closing_delimiter_only_for_non_tall_non_elevated_cases() {
        // Literal closing ')' after a fraction detaches for a simple exponent `^2`,
        // but stays attached to the full base when the exponent itself is a fraction.
        let simple_lit_xml = format!(
            "<m:oMath {M_NS_DECL}><m:sSup><m:e>\
             <m:r><m:t>(</m:t></m:r><m:f><m:num><m:r><m:t>P</m:t></m:r></m:num><m:den><m:r><m:t>U</m:t></m:r></m:den></m:f><m:r><m:t>)</m:t></m:r>\
             </m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup></m:oMath>"
        );
        let simple_lit_doc = Document::parse(&simple_lit_xml).unwrap();
        let simple_lit_out = omml_to_typst(simple_lit_doc.root_element(), false, false);
        assert!(
            simple_lit_out.contains("frac(P, U) attach(class(\"closing\", \")\"), t: 2)"),
            "simple exponent over literal closing paren must attach to closing glyph: {simple_lit_out}"
        );

        let tall_exp_xml = format!(
            "<m:oMath {M_NS_DECL}><m:sSup><m:e>\
             <m:r><m:t>(</m:t></m:r><m:f><m:num><m:r><m:t>d</m:t></m:r></m:num><m:den><m:r><m:t>e</m:t></m:r></m:den></m:f><m:r><m:t>)</m:t></m:r>\
             </m:e><m:sup><m:f><m:num><m:r><m:t>2</m:t></m:r></m:num><m:den><m:r><m:t>a</m:t></m:r></m:den></m:f></m:sup></m:sSup></m:oMath>"
        );
        let tall_exp_doc = Document::parse(&tall_exp_xml).unwrap();
        let tall_exp_out = omml_to_typst(tall_exp_doc.root_element(), false, false);
        assert!(
            tall_exp_out.contains("attach(class(\"opening\", \"(\") frac(d, e) class(\"closing\", \")\"), t: frac(2, a))"),
            "fractional exponent must keep full fenced base to clear fraction height: {tall_exp_out}"
        );

        // Unstretched `<m:d>` containing only a subscript `(1 - r_a)^2` detaches closing `)`,
        // whereas `<m:d>` containing an inner superscript `(C_{n-1}^k)^4` keeps composite base.
        let sub_delim_xml = format!(
            "<m:oMath {M_NS_DECL}><m:sSup><m:e><m:d><m:e>\
             <m:r><m:t>1-</m:t></m:r><m:sSub><m:e><m:r><m:t>r</m:t></m:r></m:e><m:sub><m:r><m:t>a</m:t></m:r></m:sub></m:sSub>\
             </m:e></m:d></m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup></m:oMath>"
        );
        let sub_delim_doc = Document::parse(&sub_delim_xml).unwrap();
        let sub_delim_out = omml_to_typst(sub_delim_doc.root_element(), false, false);
        assert!(
            sub_delim_out.contains("attach(class(\"closing\", \")\"), t: 2)"),
            "unstretched delimiter without inner superscript must attach exponent to closing glyph: {sub_delim_out}"
        );

        let sup_delim_xml = format!(
            "<m:oMath {M_NS_DECL}><m:sSup><m:e><m:d><m:e>\
             <m:sSubSup><m:e><m:r><m:t>C</m:t></m:r></m:e><m:sub><m:r><m:t>n</m:t></m:r></m:sub><m:sup><m:r><m:t>k</m:t></m:r></m:sup></m:sSubSup>\
             </m:e></m:d></m:e><m:sup><m:r><m:t>4</m:t></m:r></m:sup></m:sSup></m:oMath>"
        );
        let sup_delim_doc = Document::parse(&sup_delim_xml).unwrap();
        let sup_delim_out = omml_to_typst(sup_delim_doc.root_element(), false, false);
        assert!(
            !sup_delim_out.contains("attach(class(\"closing\", \")\"), t: 4)"),
            "delimiter with inner superscript must preserve elevated composite base: {sup_delim_out}"
        );

        // Empty `<m:sub/>` and `<m:sup/>` must not emit empty `b: ""` / `t: ""` arguments.
        let empty_scr_xml = format!(
            "<m:oMath {M_NS_DECL}><m:sSubSup><m:e><m:r><m:t>x</m:t></m:r></m:e><m:sub/><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSubSup></m:oMath>"
        );
        let empty_scr_doc = Document::parse(&empty_scr_xml).unwrap();
        let empty_scr_out = omml_to_typst(empty_scr_doc.root_element(), false, false);
        assert!(
            empty_scr_out.contains("attach(x, t: 2)") && !empty_scr_out.contains("b: \"\""),
            "empty subscript slot must be omitted: {empty_scr_out}"
        );
    }

    #[test]
    fn mixed_explicit_run_sizes_scale_subexpressions_relative_to_root() {
        let xml = format!(
            "<m:oMathPara {M_NS_DECL}><m:oMath>\
             <m:r><w:rPr><w:sz w:val=\"20\"/></w:rPr><m:t>a=</m:t></m:r>\
             <m:f>\
               <m:num><m:r><w:rPr><w:sz w:val=\"18\"/></w:rPr><m:t>1+2</m:t></m:r></m:num>\
               <m:den><m:r><w:rPr><w:sz w:val=\"18\"/></w:rPr><m:t>3</m:t></m:r></m:den>\
             </m:f>\
             </m:oMath></m:oMathPara>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), true, true);
        assert!(
            out.contains("text(size: #0.900em, frac(1 + 2, 3))"),
            "18hp fraction inside 20hp equation must scale natively to 0.900em: {out}"
        );

        // Adjacent numeric runs with different explicit sizes must not merge together.
        let split_xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><w:rPr><w:sz w:val=\"20\"/></w:rPr><m:t>10</m:t></m:r>\
             <m:r><w:rPr><w:sz w:val=\"16\"/></w:rPr><m:t>+5</m:t></m:r>\
             </m:oMath>"
        );
        let split_doc = Document::parse(&split_xml).unwrap();
        let split_out = omml_to_typst(split_doc.root_element(), false, false);
        assert!(
            split_out.contains("10 text(size: #0.800em, + 5)"),
            "adjacent runs with different w:sz must stay separate and scale: {split_out}"
        );
    }

    #[test]
    fn table_delimiter_and_cases_sizing_uses_compact_85_percent_only_in_tables() {
        let frac_delim_xml = format!(
            "<m:oMathPara {M_NS_DECL}><m:oMath><m:d><m:e>\
             <m:f><m:num><m:r><m:t>a</m:t></m:r></m:num><m:den><m:r><m:t>b</m:t></m:r></m:den></m:f>\
             </m:e></m:d></m:oMath></m:oMathPara>"
        );
        let doc = Document::parse(&frac_delim_xml).unwrap();
        let in_table = omml_to_typst(doc.root_element(), true, true);
        let outside_table = omml_to_typst(doc.root_element(), true, false);
        assert!(
            in_table.contains("lr(size: #85%, ( frac(a, b) ))"),
            "display fenced fraction in table must use #85% lr sizing: {in_table}"
        );
        assert!(
            outside_table.contains("lr(size: #100%, ( frac(a, b) ))"),
            "display fenced fraction outside table must keep #100% lr sizing: {outside_table}"
        );

        let cases_xml = format!(
            "<m:oMath {M_NS_DECL}><m:r><m:t>y=</m:t></m:r><m:d>\
             <m:dPr><m:begChr m:val=\"{{\"/><m:endChr m:val=\"\"/></m:dPr>\
             <m:e><m:eqArr>\
               <m:e><m:r><m:t>1</m:t></m:r></m:e>\
               <m:e><m:r><m:t>2</m:t></m:r></m:e>\
             </m:eqArr></m:e></m:d></m:oMath>"
        );
        let cdoc = Document::parse(&cases_xml).unwrap();
        let cases_table = omml_to_typst(cdoc.root_element(), false, true);
        let cases_body = omml_to_typst(cdoc.root_element(), false, false);
        assert!(
            cases_table.contains("lr(size: #85%, \\{"),
            "one-sided cases brace inside table must use #85%: {cases_table}"
        );
        assert!(
            cases_body.contains("lr(size: #100%, \\{"),
            "one-sided cases brace outside table must keep #100%: {cases_body}"
        );
    }

    #[test]
    fn inline_word_script_quantization_scales_12pt_and_10pt_but_skips_14pt_and_11pt() {
        assert!((word_script_scale(24).unwrap() - (17.0 / 17.52)).abs() < 1e-6);
        assert!((word_script_scale(20).unwrap() - (14.0 / 14.60)).abs() < 1e-6);
        assert!(word_script_scale(28).is_none(), "14pt must not be rescaled");
        assert!(word_script_scale(22).is_none(), "11pt must not be rescaled");
        assert!(word_script_scale(18).is_none(), "9pt must not be rescaled");

        let xml_12pt = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:f><m:num><m:r><w:rPr><w:sz w:val=\"24\"/></w:rPr><m:t>a</m:t></m:r></m:num>\
                  <m:den><m:r><w:rPr><w:sz w:val=\"24\"/></w:rPr><m:t>b</m:t></m:r></m:den></m:f>\
             <m:sSub><m:e><m:r><w:rPr><w:sz w:val=\"24\"/></w:rPr><m:t>P</m:t></m:r></m:e>\
                     <m:sub><m:sSub><m:e><m:r><w:rPr><w:sz w:val=\"24\"/></w:rPr><m:t>x</m:t></m:r></m:e>\
                                    <m:sub><m:r><w:rPr><w:sz w:val=\"24\"/></w:rPr><m:t>i</m:t></m:r></m:sub></m:sSub></m:sub></m:sSub>\
             </m:oMath>"
        );
        let doc12 = Document::parse(&xml_12pt).unwrap();
        let out12 = omml_to_typst(doc12.root_element(), false, false);
        assert!(
            out12.contains("frac(text(size: #0.970em, a), text(size: #0.970em, b))")
                && out12.contains("attach(P, b: text(size: #0.970em, attach(x, b: i)))"),
            "12pt inline scripts/fractions must quantize once without nesting: {out12}"
        );

        let xml_14pt = xml_12pt.replace("w:val=\"24\"", "w:val=\"28\"");
        let doc14 = Document::parse(&xml_14pt).unwrap();
        let out14 = omml_to_typst(doc14.root_element(), false, false);
        assert!(
            !out14.contains("text(size:"),
            "14pt inline formula must not emit script quantization scaling: {out14}"
        );
    }

    #[test]
    fn tight_vertical_bars_highlight_in_scripts_digit_alpha_space_and_nary_width() {
        // Tight `|x|` and `‖x‖` emit `class("normal", ...)` while spaced `a | b` keeps fence `bar.v`.
        let tight = parse_omml("<m:r><m:t>|x|+‖y‖</m:t></m:r>");
        assert!(
            tight.contains("class(\"normal\", bar.v)")
                && tight.contains("class(\"normal\", bar.v.double)"),
            "tight bars must use normal class: {tight}"
        );
        let spaced = parse_omml("<m:r><m:t>a | b</m:t></m:r>");
        assert!(
            spaced.contains("bar.v") && !spaced.contains("class(\"normal\", bar.v)"),
            "spaced vertical bar must remain a relation/fence bar: {spaced}"
        );

        // Partial highlight inside a subscript or n-ary lower limit must preserve script size.
        let hl_xml = format!(
            "<m:oMathPara {M_NS_DECL}><m:oMath>\
             <m:r><m:t>x+</m:t></m:r>\
             <m:nary><m:naryPr><m:chr m:val=\"∑\"/><m:limLoc m:val=\"undOvr\"/></m:naryPr>\
               <m:sub><m:r><w:rPr><w:highlight w:val=\"yellow\"/></w:rPr><m:t>i</m:t></m:r></m:sub>\
               <m:sup/><m:e><m:r><m:t>y</m:t></m:r></m:e></m:nary>\
             </m:oMath></m:oMathPara>"
        );
        let hl_doc = Document::parse(&hl_xml).unwrap();
        let hl_out = omml_to_typst(hl_doc.root_element(), true, false);
        assert!(
            hl_out.contains("#box(fill: rgb(\"#FFFF00\"))[$script(i)$]"),
            "partial highlight in nary limit must retain script size: {hl_out}"
        );

        // Trailing single space after a digit before an alphabetic math element emits `thin`.
        let sp_xml = format!(
            "<m:oMath {M_NS_DECL}><m:r><m:t xml:space=\"preserve\">3.6 </m:t></m:r>\
             <m:sSub><m:e><m:r><m:t>M</m:t></m:r></m:e><m:sub><m:r><m:t>0</m:t></m:r></m:sub></m:sSub></m:oMath>"
        );
        let sp_doc = Document::parse(&sp_xml).unwrap();
        let sp_out = omml_to_typst(sp_doc.root_element(), false, false);
        assert!(
            sp_out.contains("3.6 thin attach(M, b: 0)"),
            "digit followed by trailing space and letter must keep thin space: {sp_out}"
        );

        // `estimate_omml_node_em` accounts for n-ary operator width and wide limits.
        let nary_node = hl_doc
            .root_element()
            .descendants()
            .find(|n| is_m(*n, "nary"))
            .unwrap();
        let est = estimate_omml_node_em(nary_node);
        assert!(est >= 2.0, "nary width estimate must include operator + operand: {est}");
    }

    #[test]
    fn style_inherited_script_scale_nary_limits_and_inline_limlow_bounds() {
        // Style-inherited `w:sz` (absent in `m:oMath`, even when paragraph mark `w:pPr/w:rPr`
        // has a different `w:sz`) emits context-based quantization from the resolved `text.size`.
        let style_xml = format!(
            "<w:p {M_NS_DECL}><w:pPr><w:rPr><w:sz w:val=\"36\"/></w:rPr></w:pPr>\
             <m:oMath><m:f><m:num><m:r><m:t>1</m:t></m:r></m:num>\
             <m:den><m:r><m:t>d</m:t></m:r></m:den></m:f></m:oMath></w:p>"
        );
        let style_doc = Document::parse(&style_xml).unwrap();
        let style_omath = style_doc.root_element().descendants().find(|n| is_m(*n, "oMath")).unwrap();
        let style_out = omml_to_typst(style_omath, false, false);
        assert!(
            style_out.starts_with("$#context {")
                && style_out.ends_with("}$")
                && style_out.contains("text(size: #(_ws * 1em), 1)"),
            "style-inherited inline fraction must use dynamic context script scale: {style_out}"
        );

        // Style-inherited variable/numeric subscripts quantize alongside fraction operands.
        let num_sub_xml = format!(
            "<w:p {M_NS_DECL}><m:oMath><m:sSub>\
             <m:e><m:r><m:t>J</m:t></m:r></m:e>\
             <m:sub><m:r><m:t>0</m:t></m:r></m:sub>\
             </m:sSub></m:oMath></w:p>"
        );
        let num_sub_doc = Document::parse(&num_sub_xml).unwrap();
        let num_sub_omath = num_sub_doc.root_element().descendants().find(|n| is_m(*n, "oMath")).unwrap();
        let num_sub_out = omml_to_typst(num_sub_omath, false, false);
        assert!(
            num_sub_out.starts_with("$#context {")
                && num_sub_out.contains("b: text(size: #(_ws * 1em), 0)"),
            "style-inherited numeric subscript must use dynamic context script scale: {num_sub_out}"
        );

        // Quoted upright text subscripts in style-inherited inline equations must NOT be shrunk.
        let text_sub_xml = format!(
            "<w:p {M_NS_DECL}><m:oMath><m:sSub>\
             <m:e><m:r><m:t>q</m:t></m:r></m:e>\
             <m:sub><m:r><m:rPr><m:sty m:val=\"p\"/></m:rPr><m:t>FSO</m:t></m:r></m:sub>\
             </m:sSub></m:oMath></w:p>"
        );
        let text_sub_doc = Document::parse(&text_sub_xml).unwrap();
        let text_sub_omath = text_sub_doc.root_element().descendants().find(|n| is_m(*n, "oMath")).unwrap();
        let text_sub_out = omml_to_typst(text_sub_omath, false, false);
        assert!(
            !text_sub_out.contains("#context") && !text_sub_out.contains("text(size:"),
            "quoted upright subscript without explicit w:sz must keep native width: {text_sub_out}"
        );

        // Inline n-ary limits apply Word script quantization at 12pt.
        let nary_xml = format!(
            "<m:oMath {M_NS_DECL}><m:nary><m:naryPr><m:chr m:val=\"∑\"/></m:naryPr>\
             <m:sub><m:r><w:rPr><w:sz w:val=\"24\"/></w:rPr><m:t>i=1</m:t></m:r></m:sub>\
             <m:sup><m:r><w:rPr><w:sz w:val=\"24\"/></w:rPr><m:t>n</m:t></m:r></m:sup>\
             <m:e><m:r><w:rPr><w:sz w:val=\"24\"/></w:rPr><m:t>x</m:t></m:r></m:e></m:nary></m:oMath>"
        );
        let nary_doc = Document::parse(&nary_xml).unwrap();
        let nary_out = omml_to_typst(nary_doc.root_element(), false, false);
        assert!(
            nary_out.contains("b: text(size: #0.970em,") && nary_out.contains("t: text(size: #0.970em,"),
            "inline n-ary limits must apply script quantization: {nary_out}"
        );

        // Inline plain `m:limLow` inside text exposes bottom bounds so lower limits are not clipped.
        let lim_xml = format!(
            "<m:oMath {M_NS_DECL}><m:limLow>\
             <m:e><m:r><m:t>max</m:t></m:r></m:e>\
             <m:lim><m:r><m:t>s</m:t></m:r></m:lim></m:limLow></m:oMath>"
        );
        let lim_doc = Document::parse(&lim_xml).unwrap();
        let lim_out = omml_to_typst_ctx(lim_doc.root_element(), false, false, false, false, true);
        assert!(
            lim_out.starts_with("#text(bottom-edge: \"bounds\")[") && lim_out.contains("limits("),
            "inline text limLow must expose bottom bounds: {lim_out}"
        );

        let env = crate::world::SharedTypstEnv::init();
        let src = format!(
            "#set page(width: 240pt, height: 120pt)\n#set text(size: 12pt)\n{style_out}\n\n{text_sub_out}\n\n{nary_out}\n\n{lim_out}"
        );
        let compiled = env.compile_to_document(
            src.clone(),
            std::collections::HashMap::new(),
            &[],
            15,
            0.0,
        );
        assert!(
            compiled.is_ok(),
            "new OMML constructs must compile cleanly in Typst: {:?}\nsource={src}",
            compiled.err()
        );
    }

    #[test]
    fn display_expression_separator_keeps_its_full_quad_width() {
        let xml = format!(
            r#"<m:oMathPara {M_NS_DECL}><m:oMath>
                <m:r><m:t>x,</m:t></m:r>
                <m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t xml:space="preserve">  </m:t></m:r>
                <m:r><m:t>y</m:t></m:r>
            </m:oMath></m:oMathPara>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let display = omml_to_typst(doc.root_element(), true, false);
        assert!(display.contains("#h(2.000em)"), "{display}");
        let inline = omml_to_typst(child_m(doc.root_element(), "oMath").unwrap(), false, false);
        assert!(inline.contains("#h(0.440em)"), "{inline}");
    }

    #[test]
    fn multi_space_math_runs_preserve_cambria_math_space_width() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:t>x</m:t></m:r>\
             <m:r><m:t xml:space=\"preserve\">          </m:t></m:r>\
             <m:r><m:t>(1)</m:t></m:r>\
             </m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        let expected_em = format!("#h({:.3}em)", CAMBRIA_MATH_SPACE_EM * 10.0);
        assert!(
            out.contains(&expected_em),
            "10-space math run must preserve Cambria Math space advance ({expected_em}): {out}"
        );
    }

    #[test]
    fn math_function_words_and_additional_symbols_avoid_spaced_literals() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:rPr><m:sty m:val=\"p\"/></m:rPr><m:t>deg</m:t></m:r>\
             <m:r><m:t>(i)+</m:t></m:r>\
             <m:r><m:rPr><m:sty m:val=\"p\"/></m:rPr><m:t>diag</m:t></m:r>\
             <m:r><m:t>(A)</m:t></m:r>\
             <m:r><m:t>⟨x∣y⟩⊙z∥w</m:t></m:r>\
             </m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(out.contains("op(\"deg\")"), "deg should map to op: {out}");
        assert!(out.contains("op(\"diag\")"), "diag should map to op: {out}");
        assert!(out.contains("chevron.l") && out.contains("chevron.r"), "angle brackets: {out}");
        assert!(out.contains("divides"), "U+2223 divides: {out}");
        assert!(out.contains("dot.o"), "U+2299 dot.o: {out}");
        assert!(out.contains("bar.v.double"), "U+2225 bar.v.double: {out}");

        let tight_tilde = parse_omml("<m:r><m:t>f</m:t></m:r><m:r><m:t>~</m:t></m:r><m:r><m:t>N</m:t></m:r>");
        assert!(
            tight_tilde.contains("class(\"normal\", \\~)"),
            "unspaced ASCII tilde should stay normal: {tight_tilde}"
        );

        let spaced_tilde = parse_omml("<m:r><m:t xml:space=\"preserve\">X ~ </m:t></m:r><m:r><m:t>N</m:t></m:r>");
        assert!(
            spaced_tilde.contains("tilde.op"),
            "space-padded ASCII tilde should emit tilde.op relation: {spaced_tilde}"
        );
    }

    #[test]
    fn nbsp_spaced_operator_keeps_math_padding_without_blocking_wraps() {
        let nbsp_out = parse_omml("<m:r><m:t xml:space=\"preserve\">=\u{00a0}</m:t></m:r>");
        assert!(
            nbsp_out.contains("#h(0.67em, weak: true)")
                && nbsp_out.contains("class(\"relation\", =)")
                && !nbsp_out.contains("#h(0.673em)"),
            "trailing-NBSP relation operator must use weak Word-width padding: {nbsp_out}"
        );

        let sym_nbsp = parse_omml("<m:r><m:t xml:space=\"preserve\">\u{00a0}=\u{00a0}</m:t></m:r>");
        assert!(
            sym_nbsp.contains("thick thick thin") && !sym_nbsp.contains("#h(0.67"),
            "symmetric NBSP relation operator must keep compact Typst math spacing: {sym_nbsp}"
        );

        let ascii_out = parse_omml("<m:r><m:t xml:space=\"preserve\"> = </m:t></m:r>");
        assert!(
            ascii_out.contains("thick thick thin") && !ascii_out.contains("#h(0.673em)"),
            "ASCII space-padded relation operator must retain existing padding: {ascii_out}"
        );
    }

    #[test]
    fn one_sided_cases_array_reserves_full_baseline_metrics() {
        let cases = |ending, properties| {
            parse_omml(&format!(
                r#"<m:r><m:t>x</m:t></m:r>
                <m:d><m:dPr><m:begChr m:val="{{"/><m:endChr m:val="{ending}"/></m:dPr>
                  <m:e><m:eqArr>{properties}
                    <m:e><m:r><m:t>a</m:t></m:r></m:e>
                    <m:e><m:r><m:t>b</m:t></m:r></m:e>
                  </m:eqArr></m:e>
                </m:d>"#
            ))
        };
        let default = cases("", "");
        assert_eq!(default.matches(MATH_ROW_STRUT).count(), 2, "{default}");
        assert!(!cases("}", "").contains(MATH_ROW_STRUT));
        assert!(
            !cases("", r#"<m:eqArrPr><m:rSpRule m:val="1"/></m:eqArrPr>"#)
                .contains(MATH_ROW_STRUT)
        );
    }

    #[test]
    fn one_sided_cases_brace_around_matrix_stretches_and_keeps_inline_rows() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:t>f(x)=</m:t></m:r>\
             <m:d><m:dPr><m:begChr m:val=\"&#x7b;\"/><m:endChr m:val=\"\"/></m:dPr>\
               <m:e><m:m>\
                 <m:mr><m:e><m:r><m:t>a=1</m:t></m:r></m:e></m:mr>\
                 <m:mr><m:e><m:r><m:t>b=2</m:t></m:r></m:e></m:mr>\
               </m:m></m:e>\
             </m:d>\
             </m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let out = omml_to_typst(doc.root_element(), false, false);
        assert!(
            out.contains("lr(size: #100%, \\{ mat(delim: #none, row-gap: #(653em / 2048), inline("),
            "one-sided brace around multi-row matrix must stretch and keep inline row sizing: {out}"
        );

        // Two-sided delimited matrix must stay unaffected.
        let xml_two = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:t>A=</m:t></m:r>\
             <m:d><m:dPr><m:begChr m:val=\"[\"/><m:endChr m:val=\"]\"/></m:dPr>\
               <m:e><m:m>\
                 <m:mr><m:e><m:r><m:t>1</m:t></m:r></m:e></m:mr>\
                 <m:mr><m:e><m:r><m:t>2</m:t></m:r></m:e></m:mr>\
               </m:m></m:e>\
             </m:d>\
             </m:oMath>"
        );
        let doc_two = Document::parse(&xml_two).unwrap();
        let out_two = omml_to_typst(doc_two.root_element(), false, false);
        assert!(
            !out_two.contains("row-gap: #(653em / 2048), inline("),
            "ordinary two-sided matrix must keep standard matrix formatting: {out_two}"
        );
    }

    #[test]
    fn inline_linear_slash_emits_zero_width_break_opportunity_and_compiles() {
        let xml = format!(
            "<m:oMath {M_NS_DECL}>\
             <m:r><m:t>exp</m:t></m:r><m:r><m:t>(</m:t></m:r>\
             <m:r><m:t>x</m:t></m:r><m:r><m:t>/</m:t></m:r><m:r><m:t>2</m:t></m:r>\
             <m:r><m:t>)</m:t></m:r>\
             </m:oMath>"
        );
        let doc = Document::parse(&xml).unwrap();
        let inline_out = omml_to_typst_ctx(doc.root_element(), false, false, false, false, true);
        assert!(
            inline_out.contains(r"\/ script(class") && inline_out.contains("#box()"),
            "inline linear slash must emit zero-width break opportunity: {inline_out}"
        );

        let disp_out = omml_to_typst_ctx(doc.root_element(), true, false, false, false, false);
        assert!(
            disp_out.contains(r"\/") && !disp_out.contains(r"\/ script(class"),
            "display equation slash must stay plain: {disp_out}"
        );

        let env = crate::world::SharedTypstEnv::init();
        let src = format!(
            "#set page(width: 240pt, height: 120pt)\n#set text(size: 11pt)\n{inline_out}\n\n{disp_out}"
        );
        let compiled = env.compile_to_document(
            src.clone(),
            std::collections::HashMap::new(),
            &[],
            15,
            0.0,
        );
        assert!(
            compiled.is_ok(),
            "inline linear slash break must compile cleanly in Typst: {:?}\nsource={src}",
            compiled.err()
        );
    }

    #[test]
    fn sole_visible_body_omath_promotes_to_display_without_num_pr() {
        let xml = format!(
            "<w:body {M_NS_DECL}>\
             <w:p><w:pPr><w:jc w:val=\"both\"/></w:pPr>\
             <m:oMath><m:r><m:t>a=b</m:t></m:r></m:oMath><w:r><w:rPr/></w:r></w:p>\
             <w:p><w:pPr><w:numPr><w:ilvl w:val=\"0\"/><w:numId w:val=\"1\"/></w:numPr></w:pPr>\
             <m:oMath><m:r><m:t>a=b</m:t></m:r></m:oMath></w:p>\
             </w:body>"
        );
        let doc = Document::parse(&xml).unwrap();
        let maths: Vec<Node> = doc.root_element().descendants().filter(|n| is_m(*n, "oMath")).collect();

        let bare_out = omml_to_typst_ctx(maths[0], false, false, false, false, false);
        assert!(
            bare_out.starts_with("#box[$ display("),
            "sole visible body oMath must promote to display: {bare_out}"
        );

        let list_out = omml_to_typst_ctx(maths[1], false, false, false, false, false);
        assert!(
            !list_out.contains("display("),
            "list-numbered oMath must stay inline: {list_out}"
        );
    }

    #[test]
    fn balance_east_asia_spaces_pads_inline_omath_boundaries_without_double_counting() {
        let xml = format!(
            "<w:p {M_NS_DECL}>\
             <w:r><w:t xml:space=\"preserve\">word </w:t></w:r>\
             <m:oMath><m:r><m:t>x</m:t></m:r></m:oMath>\
             <w:r><w:t xml:space=\"preserve\"> </w:t></w:r>\
             <m:oMath><m:r><m:t>y</m:t></m:r></m:oMath>\
             <w:r><w:t xml:space=\"preserve\"> end</w:t></w:r>\
             </w:p>"
        );
        let doc = Document::parse(&xml).unwrap();
        let maths: Vec<Node> = doc.root_element().descendants().filter(|n| is_m(*n, "oMath")).collect();

        let (l0, r0) = inline_balance_boundary_pad_em(maths[0]);
        let (l1, r1) = inline_balance_boundary_pad_em(maths[1]);
        assert!((l0 - 0.25).abs() < 1e-6 && (r0 - 0.25).abs() < 1e-6);
        // Leading space between adjacent oMaths is already padded on the left equation's trail.
        assert!(l1.abs() < 1e-6 && (r1 - 0.25).abs() < 1e-6);
    }
}
