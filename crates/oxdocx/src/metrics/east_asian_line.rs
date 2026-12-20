//! Fixed line slots and tab fields in East Asian paragraphs.
use super::east_asian_scalar;
use crate::xml_util::{attr_w, child_w, is_w, onoff};
use roxmltree::Node;

pub(super) fn balances_chinese_space_width(settings: Node) -> bool {
    let balance = child_w(settings, "compat")
        .and_then(|compat| child_w(compat, "balanceSingleByteDoubleByteWidth"));
    onoff(balance, false)
        && child_w(settings, "themeFontLang")
            .and_then(|language| attr_w(language, "eastAsia"))
            .is_some_and(|language| language.eq_ignore_ascii_case("zh-CN"))
}

pub(super) fn balance_leading_spaces(code: &str, available_width: f64) -> Option<String> {
    // The compiler emits one text call for a plain run. Set an independent
    // width for its preserved prefix without changing the font or text.
    if !code.starts_with("#text(") {
        return None;
    }
    let (style, literal) = code.strip_suffix("\")")?.rsplit_once(", \"")?;
    if style.contains(", tracking:") || style.matches("#text(").count() != 1 {
        return None;
    }
    let (_, size) = style.split_once(", size: ")?;
    let size = size.split_once("pt")?.0.parse::<f64>().ok()?;
    let count = literal.chars().take_while(|&ch| matches!(ch, ' ' | '\u{00a0}')).count();
    let width = 0.5 * size * count as f64;
    if count == 0 || width >= available_width {
        return None;
    }
    let start = literal.char_indices().nth(count).map_or(literal.len(), |(offset, _)| offset);
    let spaces = "\u{00a0}".repeat(count);
    let prefix = format!("#box(width: {width:.3}pt)[{style}, \"{spaces}\")]");
    let remainder = &literal[start..];
    Some(if remainder.is_empty() {
        prefix
    } else {
        format!("{prefix}{style}, \"{remainder}\")")
    })
}

/// A leading right-aligned label and left-aligned title (or implicit hanging
/// indent tab stop) form fixed fields on a hanging first line.
pub(super) fn hanging_tab_width(
    paragraph: Node,
    tabs: &[crate::styles::TabStop],
    first_x: f64,
    hanging_stop_pt: Option<f64>,
) -> Option<f64> {
    let right = tabs.first()?;
    if right.val != "right"
        || right.pos_pt <= first_x
        || !matches!(right.leader.as_str(), "" | "none")
    {
        return None;
    }
    let explicit_left = tabs.get(1).filter(|stop| {
        stop.val == "left"
            && stop.pos_pt > right.pos_pt
            && matches!(stop.leader.as_str(), "" | "none")
    });
    let right_inside_hanging = hanging_stop_pt.is_some_and(|stop| right.pos_pt < stop - 0.05);
    if explicit_left.is_none() && !right_inside_hanging {
        return None;
    }

    let mut tabs_seen = 0;
    for node in paragraph.children().filter(Node::is_element) {
        if is_w(node, "pPr") || is_w(node, "bookmarkStart") || is_w(node, "bookmarkEnd")
            || is_w(node, "proofErr")
        {
            continue;
        }
        if tabs_seen == 2 && right_inside_hanging {
            return Some(right.pos_pt - first_x);
        }
        if !is_w(node, "r") {
            return None;
        }
        for child in node.children().filter(Node::is_element) {
            if is_w(child, "tab") && tabs_seen < 2 {
                tabs_seen += 1;
            } else if is_w(child, "t") {
                let text = child.text().unwrap_or("");
                if tabs_seen == 2 {
                    if text.trim().is_empty() {
                        continue;
                    }
                    return (right_inside_hanging || text.chars().any(east_asian_scalar))
                        .then_some(right.pos_pt - first_x);
                }
                if tabs_seen != 1 || !text.chars().all(|ch| {
                    ch.is_alphanumeric() || east_asian_scalar(ch)
                        || matches!(ch, ' ' | '\u{00a0}' | '.' | '(' | ')' | '-' | '[' | ']')
                }) {
                    return None;
                }
            } else if tabs_seen == 2 && right_inside_hanging && !is_w(child, "rPr") {
                return Some(right.pos_pt - first_x);
            } else if !is_w(child, "rPr") && !is_w(child, "lastRenderedPageBreak") {
                return None;
            }
        }
    }
    None
}

pub(super) fn is_blank_line_block(code: &str) -> bool {
    code.starts_with("#block(width: 100%, height: ")
        && code.ends_with(", above: 0pt, below: 0pt)[#metadata(none)]")
}

/// Empty exact marks before a manual page boundary can carry weak spacing
/// of their own. Keep the break itself, without starting an otherwise empty
/// sheet for these trailing marks. Never cross a section or a printed run.
pub(super) fn trim_trailing_marks<'a, 'input>(
    chunks: &mut Vec<String>,
    previous: &[Node<'a, 'input>],
    is_exact: impl Fn(Node<'a, 'input>) -> bool,
) {
    let mut cut = chunks.len();
    for &p in previous.iter().rev() {
        if !is_w(p, "p") || child_w(p, "pPr").is_some_and(|pr| {
            child_w(pr, "sectPr").is_some() || child_w(pr, "pageBreakBefore").is_some()
        }) {
            break;
        }
        if !p.children().filter(Node::is_element).all(|n| is_w(n, "pPr")) {
            if cut < chunks.len()
                && !p.descendants().any(|n| is_w(n, "br")
                    && matches!(attr_w(n, "type"), Some("page" | "column")))
                && p.descendants().filter(|n| is_w(*n, "t"))
                    .filter_map(|n| n.text()).flat_map(str::chars).any(east_asian_scalar)
            {
                chunks.truncate(cut);
            }
            break;
        }
        let mut tail = chunks[..cut].iter().rev();
        let mut mark = tail.next();
        if mark.is_some_and(|s| s.starts_with("#v(") && s.ends_with("pt, weak: true)")) {
            mark = tail.next();
        }
        if !mark.is_some_and(|s| is_blank_line_block(s)) || !is_exact(p) {
            break;
        }
        cut = tail.len();
    }
}

pub(super) struct EastExactLine {
    pub(super) leading_pt: f64,
    pub(super) ascent_em: f64,
    pub(super) descent_em: f64,
    pub(super) em_pt: f64,
}

impl EastExactLine {
    pub(super) fn embed_tail(&self, code: &mut String) -> bool {
        let Self { leading_pt, ascent_em, descent_em, em_pt } = *self;
        let original = format!(
            "#set text(top-edge: {ascent_em:.6}em, bottom-edge: -{descent_em:.6}em); #par(leading: {leading_pt:.3}pt, spacing: {leading_pt:.3}pt,"
        );
        let Some(start) = code.find(&original) else { return false };
        let descent_em = descent_em + leading_pt / em_pt;
        let adjusted = format!(
            "#set text(top-edge: {ascent_em:.6}em, bottom-edge: -{descent_em:.6}em); #par(leading: 0.000pt, spacing: 0.000pt,"
        );
        code.replace_range(start..start + original.len(), &adjusted);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xml_util::W_NS;

    #[test]
    fn trailing_marks_require_uninterrupted_exact_spacing_after_text() {
        let trim = |text: &str, boundary: &str, exact: bool| {
            let xml = format!(r#"<w:body xmlns:w="{W_NS}">
                <w:p><w:r><w:t>{text}</w:t></w:r></w:p>
                <w:p><w:pPr>{boundary}</w:pPr></w:p><w:p/>
            </w:body>"#);
            let doc = roxmltree::Document::parse(&xml).unwrap();
            let nodes: Vec<_> = doc.root_element().children().filter(Node::is_element).collect();
            let mark = "#block(width: 100%, height: 16.000pt, above: 0pt, below: 0pt)[#metadata(none)]";
            let mut chunks = vec!["body".into(), mark.into(), "#v(7.000pt, weak: true)".into(), mark.into()];
            trim_trailing_marks(&mut chunks, &nodes, |_| exact);
            chunks.len()
        };
        assert_eq!(trim("正文", "", true), 1);
        assert_eq!(trim("Text", "", true), 4);
        assert_eq!(trim("正文", "", false), 4);
        assert_eq!(trim("正文", "<w:sectPr/>", true), 4);
        assert_eq!(trim("正文", "<w:pageBreakBefore/>", true), 4);
    }
}
