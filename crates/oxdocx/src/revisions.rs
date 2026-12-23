//! Converts revision wrappers and comment anchors into ordinary OOXML for layout.

mod margin;
mod moves;
mod table_changes;

pub(crate) use margin::{
    CommentRun, MarginCard, MarginComments, insert_soft_breaks, margin_anchor_id,
    print_transform_pt,
};

use crate::xml_util::{M_NS, W_NS, attr_w, child_w, in_selected_alternate_content, is_w};
use roxmltree::{Document, Node, NodeId};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::ops::Range;
use std::str::FromStr;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RevisionsMode {
    #[default]
    Accept,
    Reject,
    Markup,
    /// Keep inline insertions and deletions, with formatting changes in the margin.
    MarkupWithFormatting,
}

impl FromStr for RevisionsMode {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "accept" => Ok(Self::Accept),
            "reject" => Ok(Self::Reject),
            "markup" => Ok(Self::Markup),
            "markup-format" => Ok(Self::MarkupWithFormatting),
            _ => Err("expected accept|reject|markup|markup-format"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CommentsMode {
    #[default]
    Hide,
    Inline,
    Endnotes,
    Margin,
}

impl FromStr for CommentsMode {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "hide" => Ok(Self::Hide),
            "inline" => Ok(Self::Inline),
            "endnotes" => Ok(Self::Endnotes),
            "margin" => Ok(Self::Margin),
            _ => Err("expected hide|inline|endnotes|margin"),
        }
    }
}

fn parse(bytes: &[u8]) -> Option<Document<'_>> {
    Document::parse(std::str::from_utf8(bytes).ok()?).ok()
}

#[derive(Clone, Debug)]
struct Comment {
    author: String,
    initials: String,
    date: String,
    paragraphs: Vec<String>,
    rich_paragraphs: Vec<Vec<CommentRun>>,
    para_ids: Vec<String>,
    order: usize,
    resolved: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct AuthorColor {
    pub(super) accent: &'static str,
    pub(super) highlight: &'static str,
    pub(super) border: &'static str,
}

pub(super) const AUTHOR_COLORS: [AuthorColor; 8] = [
    AuthorColor {
        accent: "D13438",
        highlight: "F6D6D7",
        border: "E6B4BF",
    },
    AuthorColor {
        accent: "0078D4",
        highlight: "CCE4F6",
        border: "B8CBE4",
    },
    AuthorColor {
        accent: "107C10",
        highlight: "CFE5CF",
        border: "B2D8C3",
    },
    AuthorColor {
        accent: "5C2D91",
        highlight: "DED5E9",
        border: "D0B8E3",
    },
    AuthorColor {
        accent: "CA5010",
        highlight: "F4DCCF",
        border: "E2C3AE",
    },
    AuthorColor {
        accent: "038387",
        highlight: "CDE6E7",
        border: "A8D6D6",
    },
    AuthorColor {
        accent: "881798",
        highlight: "E7D1EA",
        border: "DCB9C8",
    },
    AuthorColor {
        accent: "004E8C",
        highlight: "CCDCE8",
        border: "B0CFE5",
    },
];

const RESOLVED_HIGHLIGHT: &str = "F1F3F5";

#[derive(Default)]
struct AuthorPalette {
    indices: HashMap<String, usize>,
}

impl AuthorPalette {
    fn color_for(&mut self, author: &str) -> AuthorColor {
        let key = author.trim();
        if key.is_empty() {
            return AUTHOR_COLORS[0];
        }
        let norm = key.to_lowercase();
        let next = self.indices.len();
        let idx = *self.indices.entry(norm).or_insert(next);
        AUTHOR_COLORS[idx % AUTHOR_COLORS.len()]
    }
}

const W14: &str = "http://schemas.microsoft.com/office/word/2010/wordml";
const W15: &str = "http://schemas.microsoft.com/office/word/2012/wordml";

fn attr_ns_or_local<'a>(node: Node<'a, '_>, ns: &str, local: &str) -> Option<&'a str> {
    node.attribute((ns, local)).or_else(|| {
        node.attributes()
            .find(|a| a.name() == local)
            .map(|a| a.value())
    })
}

fn parse_comments(bytes: &[u8]) -> HashMap<String, Comment> {
    let Some(doc) = parse(bytes) else {
        return HashMap::new();
    };
    doc.root_element()
        .children()
        .filter(|n| is_w(*n, "comment"))
        .enumerate()
        .filter_map(|(order, n)| {
            let id = attr_w(n, "id")?.to_owned();
            let author = attr_w(n, "author").unwrap_or("").to_owned();
            let initials = attr_w(n, "initials")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(
                    || {
                        author
                            .split_whitespace()
                            .take(3)
                            .filter_map(|s| s.chars().next())
                            .collect::<String>()
                            .to_uppercase()
                    },
                    str::to_owned,
                );
            let rich_paragraphs: Vec<Vec<CommentRun>> = n
                .descendants()
                .filter(|p| is_w(*p, "p") && in_selected_alternate_content(*p))
                .map(|p| {
                    let mut runs: Vec<CommentRun> = Vec::new();
                    for r in p.descendants().filter(|el| is_w(*el, "r")) {
                        if !in_selected_alternate_content(r)
                            || r.ancestors().skip(1).find(|a| is_w(*a, "p")) != Some(p)
                        {
                            continue;
                        }
                        if r.ancestors().take_while(|a| *a != p).any(|a| {
                            is_removed_revision(a)
                                || (is_w(a, "r")
                                    && child_w(a, "rPr")
                                        .is_some_and(|pr| onoff_child(Some(pr), "vanish")))
                        }) {
                            continue;
                        }
                        let mut text = String::new();
                        for sub in r.descendants() {
                            if sub.tag_name().namespace() != Some(W_NS)
                                || !in_selected_alternate_content(sub)
                                || sub.ancestors().skip(1).find(|a| is_w(*a, "r")) != Some(r)
                            {
                                continue;
                            }
                            match sub.tag_name().name() {
                                "t" => {
                                    if let Some(t) = sub.text() {
                                        text.push_str(t);
                                    }
                                }
                                "tab" => text.push('\t'),
                                "br" | "cr" => text.push('\n'),
                                "noBreakHyphen" => text.push('\u{2011}'),
                                "sym" => {
                                    if let Some(hex) = attr_w(sub, "char")
                                        && let Ok(code) = u32::from_str_radix(hex, 16)
                                        && let Some(ch) = char::from_u32(code & 0xFFFF)
                                    {
                                        text.push(ch);
                                    }
                                }
                                _ => {}
                            }
                        }
                        if text.is_empty() {
                            continue;
                        }
                        let rpr = child_w(r, "rPr");
                        let in_hyperlink = r
                            .ancestors()
                            .skip(1)
                            .take_while(|a| *a != p)
                            .any(|a| is_w(a, "hyperlink"));
                        let bold = onoff_child(rpr, "b");
                        let italic = onoff_child(rpr, "i");
                        let explicit_u = rpr
                            .and_then(|pr| child_w(pr, "u"))
                            .and_then(|u| attr_w(u, "val"));
                        let underline = match explicit_u {
                            Some(v) => !v.eq_ignore_ascii_case("none"),
                            None => in_hyperlink,
                        };
                        let strike = onoff_child(rpr, "strike") || onoff_child(rpr, "dstrike");
                        let color = rpr
                            .and_then(|pr| child_w(pr, "color"))
                            .and_then(|c| attr_w(c, "val"))
                            .filter(|v| v.len() == 6 && v.bytes().all(|b| b.is_ascii_hexdigit()))
                            .map(|v| v.to_ascii_uppercase())
                            .or_else(|| in_hyperlink.then(|| "0563C1".to_owned()));
                        let font = rpr
                            .and_then(|pr| child_w(pr, "rFonts"))
                            .and_then(|f| attr_w(f, "ascii").or_else(|| attr_w(f, "hAnsi")))
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                        if let Some(prev) = runs.last_mut()
                            && prev.bold == bold
                            && prev.italic == italic
                            && prev.underline == underline
                            && prev.strike == strike
                            && prev.color == color
                            && prev.font == font
                        {
                            prev.text.push_str(&text);
                        } else {
                            runs.push(CommentRun {
                                text,
                                bold,
                                italic,
                                underline,
                                strike,
                                color,
                                font,
                            });
                        }
                    }
                    runs
                })
                .collect();
            let paragraphs: Vec<String> = rich_paragraphs
                .iter()
                .map(|runs| {
                    let mut s = String::new();
                    for run in runs {
                        s.push_str(&run.text);
                    }
                    s
                })
                .collect();
            let para_ids = n
                .descendants()
                .filter(|p| is_w(*p, "p"))
                .filter_map(|p| attr_ns_or_local(p, W14, "paraId"))
                .map(str::to_ascii_uppercase)
                .collect();
            let date = attr_w(n, "date").unwrap_or("").to_owned();
            Some((
                id,
                Comment {
                    author,
                    initials,
                    date,
                    paragraphs,
                    rich_paragraphs,
                    para_ids,
                    order,
                    resolved: false,
                },
            ))
        })
        .collect()
}

#[derive(Default)]
struct CommentThreads {
    roots: HashMap<String, String>,
    bodies: HashMap<String, Vec<(Comment, usize)>>,
}

impl CommentThreads {
    fn load(comments: &[u8], extended: Option<&[u8]>) -> Self {
        let mut comments = parse_comments(comments);
        let mut by_paragraph = HashMap::<String, String>::new();
        for (id, comment) in &comments {
            for pid in &comment.para_ids {
                by_paragraph.insert(pid.clone(), id.clone());
            }
        }
        let mut parents = HashMap::<String, String>::new();
        if let Some(doc) = extended.and_then(parse) {
            for node in doc
                .root_element()
                .children()
                .filter(|n| n.tag_name().name() == "commentEx")
            {
                let Some(id) = attr_ns_or_local(node, W15, "paraId")
                    .and_then(|s| by_paragraph.get(&s.to_ascii_uppercase()))
                else {
                    continue;
                };
                if let Some(done) = attr_ns_or_local(node, W15, "done") {
                    comments.get_mut(id).unwrap().resolved =
                        matches!(done, "1" | "true" | "on");
                }
                if let Some(parent) = attr_ns_or_local(node, W15, "paraIdParent")
                    .and_then(|s| by_paragraph.get(&s.to_ascii_uppercase()))
                {
                    parents.insert(id.clone(), parent.clone());
                }
            }
        }
        let mut out = Self::default();
        for (id, comment) in comments {
            let mut current = id.as_str();
            let mut seen = HashSet::new();
            while let Some(parent) = parents.get(current) {
                if !seen.insert(current) {
                    current = &id;
                    seen.clear();
                    break;
                }
                current = parent;
            }
            out.roots.insert(id.clone(), current.to_owned());
            out.bodies
                .entry(current.to_owned())
                .or_default()
                .push((comment, seen.len()));
        }
        for entries in out.bodies.values_mut() {
            entries.sort_unstable_by_key(|(c, depth)| (*depth != 0, c.order));
        }
        out
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum RevisionKind {
    Ins,
    Del,
    MoveFrom,
    MoveTo,
}

#[derive(Clone, Copy)]
struct Revision<'a> {
    kind: RevisionKind,
    author: &'a str,
}

impl<'a> Revision<'a> {
    fn of(n: Node<'a, '_>) -> Option<Self> {
        if n.tag_name().namespace() != Some(W_NS) {
            return None;
        }
        let kind = match n.tag_name().name() {
            "del" => RevisionKind::Del,
            "moveFrom" => RevisionKind::MoveFrom,
            "ins" => RevisionKind::Ins,
            "moveTo" => RevisionKind::MoveTo,
            _ => return None,
        };
        Some(Self {
            kind,
            author: attr_w(n, "author").unwrap_or(""),
        })
    }

    fn is_removed(self) -> bool {
        matches!(self.kind, RevisionKind::Del | RevisionKind::MoveFrom)
    }

    fn hidden(self, mode: RevisionsMode) -> bool {
        match mode {
            RevisionsMode::Accept => self.is_removed(),
            RevisionsMode::Reject => !self.is_removed(),
            RevisionsMode::Markup | RevisionsMode::MarkupWithFormatting => false,
        }
    }

    fn properties_with_color(self, color: &str) -> String {
        match self.kind {
            RevisionKind::Del => {
                format!(r#"<dcw:color dcw:val="{color}"/><dcw:strike dcw:val="1"/>"#)
            }
            RevisionKind::MoveFrom => {
                let color = if self.author.trim().is_empty() { "008000" } else { color };
                format!(r#"<dcw:color dcw:val="{color}"/><dcw:dstrike dcw:val="1"/>"#)
            }
            RevisionKind::MoveTo => {
                let color = if self.author.trim().is_empty() { "008000" } else { color };
                format!(r#"<dcw:color dcw:val="{color}"/><dcw:u dcw:val="double" dcw:color="{color}"/>"#)
            }
            RevisionKind::Ins => {
                format!(
                    r#"<dcw:color dcw:val="{color}"/><dcw:u dcw:val="single" dcw:color="{color}"/>"#
                )
            }
        }
    }
}

#[allow(dead_code)]
fn onoff_child(pr: Option<Node>, name: &str) -> bool {
    let Some(el) = pr.and_then(|p| child_w(p, name)) else {
        return false;
    };
    !matches!(
        attr_w(el, "val"),
        Some("0" | "false" | "off" | "none")
    )
}

#[allow(dead_code)]
fn describe_rpr_change(current_rpr: Node, change: Node) -> Vec<String> {
    let prev = child_w(change, "rPr");
    let mut parts = Vec::new();
    let toggle = |parts: &mut Vec<String>, tag: &str, on_label: &str, off_label: &str| {
        let cur = onoff_child(Some(current_rpr), tag);
        let old = onoff_child(prev, tag);
        if cur != old {
            parts.push(if cur { on_label } else { off_label }.to_owned());
        }
    };
    toggle(&mut parts, "b", "Bold", "Not Bold");
    toggle(&mut parts, "i", "Italic", "Not Italic");
    toggle(&mut parts, "strike", "Strikethrough", "Not Strikethrough");
    toggle(&mut parts, "dstrike", "Double strikethrough", "Not Strikethrough");
    toggle(&mut parts, "caps", "All Caps", "Not All Caps");
    toggle(&mut parts, "smallCaps", "Small Caps", "Not Small Caps");

    let cur_u = child_w(current_rpr, "u").and_then(|u| attr_w(u, "val"));
    let old_u = prev.and_then(|p| child_w(p, "u")).and_then(|u| attr_w(u, "val"));
    if cur_u != old_u {
        match cur_u {
            Some("none") | None => parts.push("No Underline".to_owned()),
            Some(_) => parts.push("Underline".to_owned()),
        }
    }
    let cur_font = child_w(current_rpr, "rFonts")
        .and_then(|f| attr_w(f, "ascii").or_else(|| attr_w(f, "hAnsi")).or_else(|| attr_w(f, "cs")));
    let old_font = prev
        .and_then(|p| child_w(p, "rFonts"))
        .and_then(|f| attr_w(f, "ascii").or_else(|| attr_w(f, "hAnsi")).or_else(|| attr_w(f, "cs")));
    if cur_font != old_font
        && let Some(font) = cur_font
    {
        parts.push(format!("Font: {font}"));
    }
    let cur_sz = child_w(current_rpr, "sz").and_then(|s| attr_w(s, "val"));
    let old_sz = prev.and_then(|p| child_w(p, "sz")).and_then(|s| attr_w(s, "val"));
    if cur_sz != old_sz
        && let Some(sz) = cur_sz.and_then(|v| v.parse::<f64>().ok())
    {
        let pt = sz / 2.0;
        if (pt.fract()).abs() < 0.01 {
            parts.push(format!("{} pt", pt as i64));
        } else {
            parts.push(format!("{pt:.1} pt"));
        }
    }
    let cur_col = child_w(current_rpr, "color").and_then(|c| attr_w(c, "val"));
    let old_col = prev.and_then(|p| child_w(p, "color")).and_then(|c| attr_w(c, "val"));
    if cur_col != old_col
        && let Some(col) = cur_col
    {
        if col.eq_ignore_ascii_case("auto") {
            parts.push("Font color: Auto".to_owned());
        } else {
            parts.push(format!("Font color: #{col}"));
        }
    }
    let cur_va = child_w(current_rpr, "vertAlign").and_then(|v| attr_w(v, "val"));
    let old_va = prev.and_then(|p| child_w(p, "vertAlign")).and_then(|v| attr_w(v, "val"));
    if cur_va != old_va {
        match cur_va {
            Some("superscript") => parts.push("Superscript".to_owned()),
            Some("subscript") => parts.push("Subscript".to_owned()),
            _ => parts.push("Baseline".to_owned()),
        }
    }
    if child_w(current_rpr, "highlight").and_then(|h| attr_w(h, "val"))
        != prev.and_then(|p| child_w(p, "highlight")).and_then(|h| attr_w(h, "val"))
    {
        parts.push("Highlight".to_owned());
    }
    if child_w(current_rpr, "shd").and_then(|s| attr_w(s, "fill"))
        != prev.and_then(|p| child_w(p, "shd")).and_then(|s| attr_w(s, "fill"))
    {
        parts.push("Shading".to_owned());
    }
    let cur_rstyle = child_w(current_rpr, "rStyle").and_then(|s| attr_w(s, "val"));
    let old_rstyle = prev
        .and_then(|p| child_w(p, "rStyle"))
        .and_then(|s| attr_w(s, "val"));
    if cur_rstyle != old_rstyle
        && let Some(style) = cur_rstyle
    {
        parts.push(format!("Style: {style}"));
    }
    if child_w(current_rpr, "spacing").and_then(|s| attr_w(s, "val"))
        != prev.and_then(|p| child_w(p, "spacing")).and_then(|s| attr_w(s, "val"))
    {
        parts.push("Character spacing".to_owned());
    }
    parts
}

#[allow(dead_code)]
fn describe_ppr_change(current_ppr: Node, change: Node) -> Vec<String> {
    let prev = child_w(change, "pPr");
    let mut parts = Vec::new();
    let cur_jc = child_w(current_ppr, "jc").and_then(|j| attr_w(j, "val"));
    let old_jc = prev.and_then(|p| child_w(p, "jc")).and_then(|j| attr_w(j, "val"));
    if cur_jc != old_jc {
        let label = match cur_jc {
            Some("center") => "Centered",
            Some("right" | "end") => "Align Right",
            Some("both" | "distribute") => "Justified",
            _ => "Align Left",
        };
        parts.push(label.to_owned());
    }
    let cur_style = child_w(current_ppr, "pStyle").and_then(|s| attr_w(s, "val"));
    let old_style = prev.and_then(|p| child_w(p, "pStyle")).and_then(|s| attr_w(s, "val"));
    if cur_style != old_style
        && let Some(style) = cur_style
    {
        parts.push(format!("Style: {style}"));
    }
    let cur_ind = child_w(current_ppr, "ind");
    let old_ind = prev.and_then(|p| child_w(p, "ind"));
    if cur_ind.is_some() != old_ind.is_some()
        || cur_ind.and_then(|i| attr_w(i, "left")) != old_ind.and_then(|i| attr_w(i, "left"))
        || cur_ind.and_then(|i| attr_w(i, "right")) != old_ind.and_then(|i| attr_w(i, "right"))
        || cur_ind.and_then(|i| attr_w(i, "firstLine")) != old_ind.and_then(|i| attr_w(i, "firstLine"))
        || cur_ind.and_then(|i| attr_w(i, "hanging")) != old_ind.and_then(|i| attr_w(i, "hanging"))
    {
        parts.push("Indent".to_owned());
    }
    if child_w(current_ppr, "spacing").and_then(|s| attr_w(s, "after"))
        != prev.and_then(|p| child_w(p, "spacing")).and_then(|s| attr_w(s, "after"))
        || child_w(current_ppr, "spacing").and_then(|s| attr_w(s, "before"))
            != prev.and_then(|p| child_w(p, "spacing")).and_then(|s| attr_w(s, "before"))
        || child_w(current_ppr, "spacing").and_then(|s| attr_w(s, "line"))
            != prev.and_then(|p| child_w(p, "spacing")).and_then(|s| attr_w(s, "line"))
    {
        parts.push("Spacing".to_owned());
    }
    if onoff_child(Some(current_ppr), "bidi") != onoff_child(prev, "bidi") {
        parts.push(if onoff_child(Some(current_ppr), "bidi") {
            "Right-to-Left".to_owned()
        } else {
            "Left-to-Right".to_owned()
        });
    }
    if child_w(current_ppr, "numPr").is_some() != prev.and_then(|p| child_w(p, "numPr")).is_some() {
        parts.push("Numbering".to_owned());
    }
    if child_w(current_ppr, "pBdr").is_some() != prev.and_then(|p| child_w(p, "pBdr")).is_some() {
        parts.push("Borders".to_owned());
    }
    if child_w(current_ppr, "shd").and_then(|s| attr_w(s, "fill"))
        != prev.and_then(|p| child_w(p, "shd")).and_then(|s| attr_w(s, "fill"))
    {
        parts.push("Shading".to_owned());
    }
    if onoff_child(Some(current_ppr), "keepNext") != onoff_child(prev, "keepNext") {
        parts.push("Keep with next".to_owned());
    }
    if onoff_child(Some(current_ppr), "pageBreakBefore") != onoff_child(prev, "pageBreakBefore") {
        parts.push("Page break before".to_owned());
    }
    parts
}

struct FormatGroup<'a> {
    author: &'a str,
    date: &'a str,
    descriptions: Vec<String>,
    anchor: usize,
}

fn collect_paragraph_format_changes<'a>(
    p: Node<'a, '_>,
    table_labels: bool,
) -> Vec<FormatGroup<'a>> {
    let mut groups = Vec::<FormatGroup>::new();
    let mut add = |change: Node<'a, '_>, descriptions: Vec<String>, anchor| {
        if descriptions.is_empty() {
            return;
        }
        let author = attr_w(change, "author").unwrap_or("");
        let date = attr_w(change, "date").unwrap_or("");
        let index = groups.iter()
            .position(|group| group.author == author && group.date == date)
            .unwrap_or_else(|| {
                groups.push(FormatGroup { author, date, descriptions: Vec::new(), anchor });
                groups.len() - 1
            });
        let items = &mut groups[index].descriptions;
        for description in descriptions {
            if !items.contains(&description) {
                items.push(description);
            }
        }
    };

    // Anchor a paragraph change at its first visible run and a character
    // change at the affected run. Do not visit other stories or inactive choices.
    let mut runs = p.descendants().filter(|n| is_w(*n, "r"))
        .filter(|r| r.ancestors().find(|a| is_w(*a, "p")) == Some(p))
        .filter(|r| in_selected_alternate_content(*r))
        .filter(|r| r.children().any(|n| {
            (is_w(n, "t") || is_w(n, "delText")) && n.text().is_some_and(|t| !t.is_empty())
                || is_w(n, "drawing") || is_w(n, "pict") || is_w(n, "object") || is_w(n, "sym")
        })).peekable();
    // Table edits have inline change bars. Their supplemental labels belong
    // in the comment margin and must not open it in the inline-only view.
    if table_labels && let Some((change, description)) = table_changes::merge_label(p)
        && let Some(first) = runs.peek()
    {
        add(change, vec![description.to_owned()], first.range().start);
    }
    if let Some(ppr) = child_w(p, "pPr")
        && let Some(change) = child_w(ppr, "pPrChange")
        && let Some(first) = runs.peek()
    {
        add(change, describe_ppr_change(ppr, change), first.range().start);
    }
    for run in runs {
        for rpr in run.children().filter(|n| is_w(*n, "rPr")) {
            if let Some(change) = child_w(rpr, "rPrChange") {
                add(change, describe_rpr_change(rpr, change), run.range().start);
            }
        }
    }
    groups
}

pub(crate) fn has_change_bar(node: Node) -> bool {
    node.attribute((margin::REVIEW_NS, "changed")) == Some("1")
}

pub(crate) fn has_para_level_change_bar(node: Node) -> bool {
    node.attribute((margin::REVIEW_NS, "pchanged")) == Some("1")
}

pub(crate) fn has_row_level_change_bar(node: Node) -> bool {
    node.attribute((margin::REVIEW_NS, "trchanged")) == Some("1")
}

pub(crate) fn has_run_revision(node: Node) -> bool {
    node.attribute((margin::REVIEW_NS, "rchanged")) == Some("1")
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListEdit {
    Inserted,
    Deleted,
}

pub(crate) fn list_edit(p: Node) -> Option<ListEdit> {
    // Row revisions affect list membership but do not decorate cell text.
    // Do not propagate a surrounding row through a separate text story.
    p.ancestors()
        .take_while(|a| !is_w(*a, "txbxContent"))
        .filter(|a| *a == p || is_w(*a, "tr"))
        .filter_map(|a| a.attribute((margin::REVIEW_NS, "listEdit")))
        .filter_map(|kind| match kind {
            "del" => Some(ListEdit::Deleted),
            "ins" => Some(ListEdit::Inserted),
            _ => None,
        })
        .reduce(|a, b| if a == ListEdit::Deleted { a } else { b })
}

pub(crate) fn deleted_run(r: Node) -> bool {
    r.attribute((margin::REVIEW_NS, "removed")) == Some("1")
}

fn paragraph_has_para_level_revision(p: Node, inherited: Option<Revision>) -> bool {
    if inherited.is_some() {
        return true;
    }
    let Some(ppr) = child_w(p, "pPr") else {
        return false;
    };
    if ppr.children().any(|c| {
        c.tag_name().namespace() == Some(W_NS)
            && matches!(c.tag_name().name(), "pPrChange" | "numberingChange" | "sectPrChange")
    }) {
        return true;
    }
    if child_w(ppr, "sectPr").is_some_and(|s| child_w(s, "sectPrChange").is_some()) {
        return true;
    }
    if child_w(ppr, "numPr").is_some_and(|num| {
        num.children().any(|c| {
            c.tag_name().namespace() == Some(W_NS)
                && matches!(c.tag_name().name(), "numberingChange" | "ins" | "del")
        })
    }) {
        return true;
    }
    child_w(ppr, "rPr").is_some_and(|rpr| {
        rpr.children().any(|c| {
            c.tag_name().namespace() == Some(W_NS)
                && matches!(
                    c.tag_name().name(),
                    "ins" | "del" | "moveFrom" | "moveTo" | "rPrChange"
                )
        })
    })
}

fn paragraph_has_visible_content(p: Node) -> bool {
    p.descendants().skip(1).any(|n| {
        if !in_selected_alternate_content(n) {
            return false;
        }
        if n.tag_name().namespace() == Some(M_NS)
            && matches!(n.tag_name().name(), "oMath" | "oMathPara")
        {
            return true;
        }
        if n.tag_name().namespace() != Some(W_NS) {
            return false;
        }
        match n.tag_name().name() {
            "t" | "delText" => n.text().is_some_and(|t| !t.is_empty()),
            "drawing" | "pict" | "object" | "sym" | "tab" | "ptab" | "noBreakHyphen"
                | "footnoteReference" | "endnoteReference" => true,
            _ => false,
        }
    })
}

fn paragraph_has_revision(p: Node, inherited: Option<Revision>) -> bool {
    if inherited.is_some() {
        return true;
    }
    let has_rev = p.descendants().skip(1).any(|n| {
        n.tag_name().namespace() == Some(W_NS)
            && matches!(
                n.tag_name().name(),
                "ins" | "del" | "moveFrom" | "moveTo" | "rPrChange" | "pPrChange"
                    | "numberingChange" | "sectPrChange"
            )
            && n.ancestors().skip(1).find(|a| is_w(*a, "p")) == Some(p)
            && in_selected_alternate_content(n)
    });
    if !has_rev {
        return false;
    }
    // Do not force a change bar on completely empty vanished paragraphs (which would
    // disable `is_vanished` collapsing in layout and add spurious lines/pages).
    let mark_vanished = child_w(p, "pPr")
        .and_then(|pr| child_w(pr, "rPr"))
        .is_some_and(|rpr| onoff_child(Some(rpr), "vanish"));
    if mark_vanished && !paragraph_has_visible_content(p) {
        return false;
    }
    true
}

fn row_revision<'a>(node: Node<'a, '_>) -> Option<Revision<'a>> {
    if !is_w(node, "tr") {
        return None;
    }
    child_w(node, "trPr")?.children().find_map(Revision::of)
}

fn cell_revision<'a>(node: Node<'a, '_>) -> Option<Revision<'a>> {
    if !is_w(node, "tc") {
        return None;
    }
    child_w(node, "tcPr")?.children().find_map(|change| {
        let kind = if is_w(change, "cellDel") {
            RevisionKind::Del
        } else if is_w(change, "cellIns") {
            RevisionKind::Ins
        } else {
            return None;
        };
        Some(Revision {
            kind,
            author: attr_w(change, "author").unwrap_or(""),
        })
    })
}

fn table_has_table_level_revision(row: Node) -> bool {
    let Some(tbl) = row.parent_element().filter(|p| is_w(*p, "tbl")) else {
        return false;
    };
    child_w(tbl, "tblPr").is_some_and(|pr| child_w(pr, "tblPrChange").is_some())
        || child_w(tbl, "tblGrid").is_some_and(|g| child_w(g, "tblGridChange").is_some())
}

fn row_has_revision(row: Node, inherited: Option<Revision>) -> bool {
    inherited.is_some()
        || table_has_table_level_revision(row)
        || row.descendants().any(|n| {
            n.tag_name().namespace() == Some(W_NS)
                && matches!(
                    n.tag_name().name(),
                    "ins" | "del" | "moveFrom" | "moveTo" | "rPrChange" | "pPrChange"
                        | "trPrChange" | "tcPrChange" | "tblPrExChange" | "numberingChange"
                        | "sectPrChange" | "cellIns" | "cellDel" | "cellMerge"
                )
                && !n.ancestors().take_while(|a| *a != row).any(|a| is_w(a, "txbxContent"))
                && in_selected_alternate_content(n)
        })
}

fn is_removed_revision(node: Node) -> bool {
    Revision::of(node)
        .or_else(|| row_revision(node))
        .is_some_and(Revision::is_removed)
}

#[derive(Default)]
struct StoryFields {
    removed_marker: bool,
    open: Vec<FieldMarkers>,
    original_open: Vec<(NodeId, bool)>,
}

struct FieldMarkers {
    begin: NodeId,
    separators: Vec<NodeId>,
    removed_separator: bool,
}

fn markup_field_markers(root: Node) -> HashSet<NodeId> {
    let mut hidden = HashSet::new();
    let mut stories = HashMap::<NodeId, StoryFields>::new();
    for marker in root.descendants().filter(|n| is_w(*n, "fldChar")) {
        if !marker.parent_element().is_some_and(|p| is_w(p, "r"))
            || !in_selected_alternate_content(marker)
        {
            continue;
        }
        let scope = marker
            .ancestors()
            .find(|n| {
                is_w(*n, "tc") || is_w(*n, "footnote") || is_w(*n, "endnote")
                    || is_w(*n, "txbxContent")
            })
            .unwrap_or(root);
        let fields = stories.entry(scope.id()).or_default();
        let kind = attr_w(marker, "fldCharType");
        let removed = marker.ancestors().any(|a| {
            is_removed_revision(a) || cell_revision(a).is_some_and(Revision::is_removed)
        });
        if removed {
            hidden.insert(marker.id());
            fields.removed_marker = true;
        }
        match kind {
            Some("begin") => {
                fields.original_open.push((marker.id(), removed));
                if !removed {
                    fields.open.push(FieldMarkers {
                        begin: marker.id(),
                        separators: Vec::new(),
                        removed_separator: false,
                    });
                }
            }
            Some("separate") => {
                if let Some(&(orig_id, orig_removed)) = fields.original_open.last() {
                    if orig_removed {
                        if !removed {
                            hidden.insert(marker.id());
                            fields.removed_marker = true;
                        }
                    } else if let Some(field) = fields.open.iter_mut().rev().find(|f| f.begin == orig_id) {
                        if removed {
                            field.removed_separator = true;
                        } else {
                            field.separators.push(marker.id());
                        }
                    }
                }
            }
            Some("end") => {
                if let Some((orig_id, orig_removed)) = fields.original_open.pop() {
                    if orig_removed {
                        if !removed {
                            hidden.insert(marker.id());
                            fields.removed_marker = true;
                        }
                    } else if !removed
                        && let Some(pos) = fields.open.iter().rposition(|f| f.begin == orig_id)
                    {
                        let field = fields.open.remove(pos);
                        if field.removed_separator && field.separators.is_empty() {
                            hidden.extend([field.begin, marker.id()]);
                        }
                    }
                } else if !removed && fields.removed_marker {
                    hidden.insert(marker.id());
                }
            }
            _ => {}
        }
    }
    // A surviving begin with a deleted end would swallow the following text.
    // In a story affected by a deletion, render unclosed fields as literal runs.
    for fields in stories.into_values().filter(|fields| fields.removed_marker) {
        for field in fields.open {
            hidden.insert(field.begin);
            hidden.extend(field.separators);
        }
    }
    hidden
}

pub(crate) fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub(crate) fn text_element(s: &str) -> String {
    let mut out = String::new();
    for (i, line) in s.split('\n').enumerate() {
        if i > 0 {
            let _ = write!(out, r#"<dcw:br xmlns:dcw="{W_NS}"/>"#);
        }
        let _ = write!(
            out,
            r#"<dcw:t xmlns:dcw="{W_NS}" xml:space="preserve">{}</dcw:t>"#,
            escape_xml(line)
        );
    }
    out
}

fn run(s: &str, props: &str) -> String {
    format!(
        r#"<dcw:r xmlns:dcw="{W_NS}"><dcw:rPr>{props}</dcw:rPr>{}</dcw:r>"#,
        text_element(s)
    )
}

fn paragraph(s: &str, props: &str) -> String {
    format!(r#"<dcw:p xmlns:dcw="{W_NS}">{}</dcw:p>"#, run(s, props))
}

fn comment_body(c: &Comment, marker: &str) -> String {
    let mut title = format!("{marker} {}", c.author);
    if !c.date.is_empty() {
        let _ = write!(title, " ({})", c.date);
    }
    if c.resolved {
        title.push_str(" [Resolved]");
    }
    let props = if c.resolved {
        r#"<dcw:color dcw:val="718096"/>"#
    } else {
        ""
    };
    let mut result = paragraph(&title, &format!("<dcw:b/>{props}"));
    for line in &c.paragraphs {
        result.push_str(&paragraph(line, props));
    }
    result
}

fn thread_body(entries: &[(Comment, usize)], marker: &str) -> String {
    let mut out = String::new();
    for (comment, depth) in entries {
        let label = if *depth == 0 { marker } else { "↳" };
        out.push_str(&comment_body(comment, label));
    }
    out
}

/// Get the end of the opening tag, including for attributes containing '>'.
pub(crate) fn opening_end(xml: &str, at: usize) -> usize {
    let mut quote = None;
    for (offset, ch) in xml.as_bytes()[at..].iter().copied().enumerate() {
        match (quote, ch) {
            (Some(q), c) if q == c => quote = None,
            (None, b'\'' | b'"') => quote = Some(ch),
            (None, b'>') => return at + offset + 1,
            _ => {}
        }
    }
    unreachable!("element parsed by roxmltree")
}

pub(crate) type Edits = Vec<(Range<usize>, String)>;

pub(crate) fn apply_edits(xml: &str, mut edits: Edits) -> String {
    edits.sort_by_key(|(r, _)| (r.start, r.end));
    let mut out = String::with_capacity(xml.len());
    let mut pos = 0;
    for (r, data) in edits {
        out.push_str(&xml[pos..r.start]);
        out.push_str(&data);
        pos = r.end;
    }
    out.push_str(&xml[pos..]);
    out
}

fn close_at(xml: &str, n: Node) -> usize {
    let range = n.range();
    range.start + xml[range].rfind("</").unwrap()
}

fn append_children(xml: &str, n: Node, content: &str) -> String {
    apply_edits(xml, vec![insert_children(xml, n, content)])
}

fn insert_children(xml: &str, n: Node, content: &str) -> (Range<usize>, String) {
    let start = n.range().start;
    let end = opening_end(xml, start);
    if xml.as_bytes()[end - 2] == b'/' {
        let qname = xml[start + 1..end - 2]
            .split_ascii_whitespace()
            .next()
            .unwrap();
        (end - 2..end, format!(">{content}</{qname}>"))
    } else {
        let close = close_at(xml, n);
        (close..close, content.to_owned())
    }
}

fn added_namespaces(xml: &str, node: Node, parent: Option<Node>) -> String {
    let start = node.range().start;
    let opening = &xml[start..opening_end(xml, start)];
    let mut out = String::new();
    for binding in node.namespaces() {
        let prefix = binding.name();
        if prefix == Some("xml")
            || parent.and_then(|p| p.lookup_namespace_uri(prefix)) == Some(binding.uri())
        {
            continue;
        }
        let name = prefix.map_or_else(|| "xmlns".to_owned(), |p| format!("xmlns:{p}"));
        // Inspect names of attributes, skipping all quoted values.
        let mut attrs = opening.splitn(2, char::is_whitespace).nth(1).unwrap_or("");
        let mut declared = false;
        while let Some(equals) = attrs.find('=') {
            if attrs[..equals].trim() == name {
                declared = true;
                break;
            }
            let v = attrs[equals + 1..].trim_start();
            let Some(q) = v.chars().next().filter(|c| matches!(c, '\'' | '"')) else {
                break;
            };
            let Some(end) = v[1..].find(q) else { break };
            attrs = &v[end + 2..];
        }
        if !declared {
            let _ = write!(out, " {name}=\"{}\"", escape_xml(binding.uri()));
        }
    }
    out
}

fn decorate(
    xml: &str,
    node: Node,
    revision: Option<(Revision, &'static str)>,
    highlight_color: Option<&str>,
    strip_vanish: bool,
    mode: RevisionsMode,
    edits: &mut Edits,
) {
    let rpr = child_w(node, "rPr");
    let change = rpr.and_then(|p| child_w(p, "rPrChange"));
    let restored = change
        .filter(|_| mode == RevisionsMode::Reject)
        .and_then(|c| child_w(c, "rPr"));
    let strip_change = change.is_some() && mode == RevisionsMode::Markup;
    let has_vanish = strip_vanish && rpr.and_then(|p| child_w(p, "vanish")).is_some();
    if revision.is_none()
        && highlight_color.is_none()
        && restored.is_none()
        && !strip_change
        && !has_vanish
    {
        return;
    }
    let mut props = revision
        .map_or_else(String::new, |(rev, color)| rev.properties_with_color(color));
    if let Some(color) = highlight_color {
        let _ = write!(props, r#"<dcw:shd dcw:val="clear" dcw:fill="{color}"/>"#);
    }
    let edit_rpr = restored.or(rpr);
    if let Some(r) = edit_rpr {
        for child in r.children().filter(|n| n.is_element()) {
            if (highlight_color.is_some() && (is_w(child, "shd") || is_w(child, "highlight")))
                || (has_vanish && is_w(child, "vanish"))
                || revision.is_some_and(|(m, _)| {
                    is_w(child, "color")
                        || if m.is_removed() {
                            is_w(child, "strike") || is_w(child, "dstrike")
                        } else {
                            is_w(child, "u")
                        }
                })
                || is_w(child, "rPrChange")
            {
                continue;
            }
            props.push_str(&xml[child.range()]);
        }
    }
    let at = opening_end(xml, node.range().start);
    let range = rpr.map_or(at..at, |r| r.range());
    let mut namespaces = String::new();
    if let Some(source) = edit_rpr {
        for ns in source.namespaces() {
            let prefix = ns.name();
            if matches!(prefix, Some("xml" | "dcw"))
                || node.lookup_namespace_uri(prefix) == Some(ns.uri())
            {
                continue;
            }
            let suffix = prefix.map_or_else(String::new, |p| format!(":{p}"));
            let _ = write!(namespaces, " xmlns{suffix}=\"{}\"", escape_xml(ns.uri()));
        }
    }
    edits.push((
        range,
        format!(r#"<dcw:rPr xmlns:dcw="{W_NS}"{namespaces}>{props}</dcw:rPr>"#),
    ));
}

#[allow(dead_code)]
fn mark_row(xml: &str, row: Node, revision: Revision, edits: &mut Edits) {
    let color = if revision.is_removed() { "FADBD8" } else { "DDF2E1" };
    let fill = format!(r#"<dcw:shd xmlns:dcw="{W_NS}" dcw:val="clear" dcw:fill="{color}"/>"#);
    for cell in row.children().filter(|n| is_w(*n, "tc")) {
        if let Some(props) = child_w(cell, "tcPr") {
            let (range, replacement) = if let Some(old) = child_w(props, "shd") {
                (old.range(), fill.clone())
            } else {
                insert_children(xml, props, &fill)
            };
            edits.push((range, replacement));
        } else {
            let at = opening_end(xml, cell.range().start);
            edits.push((
                at..at,
                format!(r#"<dcw:tcPr xmlns:dcw="{W_NS}">{fill}</dcw:tcPr>"#),
            ));
        }
    }
}

/// A removed paragraph mark joins the runs to the next paragraph in the
/// same block container. The final paragraph mark owns its properties.
// A range endpoint is markup between blocks. It does not end a paragraph
// story, but its position relative to the joined runs must survive the merge.
fn is_range_boundary(node: Node) -> bool {
    node.tag_name().namespace() == Some(W_NS)
        && matches!(node.tag_name().name(),
            "bookmarkStart" | "bookmarkEnd" | "commentRangeStart" | "commentRangeEnd"
            | "moveFromRangeStart" | "moveFromRangeEnd" | "moveToRangeStart" | "moveToRangeEnd")
}

fn merge_paragraph_marks(mut xml: String, mode: RevisionsMode) -> String {
    if mode == RevisionsMode::Markup {
        return xml;
    }
    loop {
        let Ok(doc) = Document::parse(&xml) else { return xml };
        let joins = |p: Node| {
            is_w(p, "p") && child_w(p, "pPr").and_then(|pr| child_w(pr, "rPr"))
                .is_some_and(|pr| pr.children().filter_map(Revision::of).any(|r| r.hidden(mode)))
        };
        let mut groups = Vec::new();
        for start in doc.descendants().filter(|&p| joins(p)) {
            if start.prev_siblings().skip(1).find(|n| n.is_element() && !is_range_boundary(*n))
                .is_some_and(joins)
            {
                continue;
            }
            let mut group = vec![start];
            let mut current = start;
            while joins(current) {
                let Some(next) = current.next_siblings().skip(1)
                    .find(|n| n.is_element() && !is_range_boundary(*n))
                    .filter(|&p| is_w(p, "p")) else { break };
                group.push(next);
                current = next;
            }
            // A table cannot take the preceding paragraph's runs. When the
            // mark and all content are removed, there is no line left to lay
            // out. Do not discard a section boundary or a live range anchor.
            let empty_before_table = joins(current)
                && current.next_siblings().skip(1)
                    .find(|n| n.is_element() && !is_range_boundary(*n))
                    .is_some_and(|n| is_w(n, "tbl"))
                && group.iter().all(|p| p.children().filter(Node::is_element).all(|n| {
                    (is_w(n, "pPr") && child_w(n, "sectPr").is_none())
                        || Revision::of(n).is_some_and(|r| r.hidden(mode))
                }));
            if empty_before_table || group.len() > 1 {
                groups.push((group, empty_before_table));
            }
        }
        if groups.is_empty() {
            return xml;
        }
        // Nested text boxes are independent stories. Join their marks before
        // copying an enclosing paragraph so the byte ranges never overlap.
        let depth = groups.iter().map(|(g, _)| g[0].ancestors().count()).max().unwrap();
        let mut edits = Vec::new();
        for (group, removed) in groups.iter().filter(|(g, _)| g[0].ancestors().count() == depth) {
            if *removed {
                edits.extend(group.iter().map(|p| (p.range(), String::new())));
                continue;
            }
            let (last, preceding) = group.split_last().unwrap();
            let mut content = String::new();
            for paragraph in preceding {
                let runs = paragraph.children().filter(|n| n.is_element() && !is_w(*n, "pPr"));
                let boundaries = paragraph.next_siblings().skip(1).filter(Node::is_element)
                    .take_while(|&n| is_range_boundary(n));
                for child in runs.chain(boundaries) {
                    let mut item = xml[child.range()].to_owned();
                    let ns = added_namespaces(&xml, child, Some(*last));
                    if !ns.is_empty() {
                        let name_end = item.find([' ', '\t', '\n', '\r', '/', '>']).unwrap();
                        item.insert_str(name_end, &ns);
                    }
                    content.push_str(&item);
                }
            }
            let start = group[0].range().start;
            edits.push((start..last.range().start, String::new()));
            if !content.is_empty() {
                if let Some(pr) = child_w(*last, "pPr") {
                    let at = pr.range().end;
                    edits.push((at..at, content));
                } else if let Some(child) = last.first_element_child() {
                    let at = child.range().start;
                    edits.push((at..at, content));
                } else {
                    edits.push(insert_children(&xml, *last, &content));
                }
            }
        }
        xml = apply_edits(&xml, edits);
    }
}

fn doc_default_ppr_spacing(styles_bytes: Option<&[u8]>) -> Option<String> {
    let doc = parse(styles_bytes?)?;
    let spacing = doc
        .root_element()
        .children()
        .find(|n| is_w(*n, "docDefaults"))
        .and_then(|d| child_w(d, "pPrDefault"))
        .and_then(|d| child_w(d, "pPr"))
        .and_then(|p| child_w(p, "spacing"))?;
    let mut out = format!(r#"<dcw:spacing xmlns:dcw="{W_NS}""#);
    for attr in spacing.attributes() {
        if attr.namespace() == Some(W_NS) || attr.namespace().is_none() {
            let _ = write!(out, r#" dcw:{}="{}""#, attr.name(), escape_xml(attr.value()));
        }
    }
    out.push_str("/>");
    Some(out)
}

fn restore_deleted_cell_mark_defaults(
    xml: String,
    mode: RevisionsMode,
    default_spacing: Option<&str>,
) -> String {
    let Some(spacing_xml) = default_spacing else {
        return xml;
    };
    let Ok(doc) = Document::parse(&xml) else {
        return xml;
    };
    let mut edits = Vec::new();
    for p in doc.descendants().filter(|&n| is_w(n, "p")) {
        if !p.parent_element().is_some_and(|parent| is_w(parent, "tc")) {
            continue;
        }
        if p.next_siblings().skip(1).any(|n| is_w(n, "p")) {
            continue;
        }
        let Some(ppr) = child_w(p, "pPr") else {
            continue;
        };
        if child_w(ppr, "spacing").is_some() {
            continue;
        }
        let hidden_mark = child_w(ppr, "rPr")
            .is_some_and(|rpr| rpr.children().filter_map(Revision::of).any(|r| r.hidden(mode)));
        if hidden_mark {
            edits.push(insert_children(&xml, ppr, spacing_xml));
        }
    }
    if edits.is_empty() {
        xml
    } else {
        apply_edits(&xml, edits)
    }
}

fn accept_rows(root: Node) -> Edits {
    let deleted = |n| row_revision(n).or_else(|| cell_revision(n)).is_some_and(Revision::is_removed);
    root.descendants()
        .filter(|&n| deleted(n))
        .filter(|n| !n.ancestors().skip(1).any(deleted))
        .map(|n| (n.range(), String::new()))
        .collect()
}

const MAIN: &str = "word/document.xml";
const FOOTNOTES: &str = "word/footnotes.xml";
const BADGE: &str = r#"<dcw:color dcw:val="765105"/><dcw:sz dcw:val="16"/>"#;

struct Annotations {
    threads: CommentThreads,
    palette: AuthorPalette,
    margin: MarginComments,
    mode: CommentsMode,
    ids: Vec<String>,
    numbers: HashMap<String, usize>,
    footnotes: String,
    used_notes: HashSet<i64>,
    next_note: i64,
}

impl Annotations {
    fn root_info(&mut self, id: &str) -> Option<(String, AuthorColor, bool)> {
        let root = self.threads.roots.get(id)?.clone();
        let entry = &self.threads.bodies.get(&root)?.first()?.0;
        let resolved = entry.resolved;
        let color = self.palette.color_for(&entry.author);
        Some((root, color, resolved))
    }

    fn active_margin_highlight(&mut self, active: &[String]) -> Option<&'static str> {
        let mut any_resolved = false;
        for id in active.iter().rev() {
            if let Some((_, color, resolved)) = self.root_info(id) {
                if !resolved {
                    return Some(color.highlight);
                }
                any_resolved = true;
            }
        }
        any_resolved.then_some(RESOLVED_HIGHLIGHT)
    }

    fn anchor(&mut self, node: Node, id: &str, in_body: bool) -> String {
        let root_id = self.threads.roots[id].clone();
        let new = !self.numbers.contains_key(&root_id);
        let number = *self.numbers.entry(root_id.clone()).or_insert_with(|| {
            self.ids.push(root_id.clone());
            self.ids.len()
        });
        let in_run = node.parent_element().is_some_and(|p| is_w(p, "r"));
        if self.mode == CommentsMode::Margin {
            if !new {
                return String::new();
            }
            let entries = self.threads.bodies[&root_id].clone();
            let colored: Vec<_> = entries
                .into_iter()
                .map(|(comment, _)| {
                    let color = self.palette.color_for(&comment.author);
                    (comment, color)
                })
                .collect();
            let card_no = self.margin.add_comment_thread(number, colored);
            return margin::xml_anchor(card_no, in_run);
        }
        let entries = &self.threads.bodies[&root_id];
        let comment = &entries[0].0;
        let label = match self.mode {
            CommentsMode::Inline => format!("[{} #{root_id}]", comment.initials),
            CommentsMode::Endnotes => format!("[{number}]"),
            CommentsMode::Hide | CommentsMode::Margin => unreachable!(),
        };
        let text = if self.mode == CommentsMode::Inline && !in_body && new {
            let text = entries
                .iter()
                .map(|(c, level)| {
                    let body = c.paragraphs.join(" ");
                    let status = if c.resolved { " [Resolved]" } else { "" };
                    if *level == 0 {
                        format!("{body}{status}")
                    } else {
                        format!("↳ {} {body}{status}", c.author)
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            format!(" {label} ({text})")
        } else {
            format!(" {label}")
        };
        let mut marker = if in_run {
            text_element(&text)
        } else {
            run(&text, BADGE)
        };
        if self.mode == CommentsMode::Inline && in_body && new {
            while !self.used_notes.insert(self.next_note) {
                self.next_note += 1;
            }
            let id = self.next_note;
            let body = thread_body(entries, &label);
            let _ = write!(
                self.footnotes,
                r#"<dcw:footnote xmlns:dcw="{W_NS}" dcw:id="{id}">{body}</dcw:footnote>"#
            );
            let reference = format!(
                r#"<dcw:footnoteReference xmlns:dcw="{W_NS}" dcw:id="{id}" dcw:customMarkFollows="1"/>"#
            );
            if in_run {
                marker.push_str(&reference);
            } else {
                let _ = write!(marker, r#"<dcw:r xmlns:dcw="{W_NS}">{reference}</dcw:r>"#);
            }
        }
        marker
    }
}

fn synthesize_markup_tbl_grid(tbl_grid: Node) -> Option<String> {
    let tbl = tbl_grid.parent_element().filter(|p| is_w(*p, "tbl"))?;
    let has_cell_rev = tbl.descendants().any(|n| {
        (is_w(n, "cellDel") || is_w(n, "cellIns"))
            && n.ancestors().find(|a| is_w(*a, "tbl")) == Some(tbl)
    });
    if !has_cell_rev {
        return None;
    }
    let cur_cols: Vec<i64> = tbl_grid
        .children()
        .filter(|c| is_w(*c, "gridCol"))
        .map(|c| attr_w(c, "w").and_then(|v| v.parse::<i64>().ok()).unwrap_or(0))
        .collect();
    let mut max_cols = cur_cols.len();
    let mut col_tc_widths: HashMap<usize, i64> = HashMap::new();
    for tr in crate::xml_util::structural_children(tbl).filter(|n| is_w(*n, "tr")) {
        let tr_pr = child_w(tr, "trPr");
        let before = tr_pr
            .and_then(|p| child_w(p, "gridBefore"))
            .and_then(|n| attr_w(n, "val"))
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        let after = tr_pr
            .and_then(|p| child_w(p, "gridAfter"))
            .and_then(|n| attr_w(n, "val"))
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        let mut cursor = before;
        for tc in crate::xml_util::structural_children(tr).filter(|n| is_w(*n, "tc")) {
            let tc_pr = child_w(tc, "tcPr");
            let span = tc_pr
                .and_then(|p| child_w(p, "gridSpan"))
                .and_then(|n| attr_w(n, "val"))
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(1)
                .max(1);
            if span == 1
                && let Some(tcw) = tc_pr.and_then(|p| child_w(p, "tcW"))
                && matches!(attr_w(tcw, "type"), None | Some("dxa"))
                && let Some(w) = attr_w(tcw, "w").and_then(|v| v.parse::<i64>().ok())
                && w > 0
            {
                col_tc_widths.entry(cursor).or_insert(w);
            }
            cursor = cursor.saturating_add(span);
        }
        max_cols = max_cols.max(cursor.saturating_add(after));
    }
    if max_cols <= cur_cols.len() {
        return None;
    }
    // Leave existing `<w:tblGridChange>` intact when it already supplies `max_cols`.
    let prev_matches = child_w(tbl_grid, "tblGridChange")
        .and_then(|chg| child_w(chg, "tblGrid"))
        .is_some_and(|g| g.children().filter(|c| is_w(*c, "gridCol")).count() == max_cols);
    if prev_matches {
        return None;
    }
    let avg = {
        let non_zero: Vec<i64> = cur_cols
            .iter()
            .copied()
            .chain(col_tc_widths.values().copied())
            .filter(|&w| w > 0)
            .collect();
        if non_zero.is_empty() {
            1440
        } else {
            non_zero.iter().sum::<i64>() / non_zero.len() as i64
        }
    };
    let mut out = format!(r#"<dcw:tblGrid xmlns:dcw="{W_NS}">"#);
    for col in 0..max_cols {
        let w = col_tc_widths
            .get(&col)
            .copied()
            .or_else(|| cur_cols.get(col).copied().filter(|&v| v > 0))
            .unwrap_or(avg);
        let _ = write!(out, r#"<dcw:gridCol dcw:w="{w}"/>"#);
    }
    out.push_str("</dcw:tblGrid>");
    Some(out)
}

struct Story<'a, 'b> {
    xml: &'a str,
    mode: RevisionsMode,
    in_body: bool,
    annotations: &'b mut Annotations,
    active: Vec<String>,
    references: HashSet<String>,
    in_p_ends: HashSet<String>,
    unplaced: HashSet<String>,
    paired_starts: HashSet<NodeId>,
    hidden_field_markers: HashSet<NodeId>,
    move_authors: HashMap<NodeId, &'a str>,
    edits: Edits,
}

impl<'a> Story<'a, '_> {
    fn revision(&self, node: Node<'a, '_>) -> Option<Revision<'a>> {
        let mut revision = Revision::of(node)?;
        if revision.author.trim().is_empty()
            && let Some(&author) = self.move_authors.get(&node.id())
        {
            revision.author = author;
        }
        Some(revision)
    }

    fn visit(
        &mut self,
        node: Node<'a, '_>,
        inherited: Option<Revision<'a>>,
        parent: Option<Node>,
    ) {
        let kind = node.tag_name().name();
        if node.tag_name().namespace() == Some(W_NS)
            && matches!(
                kind,
                "rPr" | "pPr" | "sectPr" | "trPr" | "tcPr" | "tblPr" | "tblPrEx" | "tblGrid"
            )
        {
            // Numbering (direct or style-linked) inherits paragraph-mark formatting.
            // Keep the revision local to that mark so ordinary runs retain their own properties.
            let mut ppr_mark_decorated = false;
            if self.mode == RevisionsMode::Markup && kind == "pPr" {
                let has_list_or_style = child_w(node, "numPr")
                    .is_some_and(|num| child_w(num, "numId").and_then(|id| attr_w(id, "val")) != Some("0"))
                    || child_w(node, "pStyle").is_some();
                if has_list_or_style {
                    let mark_rev = child_w(node, "rPr")
                        .and_then(|mark| mark.children().find_map(|change| self.revision(change)))
                        .or_else(|| {
                            child_w(node, "numPr")
                                .and_then(|num| num.children().find_map(|c| self.revision(c)))
                        })
                        .or(inherited);
                    if let Some(rev) = mark_rev {
                        let color = self.annotations.palette.color_for(rev.author).accent;
                        decorate(self.xml, node, Some((rev, color)), None, false, self.mode, &mut self.edits);
                        ppr_mark_decorated = true;
                    }
                }
            }
            if self.mode == RevisionsMode::Reject
                && let Some(restored) = match kind {
                    "pPr" => child_w(node, "pPrChange").and_then(|c| child_w(c, kind)),
                    "sectPr" => child_w(node, "sectPrChange").and_then(|c| child_w(c, kind)),
                    _ => table_changes::previous_properties(node),
                }
            {
                let mut replacement = self.xml[restored.range()].to_owned();
                let ns = added_namespaces(self.xml, restored, node.parent_element());
                if !ns.is_empty() {
                    let name_end = replacement
                        .find([' ', '\t', '\n', '\r', '/', '>'])
                        .unwrap_or(replacement.len());
                    replacement.insert_str(name_end, &ns);
                }
                self.edits.push((node.range(), replacement));
            } else if matches!(self.mode, RevisionsMode::Markup | RevisionsMode::Accept) {
                // Strip historical *Change snapshots in Markup/Accept so downstream
                // descendant queries never read stale sectPr/framePr/properties.
                // Preserve tblGridChange (used by table layout for deleted columns) and cellMerge.
                match kind {
                    "pPr" => {
                        if let Some(chg) = child_w(node, "pPrChange") {
                            self.edits.push((chg.range(), String::new()));
                        }
                        if !ppr_mark_decorated
                            && let Some(rpr) = child_w(node, "rPr")
                            && let Some(chg) = child_w(rpr, "rPrChange")
                        {
                            self.edits.push((chg.range(), String::new()));
                        }
                        if let Some(sect) = child_w(node, "sectPr")
                            && let Some(chg) = child_w(sect, "sectPrChange")
                        {
                            self.edits.push((chg.range(), String::new()));
                        }
                        if let Some(num) = child_w(node, "numPr")
                            && let Some(chg) = child_w(num, "numberingChange")
                        {
                            self.edits.push((chg.range(), String::new()));
                        }
                    }
                    "sectPr" => {
                        if let Some(chg) = child_w(node, "sectPrChange") {
                            self.edits.push((chg.range(), String::new()));
                        }
                    }
                    "trPr" => {
                        if let Some(chg) = child_w(node, "trPrChange") {
                            self.edits.push((chg.range(), String::new()));
                        }
                    }
                    "tcPr" => {
                        if let Some(chg) = child_w(node, "tcPrChange") {
                            self.edits.push((chg.range(), String::new()));
                        }
                    }
                    "tblPr" => {
                        if let Some(chg) = child_w(node, "tblPrChange") {
                            self.edits.push((chg.range(), String::new()));
                        }
                    }
                    "tblPrEx" => {
                        if let Some(chg) = child_w(node, "tblPrExChange") {
                            self.edits.push((chg.range(), String::new()));
                        }
                    }
                    "tblGrid" if self.mode == RevisionsMode::Markup => {
                        if let Some(expanded) = synthesize_markup_tbl_grid(node) {
                            self.edits.push((node.range(), expanded));
                        }
                    }
                    _ => {}
                }
            }
            return;
        }
        let wrapper = self.revision(node);
        let row = row_revision(node);
        let cell = cell_revision(node);
        // Select the structural version before rendering paragraphs and fields.
        let structural = wrapper.or(row).or(cell);
        if structural.is_some_and(|r| r.hidden(self.mode)) {
            self.edits.push((node.range(), String::new()));
            return;
        }
        // In All Markup, `<w:trPr><w:ins/>`/`<w:del/>` marks the row boundary
        // (left change bar) without overriding unrevised inline text runs inside cells.
        let inline_rev = if self.mode == RevisionsMode::Markup {
            wrapper.or(cell)
        } else {
            structural
        };
        let revision = if inherited.is_some_and(|r| r.is_removed()) {
            inherited
        } else {
            inline_rev.or(inherited)
        };
        let removed_field = self.mode == RevisionsMode::Markup
            && revision.is_some_and(Revision::is_removed);
        if wrapper.is_some() || (removed_field && is_w(node, "fldSimple")) {
            let range = node.range();
            let end = opening_end(self.xml, range.start);
            self.edits.push((range.start..end, String::new()));
            if self.xml.as_bytes()[end - 2] != b'/' {
                self.edits
                    .push((close_at(self.xml, node)..range.end, String::new()));
                for child in node.children().filter(|n| n.is_element()) {
                    self.visit(child, revision, parent);
                }
            }
            return;
        }
        let mut run_has_rev_attr = false;
        if node.tag_name().namespace() == Some(W_NS) {
            if kind == "r" && self.mode == RevisionsMode::Markup {
                run_has_rev_attr = revision.is_some()
                    || child_w(node, "rPr")
                        .and_then(|r| child_w(r, "rPrChange"))
                        .is_some();
            }
            if self.hidden_field_markers.contains(&node.id())
                || (removed_field && matches!(kind, "instrText" | "delInstrText"))
                // All Markup lays out deleted breaks in place so pagination matches
                // inline deletions. A moved range never executes the same break twice.
                || (removed_field && kind == "br"
                    && matches!(revision.map(|r| r.kind), Some(RevisionKind::MoveFrom))
                    && matches!(attr_w(node, "type"), Some("page" | "column")))
            {
                self.edits.push((node.range(), String::new()));
                return;
            }
            if self.annotations.mode != CommentsMode::Hide
                && matches!(
                    kind,
                    "commentRangeStart" | "commentRangeEnd" | "commentReference"
                )
            {
                let mut replacement = String::new();
                if let Some(id) =
                    attr_w(node, "id").filter(|id| self.annotations.threads.roots.contains_key(*id))
                {
                    if self.annotations.mode == CommentsMode::Margin
                        && self.mode == RevisionsMode::Markup
                        && (!in_selected_alternate_content(node)
                            || self.unplaced.contains(&self.annotations.threads.roots[id]))
                    {
                        self.edits.push((node.range(), String::new()));
                        return;
                    }
                    let in_p = node.ancestors().skip(1).any(|a| is_w(a, "p"));
                    let margin = self.annotations.mode == CommentsMode::Margin;
                    let has_ref = self.references.contains(id);
                    if kind == "commentRangeStart" {
                        let point = margin && !self.paired_starts.contains(&node.id());
                        if !point && !self.active.iter().any(|x| x == id) {
                            self.active.push(id.to_owned());
                        }
                        if margin && in_p && point && has_ref {
                            replacement.push_str(&self.annotations.anchor(
                                node,
                                id,
                                self.in_body,
                            ));
                        }
                    }
                    if kind == "commentRangeEnd" {
                        self.active.retain(|x| x != id);
                    }
                    // In Word's print margin, commentRangeStart/End without a
                    // matching commentReference do not open a balloon card.
                    let at_range_end = in_p && kind == "commentRangeEnd"
                        && ((margin && has_ref) || (!margin && !has_ref));
                    let at_reference = in_p && kind == "commentReference"
                        && (!margin || !self.in_p_ends.contains(id));
                    if at_range_end || at_reference
                    {
                        replacement.push_str(&self.annotations.anchor(node, id, self.in_body));
                    }
                }
                self.edits.push((node.range(), replacement));
                return;
            }
            if (revision.is_some_and(|r| r.is_removed()) && matches!(kind, "delText" | "delInstrText"))
                || (self.mode == RevisionsMode::Markup && kind == "delText")
            {
                let tag = if kind == "delText" {
                    "dcw:t"
                } else {
                    "dcw:instrText"
                };
                let text = escape_xml(node.text().unwrap_or(""));
                self.edits.push((
                    node.range(),
                    format!(r#"<{tag} xmlns:dcw="{W_NS}" xml:space="preserve">{text}</{tag}>"#),
                ));
                return;
            }
            if kind == "r" && node.first_element_child().is_some() && in_selected_alternate_content(node) {
                let marked = revision
                    .filter(|_| self.mode == RevisionsMode::Markup)
                    .map(|rev| {
                        let color = self.annotations.palette.color_for(rev.author).accent;
                        (rev, color)
                    });
                let has_text = node.children().any(|n| {
                    n.tag_name().namespace() == Some(W_NS)
                        && matches!(
                            n.tag_name().name(),
                            "t" | "delText"
                                | "sym"
                                | "noBreakHyphen"
                                | "softHyphen"
                                | "tab"
                                | "ptab"
                                | "br"
                                | "cr"
                                | "footnoteReference"
                                | "endnoteReference"
                        )
                });
                let is_anchor_only_run = self.annotations.mode == CommentsMode::Margin
                    && !has_text
                    && node.children().any(|n| is_w(n, "commentReference"));
                let highlight_color = if !self.active.is_empty() && has_text {
                    match self.annotations.mode {
                        CommentsMode::Inline => Some("FFF1BA"),
                        CommentsMode::Margin => self.annotations.active_margin_highlight(&self.active),
                        CommentsMode::Hide | CommentsMode::Endnotes => None,
                    }
                } else {
                    None
                };
                decorate(
                    self.xml,
                    node,
                    marked,
                    highlight_color,
                    is_anchor_only_run,
                    self.mode,
                    &mut self.edits,
                );
            }
        } else if node.tag_name().namespace() == Some(M_NS)
            && kind == "ctrlPr"
            && self.mode == RevisionsMode::Markup
            && node.first_element_child().is_some()
        {
            let ctrl_rev = child_w(node, "rPr")
                .and_then(|rpr| rpr.children().find_map(|c| self.revision(c)))
                .or_else(|| node.children().find_map(|c| self.revision(c)))
                .or(revision);
            if let Some(rev) = ctrl_rev {
                let color = self.annotations.palette.color_for(rev.author).accent;
                decorate(
                    self.xml,
                    node,
                    Some((rev, color)),
                    None,
                    false,
                    self.mode,
                    &mut self.edits,
                );
                return;
            }
        } else if node.tag_name().namespace() == Some(M_NS)
            && kind == "r"
            && self.mode == RevisionsMode::Markup
            && node.first_element_child().is_some()
        {
            // ECMA-376 §22.1.2.87: math runs may inherit an enclosing <w:ins>/<w:del>
            // or carry a direct child <w:ins>/<w:del> around their <w:rPr>/<m:t>.
            // Propagate revision color and decoration into <w:rPr> so OMML renders markup.
            let rev_child = node.children().find_map(|c| {
                self.revision(c)
                    .filter(|r| !r.hidden(self.mode))
                    .map(|r| (c, r))
            });
            let eff_rev = revision.or_else(|| {
                let (rc, r) = rev_child?;
                let has_other_text = node.children().any(|c| {
                    c != rc
                        && c.tag_name().namespace() == Some(M_NS)
                        && c.tag_name().name() == "t"
                        && c.text().is_some_and(|t| !t.is_empty())
                });
                (!has_other_text).then_some(r)
            });
            let highlight_color = if !self.active.is_empty() {
                match self.annotations.mode {
                    CommentsMode::Inline => Some("FFF1BA"),
                    CommentsMode::Margin => self.annotations.active_margin_highlight(&self.active),
                    CommentsMode::Hide | CommentsMode::Endnotes => None,
                }
            } else {
                None
            };
            if eff_rev.is_some()
                || child_w(node, "rPr")
                    .and_then(|r| child_w(r, "rPrChange"))
                    .is_some()
            {
                run_has_rev_attr = true;
            }
            if eff_rev.is_some() || highlight_color.is_some() {
                let marked = eff_rev.map(|rev| {
                    let color = self.annotations.palette.color_for(rev.author).accent;
                    (rev, color)
                });
                let target = if child_w(node, "rPr").is_some() {
                    node
                } else if let Some((rc, _)) = rev_child
                    && child_w(rc, "rPr").is_some()
                {
                    rc
                } else {
                    node
                };
                decorate(
                    self.xml,
                    target,
                    marked,
                    highlight_color,
                    false,
                    self.mode,
                    &mut self.edits,
                );
            }
        }
        let mut extra_attrs = if node.parent_element() != parent {
            added_namespaces(self.xml, node, parent)
        } else {
            String::new()
        };
        if self.mode == RevisionsMode::Markup {
            let p_chg = is_w(node, "p") && paragraph_has_revision(node, revision);
            let tr_chg = is_w(node, "tr") && row_has_revision(node, revision);
            if p_chg || tr_chg || run_has_rev_attr {
                if node.lookup_namespace_uri(Some("dcr")) != Some(margin::REVIEW_NS) {
                    let _ = write!(extra_attrs, r#" xmlns:dcr="{}""#, margin::REVIEW_NS);
                }
                if p_chg || tr_chg {
                    extra_attrs.push_str(r#" dcr:changed="1""#);
                }
                if p_chg && paragraph_has_para_level_revision(node, revision) {
                    extra_attrs.push_str(r#" dcr:pchanged="1""#);
                }
                if tr_chg {
                    extra_attrs.push_str(r#" dcr:trchanged="1""#);
                }
                let mark = if p_chg {
                    child_w(node, "pPr")
                        .and_then(|pr| child_w(pr, "rPr"))
                        .and_then(|pr| pr.children().find_map(|c| self.revision(c)))
                        .or(revision)
                } else if tr_chg {
                    row.or(revision)
                } else {
                    None
                };
                if let Some(edit) = mark {
                    let kind = if edit.is_removed() { "del" } else { "ins" };
                    let _ = write!(extra_attrs, r#" dcr:listEdit="{kind}""#);
                }
                if run_has_rev_attr {
                    extra_attrs.push_str(r#" dcr:rchanged="1""#);
                    if removed_field {
                        extra_attrs.push_str(r#" dcr:removed="1""#);
                    }
                }
            }
        }
        if !extra_attrs.is_empty() {
            let end = opening_end(self.xml, node.range().start);
            let at = end
                - if self.xml.as_bytes()[end - 2] == b'/' {
                    2
                } else {
                    1
                };
            self.edits.push((at..at, extra_attrs));
        }
        if self.annotations.margin.show_formatting && self.in_body && is_w(node, "p")
            && in_selected_alternate_content(node)
        {
            let table_labels = self.annotations.mode == CommentsMode::Margin;
            for group in collect_paragraph_format_changes(node, table_labels) {
                let color = self.annotations.palette.color_for(group.author);
                let number = self.annotations.margin.add_format_change(
                    group.author, group.date, &group.descriptions.join(", "), color,
                );
                self.edits.push((group.anchor..group.anchor, margin::xml_anchor(number, false)));
            }
        }
        // Each note and text box is its own story. Its range boundaries cannot
        // extend into another note or affect the paragraph that holds the box.
        let containing_ranges = (self.annotations.mode != CommentsMode::Hide
            && (is_w(node, "footnote") || is_w(node, "endnote") || is_w(node, "txbxContent")))
            .then(|| std::mem::take(&mut self.active));
        for child in node.children().filter(|n| n.is_element()) {
            self.visit(child, revision, Some(node));
        }
        if let Some(ranges) = containing_ranges {
            self.active = ranges;
        }
    }
}

fn revision_visible(n: Node, revisions: RevisionsMode) -> bool {
    n.ancestors().all(|a| {
        !Revision::of(a)
            .or_else(|| row_revision(a))
            .or_else(|| cell_revision(a))
            .is_some_and(|r| r.hidden(revisions))
    })
}

fn is_visible_in_p(n: Node, revisions: RevisionsMode) -> bool {
    n.ancestors().skip(1).any(|a| is_w(a, "p")) && revision_visible(n, revisions)
}

/// An unmatched start is a point anchor (ISO 29500, 17.13.4.4). Match
/// visible endpoints within each story, including ends outside paragraphs.
fn paired_margin_starts(root: Node, revisions: RevisionsMode) -> HashSet<NodeId> {
    let mut pending = HashMap::new();
    let mut paired = HashSet::new();
    for marker in root.descendants().filter(|n| {
        is_w(*n, "commentRangeStart") || is_w(*n, "commentRangeEnd")
    }) {
        let Some(id) = attr_w(marker, "id") else { continue };
        if !revision_visible(marker, revisions) || !in_selected_alternate_content(marker) {
            continue;
        }
        let story = marker.ancestors().find(|n| {
            is_w(*n, "footnote") || is_w(*n, "endnote") || is_w(*n, "txbxContent")
        });
        let key = (story.unwrap_or(root).id(), id);
        if is_w(marker, "commentRangeStart") {
            pending.insert(key, marker.id());
        } else if let Some(start) = pending.remove(&key) {
            paired.insert(start);
        }
    }
    paired
}

/// A range ending between blocks or at the start of another paragraph has
/// no line to carry its balloon in All Markup. A later reference (including
/// a reply) must not reopen the pane. Bare references and same-paragraph
/// point ranges still have a location.
fn unplaced_threads(
    root: Node,
    threads: &CommentThreads,
    references: &HashSet<String>,
) -> HashSet<String> {
    let mut result = HashSet::new();
    let mut range_starts: HashMap<&str, usize> = HashMap::new();
    let mut tbl_change_offsets: Vec<usize> = Vec::new();
    for node in root.descendants().filter(Node::is_element) {
        if node.tag_name().namespace() != Some(W_NS) || !in_selected_alternate_content(node) {
            continue;
        }
        match node.tag_name().name() {
            "commentRangeStart" => {
                if let Some(id) = attr_w(node, "id") {
                    range_starts.entry(id).or_insert(node.range().end);
                }
            }
            "tblPrChange" | "trPrChange" | "tcPrChange" | "tblGridChange"
                | "cellMerge" | "cellIns" | "cellDel" =>
            {
                tbl_change_offsets.push(node.range().start);
            }
            _ => {}
        }
    }
    for end in root.descendants().filter(|n| is_w(*n, "commentRangeEnd")) {
        let Some(id) = attr_w(end, "id") else { continue };
        let Some(thread) = threads.roots.get(id) else { continue };
        // Preserve range-only markup from producers that omit the reference.
        if thread != id || !references.contains(id) || !in_selected_alternate_content(end) {
            continue;
        }
        // Comments spanning tracked structural table changes (such as deleted
        // columns or resized table grids) remain anchored in Word's All Markup
        // margin even when the range end falls at a block or paragraph boundary.
        if let Some(&start_end) = range_starts.get(id) {
            let end_start = end.range().start;
            if start_end <= end_start {
                let idx = tbl_change_offsets.partition_point(|&pos| pos < start_end);
                if tbl_change_offsets.get(idx).is_some_and(|&pos| pos <= end_start) {
                    continue;
                }
            }
        }
        let para = end.ancestors()
            .take_while(|a| !is_w(*a, "tc") && !is_w(*a, "txbxContent"))
            .find(|a| is_w(*a, "p"));
        let placed = para.is_some_and(|p| {
            p.descendants().take_while(|n| *n != end).any(|n| {
                if n.tag_name().namespace() == Some(M_NS)
                    && matches!(n.tag_name().name(), "oMath" | "oMathPara")
                {
                    return in_selected_alternate_content(n);
                }
                if n.tag_name().namespace() != Some(W_NS) {
                    return false;
                }
                let content = match n.tag_name().name() {
                    "t" | "delText" => n.text().is_some_and(|text| !text.is_empty()),
                    "commentRangeStart" => attr_w(n, "id") == Some(id),
                    "drawing" | "pict" | "object" | "sym" | "tab" | "commentReference"
                        | "noBreakHyphen" | "softHyphen" | "br" | "cr" => true,
                    _ => false,
                };
                content && in_selected_alternate_content(n)
            })
        });
        if !placed {
            result.insert(thread.clone());
        }
    }
    result
}

#[allow(dead_code)]
fn has_visible_margin_comments(
    parts: &HashMap<String, Vec<u8>>,
    names: &[String],
    threads: &CommentThreads,
    revisions: RevisionsMode,
) -> bool {
    if threads.roots.is_empty() {
        return false;
    }
    for name in names {
        let Some(doc) = parts.get(name).and_then(|b| parse(b)) else {
            continue;
        };
        let found = doc.root_element().descendants().any(|n| {
            n.tag_name().namespace() == Some(W_NS)
                && matches!(
                    n.tag_name().name(),
                    "commentReference" | "commentRangeEnd" | "commentRangeStart"
                )
                && is_visible_in_p(n, revisions)
                && attr_w(n, "id").is_some_and(|id| threads.roots.contains_key(id))
        });
        if found {
            return true;
        }
    }
    false
}

pub(crate) fn prepare_parts(
    parts: &mut HashMap<String, Vec<u8>>,
    revisions: RevisionsMode,
    comments: CommentsMode,
) -> MarginComments {
    // Normalize once so both display modes share the same revision semantics.
    let show_formatting = revisions == RevisionsMode::MarkupWithFormatting;
    let revisions = if show_formatting { RevisionsMode::Markup } else { revisions };
    let only_rows = revisions == RevisionsMode::Accept && comments == CommentsMode::Hide;
    let mut annotations = Annotations {
        threads: crate::styles::document_rel_part(parts, "/comments", "word/comments.xml")
            .filter(|_| comments != CommentsMode::Hide)
            .map_or_else(CommentThreads::default, |bytes| {
                CommentThreads::load(
                    bytes,
                    crate::styles::document_rel_part(
                        parts,
                        "/commentsExtended",
                        "word/commentsExtended.xml",
                    ),
                )
            }),
        palette: AuthorPalette::default(),
        margin: MarginComments::default(),
        mode: comments,
        ids: Vec::new(),
        numbers: HashMap::new(),
        footnotes: String::new(),
        used_notes: parts
            .get(FOOTNOTES)
            .and_then(|b| parse(b))
            .map_or_else(HashSet::new, |d| {
                d.root_element()
                    .children()
                    .filter(|n| is_w(*n, "footnote"))
                    .filter_map(|n| attr_w(n, "id")?.parse().ok())
                    .collect()
            }),
        next_note: 1,
    };
    let mut names_set: HashSet<String> = parts
        .keys()
        .filter(|p| {
            p.ends_with(".xml")
                && (matches!(p.as_str(), MAIN | FOOTNOTES | "word/endnotes.xml")
                    || p.starts_with("word/header")
                    || p.starts_with("word/footer"))
        })
        .cloned()
        .collect();
    if let Some(rels_doc) = parts.get("word/_rels/document.xml.rels").and_then(|b| parse(b)) {
        for rel in rels_doc
            .root_element()
            .children()
            .filter(|n| n.tag_name().name() == "Relationship")
        {
            let rtype = rel.attribute("Type").unwrap_or("");
            if rtype.ends_with("/header")
                || rtype.ends_with("/footer")
                || rtype.ends_with("/footnotes")
                || rtype.ends_with("/endnotes")
            {
                let Some(target) = rel.attribute("Target") else {
                    continue;
                };
                let normalized = target.replace('\\', "/");
                let path = if let Some(abs) = normalized.strip_prefix('/') {
                    abs.to_owned()
                } else if normalized.starts_with("word/") {
                    normalized
                } else {
                    format!("word/{normalized}")
                };
                if parts.contains_key(&path) {
                    names_set.insert(path);
                }
            }
        }
    }
    let mut names: Vec<_> = names_set.into_iter().collect();
    names.sort_by(|a, b| (a != MAIN, a).cmp(&(b != MAIN, b)));
    annotations.margin.show_formatting = show_formatting;
    for name in names {
        let Some(doc) = parse(&parts[&name]) else {
            continue;
        };
        let root = doc.root_element();
        if only_rows {
            let edits = accept_rows(root);
            if !edits.is_empty() || doc.input_text().contains("cellMerge") {
                let xml = apply_edits(doc.input_text(), edits);
                parts.insert(name, table_changes::normalize_merges(xml, revisions).into_bytes());
            }
            continue;
        }
        let print_markup = revisions == RevisionsMode::Markup && comments == CommentsMode::Margin;
        let references: HashSet<String> = root
            .descendants()
            .filter(|n| is_w(*n, "commentReference") && is_visible_in_p(*n, revisions))
            .filter(|n| !print_markup || in_selected_alternate_content(*n))
            .filter_map(|n| attr_w(n, "id").map(str::to_owned))
            .collect();
        let in_p_ends = root
            .descendants()
            .filter(|n| is_w(*n, "commentRangeEnd") && is_visible_in_p(*n, revisions))
            .filter(|n| !print_markup || in_selected_alternate_content(*n))
            .filter_map(|n| attr_w(n, "id").map(str::to_owned))
            .collect();
        let xml = doc.input_text();
        if revisions == RevisionsMode::Markup {
            for n in root.descendants().filter(Node::is_element) {
                if n.tag_name().namespace() == Some(W_NS)
                    && in_selected_alternate_content(n)
                {
                    let tname = n.tag_name().name();
                    if matches!(
                        tname,
                        "ins" | "del" | "moveFrom" | "moveTo"
                            | "moveFromRangeStart" | "moveToRangeStart"
                            | "rPrChange" | "pPrChange" | "sectPrChange"
                            | "tblPrChange" | "tblGridChange" | "trPrChange"
                            | "tcPrChange" | "tblPrExChange" | "numberingChange"
                            | "cellIns" | "cellDel" | "cellMerge"
                    ) {
                        if let Some(author) = attr_w(n, "author").filter(|a| !a.trim().is_empty()) {
                            annotations.palette.color_for(author);
                        }
                    } else if matches!(tname, "commentRangeStart" | "commentRangeEnd" | "commentReference")
                        && comments != CommentsMode::Hide
                        && let Some(cid) = attr_w(n, "id")
                        && let Some(root_id) = annotations.threads.roots.get(cid).cloned()
                        && let Some(entries) = annotations.threads.bodies.get(&root_id)
                    {
                        for (c, _) in entries {
                            if !c.author.trim().is_empty() {
                                annotations.palette.color_for(&c.author);
                            }
                        }
                    }
                }
            }
        }
        let hidden_field_markers = if revisions == RevisionsMode::Markup {
            markup_field_markers(root)
        } else {
            HashSet::new()
        };
        let mut story = Story {
            unplaced: if print_markup && !references.is_empty() {
                unplaced_threads(root, &annotations.threads, &references)
            } else {
                HashSet::new()
            },
            xml,
            mode: revisions,
            in_body: name == MAIN,
            annotations: &mut annotations,
            active: Vec::new(),
            references,
            in_p_ends,
            paired_starts: if comments == CommentsMode::Margin && xml.contains("commentRangeStart") {
                paired_margin_starts(root, revisions)
            } else {
                HashSet::new()
            },
            hidden_field_markers,
            move_authors: if revisions == RevisionsMode::Markup && xml.contains("move") {
                moves::authors(root)
            } else {
                HashMap::new()
            },
            edits: Vec::new(),
        };
        story.visit(root, None, None);
        if !story.edits.is_empty() || xml.contains("cellMerge") {
            let xml = apply_edits(xml, story.edits);
            parts.insert(name, table_changes::normalize_merges(xml, revisions).into_bytes());
        }
    }
    if revisions != RevisionsMode::Markup {
        let default_spacing = doc_default_ppr_spacing(parts.get("word/styles.xml").map(Vec::as_slice));
        for (name, bytes) in parts.iter_mut() {
            let is_story = name.ends_with(".xml") && (matches!(name.as_str(), MAIN | FOOTNOTES | "word/endnotes.xml")
                || name.starts_with("word/header") || name.starts_with("word/footer"));
            if is_story && let Ok(xml) = std::str::from_utf8(bytes)
                && (xml.contains(":del") || xml.contains(":ins") || xml.contains(":move")
                    || xml.contains("<del") || xml.contains("<ins") || xml.contains("<move"))
            {
                let merged = merge_paragraph_marks(xml.to_owned(), revisions);
                let restored = restore_deleted_cell_mark_defaults(
                    merged,
                    revisions,
                    default_spacing.as_deref(),
                );
                *bytes = restored.into_bytes();
            }
        }
    }
    if !annotations.footnotes.is_empty() {
        let notes = &annotations.footnotes;
        let text = parts.get(FOOTNOTES).and_then(|b| parse(b)).map_or_else(
            || format!(r#"<dcw:footnotes xmlns:dcw="{W_NS}">{notes}</dcw:footnotes>"#),
            |d| append_children(d.input_text(), d.root_element(), notes),
        );
        parts.insert(FOOTNOTES.to_owned(), text.into_bytes());
    }
    if comments == CommentsMode::Endnotes && !annotations.ids.is_empty() {
        if let Some(doc) = parts.get(MAIN).and_then(|b| parse(b)) {
            if let Some(body) = child_w(doc.root_element(), "body") {
                let mut content = paragraph(
                    "Комментарии / Comments",
                    r#"<dcw:b/><dcw:sz dcw:val="26"/>"#,
                );
                for (i, id) in annotations.ids.iter().enumerate() {
                    content.push_str(&thread_body(
                        &annotations.threads.bodies[id],
                        &format!("[{}]", i + 1),
                    ));
                }
                let xml = doc.input_text();
                let story = if let Some(section) = child_w(body, "sectPr") {
                    let at = section.range().start;
                    apply_edits(xml, vec![(at..at, content)])
                } else {
                    append_children(xml, body, &content)
                };
                parts.insert(MAIN.to_owned(), story.into_bytes());
            }
        }
    }
    if annotations.margin.has_comment_cards() {
        annotations.margin.read_balloon_style(parts);
    }
    annotations.margin
}

#[cfg(test)]
mod direct_tests {
    use super::*;

    fn run_prepare(
        body: &str,
        extra_parts: &[(&str, &str)],
        revisions: RevisionsMode,
        comments: CommentsMode,
    ) -> (HashMap<String, Vec<u8>>, MarginComments) {
        let doc = format!(
            r#"<w:document xmlns:w="{W_NS}" xmlns:m="{M_NS}"><w:body>{body}</w:body></w:document>"#
        );
        let mut parts: HashMap<String, Vec<u8>> = HashMap::from([(MAIN.to_owned(), doc.into_bytes())]);
        for (name, xml) in extra_parts {
            parts.insert((*name).to_owned(), xml.as_bytes().to_vec());
        }
        let margin = prepare_parts(&mut parts, revisions, comments);
        (parts, margin)
    }

    #[test]
    fn author_palette_matches_case_insensitively() {
        let mut palette = AuthorPalette::default();
        let first = palette.color_for("Ada Zhang");
        let second = palette.color_for("  ada zhang  ");
        let third = palette.color_for("ADA ZHANG");
        let other = palette.color_for("Bob Lee");
        assert_eq!(first, second);
        assert_eq!(first, third);
        assert_ne!(first, other);
    }

    #[test]
    fn parse_comments_skips_deleted_vanished_fallback_and_trims_initials() {
        let mc = "http://schemas.openxmlformats.org/markup-compatibility/2006";
        let wps = "http://schemas.microsoft.com/office/word/2010/wordprocessingShape";
        let xml = format!(
            r#"<w:comments xmlns:w="{W_NS}" xmlns:mc="{mc}" xmlns:wps="{wps}">
              <w:comment w:id="1" w:author="Ada Zhang" w:initials="  AZ  ">
                <w:p>
                  <w:r><w:t>Keep </w:t></w:r>
                  <w:del w:id="2" w:author="Ada"><w:r><w:delText>DropDel</w:delText></w:r></w:del>
                  <w:r><w:rPr><w:vanish/></w:rPr><w:t>DropVanish</w:t></w:r>
                  <w:r><w:noBreakHyphen/><w:t>end</w:t></w:r>
                  <mc:AlternateContent>
                    <mc:Choice Requires="wps"><w:r><w:t> Choice</w:t></w:r></mc:Choice>
                    <mc:Fallback><w:r><w:t> Fallback</w:t></w:r></mc:Fallback>
                  </mc:AlternateContent>
                </w:p>
              </w:comment>
            </w:comments>"#
        );
        let parsed = parse_comments(xml.as_bytes());
        let c = &parsed["1"];
        assert_eq!(c.initials, "AZ");
        let joined = c.paragraphs.join("\n");
        assert!(joined.contains("Keep "));
        assert!(joined.contains("\u{2011}end"));
        assert!(joined.contains(" Choice"));
        assert!(!joined.contains("DropDel"));
        assert!(!joined.contains("DropVanish"));
        assert!(!joined.contains("Fallback"));
    }

    #[test]
    fn markup_field_markers_hides_orphaned_separate_and_end_of_deleted_field() {
        let xml = format!(
            r#"<w:document xmlns:w="{W_NS}"><w:body><w:p>
              <w:del w:id="1" w:author="Ada"><w:r><w:fldChar w:fldCharType="begin"/></w:r></w:del>
              <w:r><w:fldChar w:fldCharType="separate"/></w:r>
              <w:r><w:t>Visible result</w:t></w:r>
              <w:r><w:fldChar w:fldCharType="end"/></w:r>
            </w:p></w:body></w:document>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let hidden = markup_field_markers(doc.root_element());
        let fld_chars: Vec<_> = doc
            .descendants()
            .filter(|n| is_w(*n, "fldChar"))
            .collect();
        assert_eq!(fld_chars.len(), 3);
        for fc in fld_chars {
            assert!(
                hidden.contains(&fc.id()),
                "deleted field begin must also hide orphaned separate/end markers"
            );
        }
    }

    #[test]
    fn markup_decorates_omml_ctrl_pr_and_skips_self_closing_ctrl_pr() {
        let body = r#"<w:p><m:oMath>
            <m:f>
              <m:fPr><m:ctrlPr><w:rPr><w:ins w:id="1" w:author="Ada"/></w:rPr></m:ctrlPr></m:fPr>
              <m:num><m:r><m:t>a</m:t></m:r></m:num>
              <m:den><m:r><m:t>b</m:t></m:r></m:den>
            </m:f>
            <m:sup><m:supPr><m:ctrlPr/></m:supPr><m:e><m:r><m:t>x</m:t></m:r></m:e></m:sup>
        </m:oMath></w:p>"#;
        let (parts, _) = run_prepare(body, &[], RevisionsMode::Markup, CommentsMode::Hide);
        let out = std::str::from_utf8(&parts[MAIN]).unwrap();
        let doc = Document::parse(out).unwrap();
        let ctrls: Vec<_> = doc
            .descendants()
            .filter(|n| n.tag_name().namespace() == Some(M_NS) && n.tag_name().name() == "ctrlPr")
            .collect();
        assert_eq!(ctrls.len(), 2);
        let rpr0 = child_w(ctrls[0], "rPr").expect("decorated ctrlPr must keep rPr");
        assert!(child_w(rpr0, "color").is_some());
        assert!(child_w(rpr0, "u").is_some());
        assert!(child_w(ctrls[1], "rPr").is_none(), "self-closing ctrlPr must stay untouched");
    }

    #[test]
    fn markup_synthesizes_tbl_grid_for_cell_del_without_matching_grid_change() {
        let body = r#"<w:tbl>
            <w:tblGrid><w:gridCol w:w="2400"/><w:gridCol w:w="2400"/></w:tblGrid>
            <w:tr>
              <w:tc><w:tcPr><w:tcW w:w="2400" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>
              <w:tc><w:tcPr><w:tcW w:w="1800" w:type="dxa"/><w:cellDel w:id="1" w:author="Ada"/></w:tcPr><w:p><w:r><w:delText>B</w:delText></w:r></w:p></w:tc>
              <w:tc><w:tcPr><w:tcW w:w="2400" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>C</w:t></w:r></w:p></w:tc>
            </w:tr>
        </w:tbl>"#;
        let (parts, _) = run_prepare(body, &[], RevisionsMode::Markup, CommentsMode::Hide);
        let out = std::str::from_utf8(&parts[MAIN]).unwrap();
        let doc = Document::parse(out).unwrap();
        let grid = doc.descendants().find(|n| is_w(*n, "tblGrid")).unwrap();
        let widths: Vec<_> = grid
            .children()
            .filter(|c| is_w(*c, "gridCol"))
            .filter_map(|c| attr_w(c, "w"))
            .collect();
        assert_eq!(widths, vec!["2400", "1800", "2400"]);
    }

    #[test]
    fn markup_strips_historical_property_change_snapshots_while_keeping_tbl_grid_change() {
        let body = r#"<w:p>
            <w:pPr>
              <w:jc w:val="center"/>
              <w:pPrChange w:id="1" w:author="Ada"><w:pPr><w:jc w:val="left"/></w:pPr></w:pPrChange>
            </w:pPr>
            <w:r><w:t>Paragraph</w:t></w:r>
        </w:p>
        <w:tbl>
            <w:tblPr><w:tblPrChange w:id="2" w:author="Ada"><w:tblPr/></w:tblPrChange></w:tblPr>
            <w:tblGrid>
              <w:gridCol w:w="3000"/>
              <w:tblGridChange w:id="3" w:author="Ada"><w:tblGrid><w:gridCol w:w="1500"/><w:gridCol w:w="1500"/></w:tblGrid></w:tblGridChange>
            </w:tblGrid>
            <w:tr>
              <w:trPr><w:trPrChange w:id="4" w:author="Ada"><w:trPr/></w:trPrChange></w:trPr>
              <w:tc><w:tcPr><w:tcPrChange w:id="5" w:author="Ada"><w:tcPr/></w:tcPrChange></w:tcPr><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc>
              <w:tc><w:tcPr><w:cellDel w:id="6" w:author="Ada"/></w:tcPr><w:p><w:r><w:delText>Old</w:delText></w:r></w:p></w:tc>
            </w:tr>
        </w:tbl>"#;
        let (parts, _) = run_prepare(body, &[], RevisionsMode::Markup, CommentsMode::Hide);
        let out = std::str::from_utf8(&parts[MAIN]).unwrap();
        assert!(!out.contains("pPrChange"));
        assert!(!out.contains("tblPrChange"));
        assert!(!out.contains("trPrChange"));
        assert!(!out.contains("tcPrChange"));
        assert!(out.contains("tblGridChange"), "matching tblGridChange must remain intact");
    }

    #[test]
    fn markup_preserves_bare_del_text_and_resolves_custom_rels_story_parts() {
        let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
            <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="custom_hdr.xml"/>
        </Relationships>"#;
        let hdr = format!(
            r#"<w:hdr xmlns:w="{W_NS}"><w:p><w:del w:id="1" w:author="Ada"><w:r><w:delText>HdrDel</w:delText></w:r></w:del></w:p></w:hdr>"#
        );
        let body = r#"<w:p><w:r><w:delText>BareDeleted</w:delText></w:r></w:p>"#;
        let (parts, _) = run_prepare(
            body,
            &[
                ("word/_rels/document.xml.rels", rels),
                ("word/custom_hdr.xml", &hdr),
            ],
            RevisionsMode::Markup,
            CommentsMode::Hide,
        );
        let main_out = std::str::from_utf8(&parts[MAIN]).unwrap();
        assert!(main_out.contains("BareDeleted") && !main_out.contains("delText"));
        let hdr_out = std::str::from_utf8(&parts["word/custom_hdr.xml"]).unwrap();
        assert!(hdr_out.contains("HdrDel") && hdr_out.contains("dcw:strike"));
    }
}
