//! Converts revision wrappers and comment anchors into ordinary OOXML for layout.

mod margin;
mod moves;
mod table_changes;

pub(crate) use margin::{
    MarginComments, has_change_bar_strokes, has_pane_markers as has_margin_pane_markers,
    margin_anchor, refine_change_bars, row_bar_fill, scale_pages as scale_margin_pages,
};

use crate::xml_util::{W_NS, attr_w, child_w, in_selected_alternate_content, is_w};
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
        highlight: "F7C6D0",
        border: "E6B4BF",
    },
    AuthorColor {
        accent: "0078D4",
        highlight: "CBDDF2",
        border: "B8CBE4",
    },
    AuthorColor {
        accent: "107C10",
        highlight: "C4E6D3",
        border: "B2D8C3",
    },
    AuthorColor {
        accent: "5C2D91",
        highlight: "DFCDF0",
        border: "D0B8E3",
    },
    AuthorColor {
        accent: "CA5010",
        highlight: "F0D8C8",
        border: "E2C3AE",
    },
    AuthorColor {
        accent: "038387",
        highlight: "BEE4E4",
        border: "A8D6D6",
    },
    AuthorColor {
        accent: "881798",
        highlight: "EBD0DD",
        border: "DCB9C8",
    },
    AuthorColor {
        accent: "004E8C",
        highlight: "C5DFF0",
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
        let next = self.indices.len();
        let idx = *self.indices.entry(key.to_owned()).or_insert(next);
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
            let initials = attr_w(n, "initials").filter(|s| !s.is_empty()).map_or_else(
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
            let paragraphs = n
                .descendants()
                .filter(|p| is_w(*p, "p"))
                .map(|p| {
                    p.descendants()
                        .filter_map(|r| {
                            if r.tag_name().namespace() != Some(W_NS) {
                                return None;
                            }
                            match r.tag_name().name() {
                                "t" => r.text(),
                                "tab" => Some("\t"),
                                "br" | "cr" => Some("\n"),
                                _ => None,
                            }
                        })
                        .collect()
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

fn paragraph_has_visible_content(p: Node) -> bool {
    p.descendants().skip(1).any(|n| {
        if n.ancestors().skip(1).find(|a| is_w(*a, "p")) != Some(p) {
            return false;
        }
        let name = n.tag_name().name();
        if n.tag_name().namespace() == Some(W_NS) {
            match name {
                "t" | "delText" => n.text().is_some_and(|t| !t.is_empty()),
                "drawing" | "pict" | "object" | "sym" => true,
                _ => false,
            }
        } else {
            matches!(name, "oMath" | "oMathPara")
        }
    })
}

fn paragraph_has_revision(p: Node, inherited: Option<Revision>) -> bool {
    if !paragraph_has_visible_content(p) {
        return false;
    }
    if inherited.is_some() {
        return true;
    }
    p.descendants().skip(1).any(|n| {
        n.tag_name().namespace() == Some(W_NS)
            && matches!(
                n.tag_name().name(),
                "ins" | "del" | "moveFrom" | "moveTo" | "rPrChange" | "pPrChange"
            )
            && n.ancestors().skip(1).find(|a| is_w(*a, "p")) == Some(p)
    })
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

fn row_has_revision(row: Node, inherited: Option<Revision>) -> bool {
    inherited.is_some() || row.descendants().any(|n| {
        n.tag_name().namespace() == Some(W_NS)
            && matches!(
                n.tag_name().name(),
                "ins" | "del" | "moveFrom" | "moveTo" | "rPrChange" | "pPrChange"
                    | "trPrChange" | "tcPrChange" | "cellIns" | "cellDel" | "cellMerge"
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
    original_open: Vec<NodeId>,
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
                fields.original_open.push(marker.id());
                if !removed {
                    fields.open.push(FieldMarkers {
                        begin: marker.id(),
                        separators: Vec::new(),
                        removed_separator: false,
                    });
                }
            }
            Some("separate") => {
                if let Some(field) = fields.open.last_mut() {
                    if removed {
                        field.removed_separator |= fields.original_open.last() == Some(&field.begin);
                    } else {
                        field.separators.push(marker.id());
                    }
                }
            }
            Some("end") => {
                fields.original_open.pop();
                if !removed
                    && let Some(field) = fields.open.pop()
                    && field.removed_separator
                    && field.separators.is_empty()
                {
                    hidden.extend([field.begin, marker.id()]);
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
            && matches!(kind, "rPr" | "pPr" | "trPr" | "tcPr" | "tblPr" | "tblPrEx" | "tblGrid")
        {
            // Numbering inherits paragraph-mark formatting. Keep the revision
            // local to that mark so ordinary runs retain their own properties.
            if self.mode == RevisionsMode::Markup && kind == "pPr"
                && let Some(num) = child_w(node, "numPr")
                && child_w(num, "numId").and_then(|id| attr_w(id, "val")) != Some("0")
                && let Some(mark) = child_w(node, "rPr")
                && let Some(rev) = mark.children().find_map(|change| self.revision(change))
            {
                let color = self.annotations.palette.color_for(rev.author).accent;
                decorate(self.xml, node, Some((rev, color)), None, false, self.mode, &mut self.edits);
            }
            if self.mode == RevisionsMode::Reject
                && let Some(restored) = match kind {
                    "pPr" => child_w(node, "pPrChange").and_then(|c| child_w(c, kind)),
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
            }
            return;
        }
        let wrapper = self.revision(node);
        let row = row_revision(node);
        // Select the structural version before rendering paragraphs and fields.
        let revision = wrapper.or(row).or_else(|| cell_revision(node));
        if revision.is_some_and(|r| r.hidden(self.mode)) {
            self.edits.push((node.range(), String::new()));
            return;
        }
        let revision = if inherited.is_some_and(|r| r.is_removed()) {
            inherited
        } else {
            revision.or(inherited)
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
        if node.tag_name().namespace() == Some(W_NS) {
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
                    if kind == "commentRangeStart" {
                        let margin = self.annotations.mode == CommentsMode::Margin;
                        let point = margin && !self.paired_starts.contains(&node.id());
                        if !point && !self.active.iter().any(|x| x == id) {
                            self.active.push(id.to_owned());
                        }
                        let fallback = !self.references.contains(id) && !self.in_p_ends.contains(id);
                        if margin && in_p && (point || fallback) {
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
                    let margin = self.annotations.mode == CommentsMode::Margin;
                    let at_range_end = in_p && kind == "commentRangeEnd"
                        && (margin || !self.references.contains(id));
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
            if revision.is_some_and(|r| r.is_removed()) && matches!(kind, "delText" | "delInstrText") {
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
            if kind == "r" && node.first_element_child().is_some() {
                let marked = revision
                    .filter(|_| self.mode == RevisionsMode::Markup)
                    .map(|rev| {
                        let color = self.annotations.palette.color_for(rev.author).accent;
                        (rev, color)
                    });
                let has_text = node.children().any(|n| {
                    n.tag_name().namespace() == Some(W_NS)
                        && matches!(n.tag_name().name(),
                            "t" | "delText" | "sym" | "noBreakHyphen" | "tab" | "br")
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
        }
        let mut extra_attrs = if node.parent_element() != parent {
            added_namespaces(self.xml, node, parent)
        } else {
            String::new()
        };
        if self.mode == RevisionsMode::Markup
            && ((is_w(node, "p") && paragraph_has_revision(node, revision))
                || (is_w(node, "tr") && row_has_revision(node, revision)))
        {
            if node.lookup_namespace_uri(Some("dcr")) != Some(margin::REVIEW_NS) {
                let _ = write!(extra_attrs, r#" xmlns:dcr="{}""#, margin::REVIEW_NS);
            }
            extra_attrs.push_str(r#" dcr:changed="1""#);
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
    for end in root.descendants().filter(|n| is_w(*n, "commentRangeEnd")) {
        let Some(id) = attr_w(end, "id") else { continue };
        let Some(thread) = threads.roots.get(id) else { continue };
        // Preserve range-only markup from producers that omit the reference.
        if thread != id || !references.contains(id) || !in_selected_alternate_content(end) {
            continue;
        }
        let para = end.ancestors()
            .take_while(|a| !is_w(*a, "tc") && !is_w(*a, "txbxContent"))
            .find(|a| is_w(*a, "p"));
        let placed = para.is_some_and(|p| {
            p.descendants().take_while(|n| *n != end).any(|n| {
                if n.tag_name().namespace() != Some(W_NS) {
                    return false;
                }
                let content = match n.tag_name().name() {
                    "t" | "delText" => n.text().is_some_and(|text| !text.is_empty()),
                    "commentRangeStart" => attr_w(n, "id") == Some(id),
                    "drawing" | "pict" | "object" | "sym" | "tab" | "commentReference" => true,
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
        threads: parts
            .get("word/comments.xml")
            .filter(|_| comments != CommentsMode::Hide)
            .map_or_else(CommentThreads::default, |bytes| {
                CommentThreads::load(
                    bytes,
                    parts.get("word/commentsExtended.xml").map(Vec::as_slice),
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
    let mut names: Vec<_> = parts
        .keys()
        .filter(|p| {
            p.ends_with(".xml")
                && (matches!(p.as_str(), MAIN | FOOTNOTES | "word/endnotes.xml")
                    || p.starts_with("word/header")
                    || p.starts_with("word/footer"))
        })
        .cloned()
        .collect();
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
mod tests {
    use super::*;
    use crate::{CompileOptions, DirectCoreEngine, DocxToTypstCompiler, EnvOptions};
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;

    const REVISIONS: &str = r#"<w:p><w:r><w:t>Before </w:t></w:r>
        <w:ins w:id="1" w:author="Ada Zhang"><w:r><w:t>Inserted</w:t></w:r></w:ins>
        <w:del w:id="2" w:author="Ada Zhang"><w:r><w:delText>Deleted</w:delText></w:r></w:del>
        <w:moveFrom w:id="3"><w:r><w:delText>Origin</w:delText></w:r></w:moveFrom>
        <w:moveTo w:id="4"><w:r><w:t>Destination</w:t></w:r></w:moveTo>
        <w:r><w:t> After</w:t></w:r></w:p>"#;
    const RANGE: &str = r#"<w:p><w:r><w:t>Before </w:t></w:r>
        <w:commentRangeStart w:id="42"/><w:r><w:t>Commented text</w:t></w:r>
        <w:commentRangeEnd w:id="42"/><w:r><w:commentReference w:id="42"/></w:r>
        <w:r><w:t> After</w:t></w:r></w:p>"#;
    const COMMENTS: &str = r#"<w:comment w:id="42" w:author="Ada &amp; Zhang" w:initials="AZ" w:date="2026-11-05T10:11:12Z">
        <w:p><w:r><w:t>Check paragraph one.</w:t></w:r></w:p>
        <w:p><w:r><w:t>Second paragraph.</w:t></w:r></w:p></w:comment>"#;

    fn docx(body: &str, comments: &str, parts: &[(&str, &str)]) -> Vec<u8> {
        let document = format!(
            r#"<w:document xmlns:w="{W_NS}"><w:body>{body}<w:sectPr/></w:body></w:document>"#
        );
        let annotation = format!(r#"<w:comments xmlns:w="{W_NS}">{comments}</w:comments>"#);
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, part) in [
            ("word/document.xml", document.as_str()),
            ("word/comments.xml", annotation.as_str()),
        ]
        .into_iter()
        .chain(parts.iter().copied())
        {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(part.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    fn options(revisions: RevisionsMode, comments: CommentsMode) -> CompileOptions {
        CompileOptions {
            revisions,
            comments,
            ..Default::default()
        }
    }

    fn typ(
        body: &str,
        comment_xml: &str,
        revisions: RevisionsMode,
        comments: CommentsMode,
    ) -> String {
        DocxToTypstCompiler::from_docx_bytes(&docx(body, comment_xml, &[]))
            .unwrap()
            .compile_with_options(&options(revisions, comments))
            .unwrap()
            .typst_source
    }

    #[test]
    fn default_preserves_input_xml() {
        let original = b"<unchanged  spaces='literal'/>".to_vec();
        let mut parts = HashMap::from([(MAIN.to_owned(), original.clone())]);
        prepare_parts(&mut parts, RevisionsMode::Accept, CommentsMode::Hide);
        assert_eq!(&parts[MAIN], &original);
    }

    #[test]
    fn accept_includes_insertions_and_move_destinations() {
        let s = typ(REVISIONS, "", RevisionsMode::Accept, CommentsMode::Hide);
        assert!(s.contains("Inserted") && s.contains("Destination"));
        assert!(!s.contains("Deleted") && !s.contains("Origin"));
    }

    #[test]
    fn reject_restores_deleted_text_and_move_origins() {
        let s = typ(REVISIONS, "", RevisionsMode::Reject, CommentsMode::Hide);
        assert!(s.contains("Deleted") && s.contains("Origin"));
        assert!(!s.contains("Inserted") && !s.contains("Destination"));
    }

    #[test]
    fn markup_renders_underlines_and_author_color_strike() {
        let s = typ(REVISIONS, "", RevisionsMode::Markup, CommentsMode::Hide);
        assert!(s.contains("Inserted") && s.contains("Deleted"));
        assert!(s.contains("#underline[") && s.contains("#strike[") && s.contains("#D13438"));
    }

    #[test]
    fn markup_margin_strikes_deleted_runs_inline() {
        let body = format!("{REVISIONS}{RANGE}");
        let source = typ(&body, COMMENTS, RevisionsMode::Markup, CommentsMode::Margin);
        assert!(has_margin_pane_markers(&source));
        let before_deleted_text = source.split_once(r#", "Deleted")"#).unwrap().0;
        let strike_args = before_deleted_text.rsplit_once("#strike[#text(").unwrap().1;
        assert!(!strike_args.contains(']'));
        assert!(!source.contains("Deleted:"));
    }

    #[test]
    fn author_palette_is_stable() {
        let mut palette = AuthorPalette::default();
        let c1 = palette.color_for("Ada");
        let c1_again = palette.color_for("Ada");
        let c2 = palette.color_for("Vlad");
        assert_eq!(c1, c1_again);
        assert_ne!(c1, c2);
        assert_eq!(c1.accent, "D13438");
        assert!(
            Revision {
                kind: RevisionKind::Ins,
                author: "Ada",
            }
            .properties_with_color(c1.accent)
            .contains("<dcw:u")
        );
    }

    #[test]
    fn nested_changes_in_table_restore_original_run() {
        let body = r#"<w:tbl><w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
            <w:tr><w:tc><w:p><w:del w:id="1"><w:hyperlink>
                <w:r><w:delText>Original cell</w:delText></w:r>
                <w:ins w:id="2"><w:r><w:t>Intermediate</w:t></w:r></w:ins>
            </w:hyperlink></w:del></w:p></w:tc></w:tr></w:tbl>"#;
        let s = typ(body, "", RevisionsMode::Reject, CommentsMode::Hide);
        assert!(s.contains("Original cell") && !s.contains("Intermediate"));
    }

    #[test]
    fn reject_restores_deleted_rows() {
        let body = r#"<w:tbl><w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
          <w:tr><w:trPr><w:ins w:id="1"/></w:trPr><w:tc><w:p><w:r><w:t>New row</w:t></w:r></w:p></w:tc></w:tr>
          <w:tr><w:trPr><w:del w:id="2"/></w:trPr><w:tc><w:tcPr/><w:p><w:r><w:t>Old row</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#;
        let s = typ(body, "", RevisionsMode::Reject, CommentsMode::Hide);
        assert!(s.contains("Old row") && !s.contains("New row"));
    }

    #[test]
    fn wrapper_namespace_survives_unwrapping() {
        let body = format!(
            r#"<w:p><w:del xmlns:x="{W_NS}" w:author="A > B">
            <x:r><x:delText>Aliased</x:delText></x:r></w:del></w:p>"#
        );
        assert!(typ(&body, "", RevisionsMode::Reject, CommentsMode::Hide).contains("Aliased"));
    }

    #[test]
    fn comments_parse_all_paragraphs_and_metadata() {
        let xml = format!(r#"<w:comments xmlns:w="{W_NS}">{COMMENTS}</w:comments>"#);
        let comments = parse_comments(xml.as_bytes());
        let c = &comments["42"];
        assert_eq!(
            (&*c.author, &*c.initials, &*c.date),
            ("Ada & Zhang", "AZ", "2026-11-05T10:11:12Z")
        );
        assert_eq!(c.paragraphs, ["Check paragraph one.", "Second paragraph."]);
    }

    #[test]
    fn hide_omits_comment_content() {
        let s = typ(RANGE, COMMENTS, RevisionsMode::Accept, CommentsMode::Hide);
        assert!(s.contains("Commented text"));
        assert!(!s.contains("AZ #42") && !s.contains("Check paragraph one."));
    }

    #[test]
    fn inline_emits_badge_shading_and_footnote() {
        let s = typ(RANGE, COMMENTS, RevisionsMode::Accept, CommentsMode::Inline);
        assert!(
            s.contains("AZ #42")
                && s.contains("Check paragraph one.")
                && s.contains("Second paragraph.")
        );
        assert!(s.contains("rgb(\"#FFF1BA\")") && s.contains("#footnote(numbering:"));
    }

    #[test]
    fn comment_range_crosses_paragraphs() {
        let body = r#"<w:p><w:commentRangeStart w:id="42"/><w:r><w:t>First part</w:t></w:r></w:p>
            <w:p><w:r><w:t>Last part</w:t></w:r><w:commentRangeEnd w:id="42"/>
            <w:r><w:t>Outside</w:t></w:r></w:p>"#;
        let s = typ(body, COMMENTS, RevisionsMode::Accept, CommentsMode::Inline);
        assert_eq!(s.matches("rgb(\"#FFF1BA\")").count(), 2);
        assert!(s.contains("AZ #42"));
    }

    #[test]
    fn endnotes_number_point_anchors_by_occurrence_and_deduplicate() {
        let body = r#"<w:p><w:r><w:commentReference w:id="42"/></w:r>
          <w:r><w:commentReference w:id="3"/></w:r><w:r><w:commentReference w:id="42"/></w:r></w:p>"#;
        let xml = format!(
            r#"<w:comment w:id="3" w:author="Другой автор"><w:p><w:r><w:t>Text B</w:t></w:r></w:p></w:comment>{COMMENTS}"#
        );
        let s = typ(body, &xml, RevisionsMode::Accept, CommentsMode::Endnotes);
        assert!(s.contains("Комментарии") && s.contains("Comments"));
        let document =
            format!(r#"<w:document xmlns:w="{W_NS}"><w:body>{body}</w:body></w:document>"#);
        let comments = format!(r#"<w:comments xmlns:w="{W_NS}">{xml}</w:comments>"#);
        let mut parts = HashMap::from([
            (MAIN.to_owned(), document.into_bytes()),
            ("word/comments.xml".to_owned(), comments.into_bytes()),
        ]);
        prepare_parts(&mut parts, RevisionsMode::Accept, CommentsMode::Endnotes);
        let out = parse(&parts[MAIN]).unwrap();
        let lines: Vec<_> = out
            .descendants()
            .filter(|p| is_w(*p, "p"))
            .map(|p| {
                p.descendants()
                    .filter(|t| is_w(*t, "t"))
                    .filter_map(|t| t.text())
                    .collect::<String>()
            })
            .collect();
        assert_eq!(lines[0], " [1] [2] [1]");
        assert_eq!(lines[2], "[1] Ada & Zhang (2026-11-05T10:11:12Z)");
        assert_eq!(lines[5], "[2] Другой автор");
        assert_eq!(s.matches("Check paragraph one.").count(), 1);
        assert!(!s.contains("#FFF1BA"));
    }

    #[test]
    fn inline_does_not_overwrite_existing_notes() {
        let existing = format!(
            r#"<w:footnotes xmlns:w="{W_NS}"><w:footnote w:id="1">
            <w:p><w:r><w:t>Existing note</w:t></w:r></w:p></w:footnote></w:footnotes>"#
        );
        let body = format!(r#"<w:p><w:r><w:footnoteReference w:id="1"/></w:r></w:p>{RANGE}"#);
        let bytes = docx(&body, COMMENTS, &[(FOOTNOTES, existing.as_str())]);
        let s = DocxToTypstCompiler::from_docx_bytes(&bytes)
            .unwrap()
            .compile_with_options(&options(RevisionsMode::Accept, CommentsMode::Inline))
            .unwrap()
            .typst_source;
        assert!(s.contains("Existing note") && s.contains("Check paragraph one."));
    }

    #[test]
    fn review_options_render_to_pdf_in_memory() {
        let body = format!("{REVISIONS}{RANGE}");
        let engine = DirectCoreEngine::new(EnvOptions::default());
        let bytes = docx(&body, COMMENTS, &[]);
        for (revision, comment) in [
            (RevisionsMode::Accept, CommentsMode::Hide),
            (RevisionsMode::Reject, CommentsMode::Endnotes),
            (RevisionsMode::Markup, CommentsMode::Inline),
        ] {
            let out = engine
                .compile_docx_bytes_to_pdf(&bytes, &options(revision, comment))
                .unwrap();
            assert!(out.pdf.starts_with(b"%PDF-1.") && out.pages > 0);
        }
    }
    fn revised_xml(body: &str, mode: RevisionsMode) -> String {
        let doc = format!(r#"<w:document xmlns:w="{W_NS}"><w:body>{body}</w:body></w:document>"#);
        let mut parts = HashMap::from([(MAIN.to_owned(), doc.into_bytes())]);
        prepare_parts(&mut parts, mode, CommentsMode::Hide);
        String::from_utf8(parts.remove(MAIN).unwrap()).unwrap()
    }

    #[test]
    fn markup_keeps_deleted_field_results_and_the_following_page() {
        let body = r#"<w:p>
            <w:del w:id="1"><w:r><w:fldChar w:fldCharType="begin"/></w:r>
              <w:r><w:delInstrText> PAGE </w:delInstrText></w:r></w:del>
            <w:r><w:t>Text before the break</w:t></w:r>
            <w:r><w:br w:type="page"/></w:r>
            <w:del w:id="2"><w:fldSimple w:instr="NUMPAGES">
              <w:r><w:delText>Cached total</w:delText></w:r>
            </w:fldSimple></w:del>
            <w:r><w:fldChar w:fldCharType="begin"/></w:r>
            <w:r><w:instrText> PAGE </w:instrText></w:r>
            <w:r><w:fldChar w:fldCharType="separate"/></w:r>
            <w:r><w:t>Live result</w:t></w:r>
            <w:r><w:fldChar w:fldCharType="end"/></w:r>
            <w:r><w:t>Text after the field</w:t></w:r>
          </w:p>"#;
        let source = typ(body, "", RevisionsMode::Markup, CommentsMode::Margin);
        assert!(source.contains("Text before the break"));
        assert!(source.contains("Cached total"));
        assert!(source.contains("Text after the field"));
        let pdf = DirectCoreEngine::new(EnvOptions::default())
            .compile_docx_bytes_to_pdf(
                &docx(body, "", &[]),
                &options(RevisionsMode::Markup, CommentsMode::Margin),
            )
            .unwrap();
        assert_eq!(pdf.pages, 2);
    }

    #[test]
    fn markup_ignores_only_moved_origin_pagination_breaks() {
        let engine = DirectCoreEngine::new(EnvOptions::default());
        for (wrapper, pages) in [("del", 2), ("moveFrom", 1), ("ins", 2), ("moveTo", 2)] {
            let body = format!(
                r#"<w:p><w:r><w:t>Before</w:t></w:r>
                <w:{wrapper} w:id="1"><w:r><w:br w:type="page"/></w:r></w:{wrapper}>
                <w:r><w:t>After</w:t></w:r></w:p>"#
            );
            let pdf = engine.compile_docx_bytes_to_pdf(
                &docx(&body, "", &[]),
                &options(RevisionsMode::Markup, CommentsMode::Margin),
            ).unwrap();
            assert_eq!(pdf.pages, pages, "{wrapper}");
            let full = engine.compile_docx_bytes_to_pdf(
                &docx(&body, "", &[]),
                &options(RevisionsMode::MarkupWithFormatting, CommentsMode::Margin),
            ).unwrap();
            assert_eq!(full.pages, pages, "{wrapper}");
        }
        let body = r#"<w:p><w:del w:id="1"><w:r><w:delText>Before</w:delText>
            <w:br w:type="column"/><w:br/><w:delText>After</w:delText></w:r></w:del>
            <w:moveFrom w:id="2"><w:r><w:br w:type="column"/></w:r></w:moveFrom>
            <w:r><w:br w:type="column"/></w:r></w:p>"#;
        let xml = revised_xml(body, RevisionsMode::Markup);
        let doc = Document::parse(&xml).unwrap();
        let breaks: Vec<_> = doc.descendants().filter(|n| is_w(*n, "br"))
            .map(|n| attr_w(n, "type")).collect();
        assert_eq!(breaks, [Some("column"), None, Some("column")]);
        assert!(xml.contains("Before") && xml.contains("After"));
        assert_eq!(revised_xml(body, RevisionsMode::Reject).matches("column").count(), 3);
    }

    #[test]
    fn markup_disarms_fields_with_a_removed_separator_or_end() {
        let live_begin = r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>
            <w:r><w:instrText> PAGE </w:instrText></w:r>"#;
        let separator = r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#;
        let end = r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#;
        for (split, close) in [
            (format!(r#"<w:del w:id="1">{separator}</w:del>"#), end.to_owned()),
            (separator.to_owned(), format!(r#"<w:moveFrom w:id="1">{end}</w:moveFrom>"#)),
        ] {
            let body = format!(
                "<w:p>{live_begin}{split}<w:r><w:t>Saved result</w:t></w:r>{close}</w:p>\
                 <w:p>{live_begin}{separator}<w:r><w:t>Next field</w:t></w:r>{end}</w:p>"
            );
            let xml = revised_xml(&body, RevisionsMode::Markup);
            let parsed = Document::parse(&xml).unwrap();
            let markers: Vec<_> = parsed
                .descendants()
                .filter(|n| is_w(*n, "fldChar"))
                .filter_map(|n| attr_w(n, "fldCharType"))
                .collect();
            assert_eq!(markers, ["begin", "separate", "end"]);
            assert!(typ(&body, "", RevisionsMode::Markup, CommentsMode::Hide)
                .contains("Saved result"));
        }
    }

    #[test]
    fn markup_preserves_the_contents_of_tracked_merge_continuations() {
        let body = r#"<w:tbl><w:tblGrid><w:gridCol w:w="3000"/></w:tblGrid>
          <w:tr><w:tc><w:p><w:r><w:t>Owner</w:t></w:r></w:p></w:tc></w:tr>
          <w:tr><w:tc><w:tcPr><w:cellMerge w:id="2" w:vMerge="cont"/></w:tcPr>
            <w:p><w:del w:author="Lin"><w:r><w:delText>Removed</w:delText></w:r></w:del></w:p>
          </w:tc></w:tr>
          <w:tr><w:tc><w:tcPr><w:cellMerge w:id="3" w:vMerge="cont"/></w:tcPr>
            <w:p><w:r><w:t>Joined</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#;
        let markup = typ(body, "", RevisionsMode::Markup, CommentsMode::Margin);
        assert!(markup.contains("rowspan: 3") && markup.contains("#strike["));
        for text in ["Owner", "Removed", "Joined"] {
            assert_eq!(markup.matches(text).count(), 1, "{text}");
        }
        assert!(markup.find("Removed").unwrap() < markup.find("Joined").unwrap());
        let accept = typ(body, "", RevisionsMode::Accept, CommentsMode::Hide);
        assert!(!accept.contains("Removed") && accept.contains("rowspan: 3"));
        assert_eq!(accept.matches("Joined").count(), 1);
        let ordinary = body.replace("<w:tc><w:p><w:r><w:t>Owner",
            r#"<w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Owner"#)
            .replace(r#"<w:cellMerge w:id="3" w:vMerge="cont"/>"#, "<w:vMerge/>");
        assert!(!typ(&ordinary, "", RevisionsMode::Markup, CommentsMode::Hide).contains("Joined"));
    }

    #[test]
    fn markup_uses_revised_vertical_cell_merges() {
        let body = r#"<w:tbl>
          <w:tblGrid><w:gridCol w:w="2400"/></w:tblGrid>
          <w:tr><w:tc><w:p><w:r><w:t>Merged text</w:t></w:r></w:p></w:tc></w:tr>
          <w:tr><w:tc><w:tcPr><w:cellMerge w:id="2" w:vMerge="cont"/></w:tcPr>
            <w:p/></w:tc></w:tr>
          <w:tr><w:tc><w:tcPr><w:cellMerge w:id="3" w:vMergeOrig="cont"/></w:tcPr>
            <w:p><w:r><w:t>Split cell</w:t></w:r></w:p></w:tc></w:tr>
        </w:tbl>"#;
        let xml = revised_xml(body, RevisionsMode::Markup);
        let parsed = Document::parse(&xml).unwrap();
        let merges: Vec<_> = parsed
            .descendants()
            .filter(|n| is_w(*n, "vMerge"))
            .filter_map(|n| attr_w(n, "val"))
            .collect();
        assert_eq!(merges, ["restart", "continue"]);
        let markup = typ(body, "", RevisionsMode::Markup, CommentsMode::Margin);
        let accept = typ(body, "", RevisionsMode::Accept, CommentsMode::Hide);
        assert!(markup.contains("rowspan: 2") && markup.contains("Split cell"));
        assert!(accept.contains("rowspan: 2") && accept.contains("Split cell"));

        let explicit = body.replace(
            "<w:tc><w:p>",
            r#"<w:tc><w:tcPr><w:cellMerge w:id="1" w:vMerge="rest"/></w:tcPr><w:p>"#,
        );
        assert!(typ(&explicit, "", RevisionsMode::Markup, CommentsMode::Hide)
            .contains("rowspan: 2"));
        let multiple = explicit.replace("Merged text</w:t></w:r></w:p>",
            "Merged text</w:t></w:r></w:p><w:p><w:r><w:t>More</w:t></w:r></w:p>");
        let source = typ(&multiple, "", RevisionsMode::MarkupWithFormatting, CommentsMode::Margin);
        assert_eq!(source.matches("Merged cells").count(), 1);
        let inline = typ(&multiple, "", RevisionsMode::MarkupWithFormatting, CommentsMode::Hide);
        assert!(!inline.contains("dc-review-margin"));
        assert!(inline.contains("rowspan: 2"));
        assert!(source.contains("rowspan: 2"));
        assert!(!typ(&multiple, "", RevisionsMode::Markup, CommentsMode::Margin)
            .contains("Merged cells"));
    }

    const ROWS: &str = r#"<w:tbl>
       <w:tr><w:trPr><w:ins w:id="1"/></w:trPr><w:tc><w:tcPr><w:shd w:fill="AABBCC"/></w:tcPr><w:p><w:r><w:t>New row</w:t></w:r></w:p></w:tc></w:tr>
       <w:tr><w:trPr><w:del w:id="2"/></w:trPr><w:tc><w:tcPr/><w:p><w:r><w:t>Old row</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>"#;

    const FORMATTING: &str = r#"<w:p><w:r>
       <w:rPr><w:b/><w:rPrChange w:id="3"><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr>
       <w:t>Retitled</w:t></w:r></w:p>"#;

    const THREAD: &str = r#"
        <w:comment w:id="1" w:author="Root" w:initials="RT">
          <w:p w14:paraId="FFFF0000"><w:r><w:t>First paragraph</w:t></w:r></w:p>
          <w:p w14:paraId="AA000001"><w:r><w:t>Last paragraph</w:t></w:r></w:p>
        </w:comment>
        <w:comment w:id="2" w:author="Reply">
          <w:p w14:paraId="AA000002"><w:r><w:t>Reply text</w:t></w:r></w:p>
        </w:comment>
        <w:comment w:id="3" w:author="Nested">
          <w:p w14:paraId="AA000003"><w:r><w:t>Nested text</w:t></w:r></w:p>
        </w:comment>"#;

    fn extensions(value: &str) -> String {
        format!(r#"<w15:commentsEx xmlns:w15="{W15}">{value}</w15:commentsEx>"#)
    }

    fn thread(links: &str) -> CommentThreads {
        let comments =
            format!(r#"<w:comments xmlns:w="{W_NS}" xmlns:w14="{W14}">{THREAD}</w:comments>"#);
        let extra = extensions(links);
        CommentThreads::load(comments.as_bytes(), Some(extra.as_bytes()))
    }

    #[test]
    fn removed_mark_before_table_needs_no_empty_line() {
        let body = |kind: &str, content: &str, props: &str| format!(
            r#"<w:body xmlns:w="{W_NS}"><w:p><w:pPr>{props}<w:rPr><w:{kind}/></w:rPr></w:pPr>
            {content}</w:p><w:bookmarkStart w:id="1"/><w:tbl/><w:bookmarkEnd w:id="1"/></w:body>"#
        );
        let deleted = body("del", "<w:del><w:r><w:delText>A</w:delText></w:r></w:del>", "");
        let accepted = merge_paragraph_marks(deleted.clone(), RevisionsMode::Accept);
        let parsed = Document::parse(&accepted).unwrap();
        let names: Vec<_> = parsed.root_element().children().filter(Node::is_element)
            .map(|n| n.tag_name().name()).collect();
        assert_eq!(names, ["bookmarkStart", "tbl", "bookmarkEnd"]);
        assert_eq!(merge_paragraph_marks(deleted.clone(), RevisionsMode::Reject), deleted);
        assert_eq!(merge_paragraph_marks(deleted.clone(), RevisionsMode::Markup), deleted);
        let inserted = body("ins", "<w:ins><w:r><w:t>B</w:t></w:r></w:ins>", "");
        assert_eq!(merge_paragraph_marks(inserted, RevisionsMode::Reject), accepted);
        for preserved in [
            body("del", "<w:r><w:t>C</w:t></w:r>", ""),
            body("del", "", "<w:sectPr/>"),
            body("del", "<w:bookmarkEnd w:id=\"2\"/>", ""),
        ] {
            assert_eq!(merge_paragraph_marks(preserved.clone(), RevisionsMode::Accept), preserved);
        }
    }

    #[test]
    fn revised_paragraph_marks_join_runs_only_inside_their_container() {
        let xml = format!(r#"<w:body xmlns:w="{W_NS}"><w:tc>
          <w:p xmlns:q="urn:example"><w:pPr><w:rPr><w:del/></w:rPr></w:pPr><q:first/></w:p>
          <w:p><w:pPr><w:rPr><w:del/></w:rPr></w:pPr><w:r><w:t>B</w:t></w:r></w:p>
          <w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:t>C</w:t></w:r></w:p>
          <w:p><w:pPr><w:rPr><w:ins/></w:rPr></w:pPr></w:p><w:p/>
          </w:tc><w:tc><w:p/></w:tc></w:body>"#);
        let accepted = merge_paragraph_marks(xml.clone(), RevisionsMode::Accept);
        let parsed = Document::parse(&accepted).unwrap();
        let paragraphs: Vec<_> = parsed.descendants().filter(|&n| is_w(n, "p")).collect();
        assert_eq!(paragraphs.len(), 4);
        assert_eq!(paragraphs[0].descendants().filter_map(|n| is_w(n, "t").then(|| n.text()).flatten()).collect::<String>(), "BC");
        assert!(paragraphs[0].descendants().any(|n| n.has_tag_name(("urn:example", "first"))));
        assert!(child_w(child_w(paragraphs[0], "pPr").unwrap(), "jc").is_some());
        let rejected = merge_paragraph_marks(xml.clone(), RevisionsMode::Reject);
        assert_eq!(Document::parse(&rejected).unwrap().descendants().filter(|&n| is_w(n, "p")).count(), 5);
        assert_eq!(merge_paragraph_marks(xml.clone(), RevisionsMode::Markup), xml);
    }

    #[test]
    fn named_move_ranges_supply_authors_without_revising_plain_runs() {
        let body = r#"
          <w:p><w:ins w:id="1" w:author="Other"><w:r><w:t>Other text</w:t></w:r></w:ins></w:p>
          <w:moveFromRangeStart w:id="2" w:name="Section relocation" w:author="Editor"/>
          <w:p><w:r><w:t>Unchanged context</w:t></w:r>
            <w:moveFrom w:id="3"><w:r><w:delText>Source text</w:delText></w:r></w:moveFrom></w:p>
          <w:p><w:moveFrom w:id="4" w:author="Other"><w:r><w:delText>Explicit author</w:delText></w:r></w:moveFrom></w:p>
          <w:moveFromRangeEnd w:id="2"/>
          <w:p><w:moveToRangeStart w:id="5" w:name="Section relocation"/>
            <w:moveTo w:id="6"><w:r><w:t>Destination text</w:t></w:r></w:moveTo>
            <w:moveToRangeEnd w:id="5"/>
            <w:moveTo w:id="7"><w:r><w:t>Unpaired text</w:t></w:r></w:moveTo></w:p>"#;
        let xml = revised_xml(body, RevisionsMode::Markup);
        let parsed = Document::parse(&xml).unwrap();
        let find_run = |text| {
            parsed.descendants().find(|&n| is_w(n, "t") && n.text() == Some(text))
                .unwrap().parent_element().unwrap()
        };
        let color = |text| attr_w(child_w(child_w(find_run(text), "rPr")?, "color")?, "val");
        assert_eq!(color("Source text"), Some(AUTHOR_COLORS[1].accent));
        assert_eq!(color("Destination text"), color("Source text"));
        assert_eq!(color("Explicit author"), color("Other text"));
        assert_eq!(color("Unpaired text"), Some("008000"));
        assert_eq!(color("Unchanged context"), None);
        assert_eq!(parsed.descendants().filter(|&n| is_w(n, "p")).count(), 4);
    }

    #[test]
    fn moved_paragraph_mark_joins_across_range_ends_in_story_order() {
        for (mode, mark) in [(RevisionsMode::Accept, "moveFrom"), (RevisionsMode::Reject, "moveTo")] {
            let xml = format!(r#"<w:body xmlns:w="{W_NS}"><w:p><w:pPr><w:rPr><w:{mark}/>
                </w:rPr></w:pPr><w:r/></w:p><w:{mark}RangeEnd w:id="7"/><w:bookmarkStart w:id="8"/>
                <w:p><w:pPr/><w:hyperlink/></w:p><w:tbl/><w:p/></w:body>"#);
            let merged = merge_paragraph_marks(xml, mode);
            let doc = Document::parse(&merged).unwrap();
            let first = child_w(doc.root_element(), "p").unwrap();
            let names: Vec<_> = first.children().filter(Node::is_element)
                .map(|n| n.tag_name().name()).collect();
            assert_eq!(names, ["pPr", "r", &format!("{mark}RangeEnd"), "bookmarkStart", "hyperlink"]);
            assert_eq!(doc.root_element().children().filter(|&n| is_w(n, "p")).count(), 2);
        }
    }

    #[test]
    fn default_accept_removes_deleted_table_rows() {
        let xml = revised_xml(ROWS, RevisionsMode::Accept);
        assert!(xml.contains("New row"));
        assert!(!xml.contains("Old row"));
    }

    #[test]
    fn reject_removes_inserted_rows_with_properties() {
        let xml = revised_xml(ROWS, RevisionsMode::Reject);
        assert!(xml.contains("Old row"));
        assert!(!xml.contains("AABBCC"));
    }

    #[test]
    fn markup_preserves_table_row_shading_without_synthetic_fills() {
        let xml = revised_xml(ROWS, RevisionsMode::Markup);
        let doc = Document::parse(&xml).unwrap();
        let shades: Vec<_> = doc
            .descendants()
            .filter(|n| is_w(*n, "shd"))
            .filter_map(|n| attr_w(n, "fill"))
            .collect();
        assert_eq!(shades, ["AABBCC"]);
        assert!(xml.contains("New row") && xml.contains("Old row"));
        assert!(xml.contains(r#"<dcw:strike dcw:val="1"/>"#));
    }

    #[test]
    fn markup_marks_format_changes_and_keeps_current_format_and_single_text() {
        let xml = revised_xml(FORMATTING, RevisionsMode::Markup);
        assert!(xml.contains("<w:b/>") && xml.contains(r#"dcr:changed="1""#));
        assert!(!xml.contains("F1E5FA"), "MS Word does not paint purple shading behind rPrChange text");
        assert!(!xml.contains("<w:i/>"));
        assert_eq!(xml.matches("Retitled").count(), 1);
    }

    #[test]
    fn rejecting_format_changes_restores_previous_run_properties() {
        let xml = revised_xml(FORMATTING, RevisionsMode::Reject);
        assert!(xml.contains("<w:i/>") && xml.contains("Retitled"));
        assert!(!xml.contains("<w:b/>"));
    }

    #[test]
    fn replies_use_last_paragraph_and_preserve_nested_depth() {
        let comments = thread(
            r#"
            <w15:commentEx w15:paraId="aa000002" w15:paraIdParent="aa000001"/>
            <w15:commentEx w15:paraId="AA000003" w15:paraIdParent="AA000002"/>"#,
        );
        assert_eq!(comments.roots["3"], "1");
        assert_eq!(
            comments.bodies["1"]
                .iter()
                .map(|item| item.1)
                .collect::<Vec<_>>(),
            [0, 1, 2]
        );
    }

    #[test]
    fn resolved_thread_tag_is_muted_in_endnotes() {
        let comments = thread(r#"<w15:commentEx w15:paraId="AA000001" w15:done="1"/>"#);
        let xml = thread_body(&comments.bodies["1"], "[1]");
        assert!(xml.contains("[Resolved]") && !xml.contains("[Решено]") && xml.contains("718096"));
    }

    #[test]
    fn unresolved_comment_is_not_marked_done() {
        let comments = thread(r#"<w15:commentEx w15:paraId="AA000001" w15:done="0"/>"#);
        assert!(!comments.bodies["1"][0].0.resolved);
    }

    #[test]
    fn cycles_and_unknown_parent_ids_keep_comment_bodies() {
        let comments = thread(
            r#"
            <w15:commentEx w15:paraId="AA000001" w15:paraIdParent="AA000002"/>
            <w15:commentEx w15:paraId="AA000002" w15:paraIdParent="AA000001"/>
            <w15:commentEx w15:paraId="AA000003" w15:paraIdParent="DEADBEEF"/>"#,
        );
        assert_eq!(comments.bodies.len(), 3);
        assert!(
            comments
                .bodies
                .values()
                .all(|body| body.len() == 1 && body[0].1 == 0)
        );
    }

    #[test]
    fn margin_without_comments_keeps_normal_page_template() {
        let hidden = typ(REVISIONS, "", RevisionsMode::Accept, CommentsMode::Hide);
        let margin = typ(REVISIONS, "", RevisionsMode::Accept, CommentsMode::Margin);
        assert_eq!(margin, hidden);

        let body = r#"<w:p><w:r><w:t>Unannotated text.</w:t></w:r></w:p>"#;
        let hidden = typ(body, "", RevisionsMode::Accept, CommentsMode::Hide);
        let margin = typ(body, "", RevisionsMode::Markup, CommentsMode::Margin);
        assert_eq!(margin, hidden);
    }

    #[test]
    fn margin_anchor_inside_run_retains_surrounding_text() {
        let body = r#"<w:p><w:r><w:t>Before</w:t><w:commentReference w:id="42"/><w:t>After</w:t></w:r></w:p>"#;
        let source = typ(body, COMMENTS, RevisionsMode::Markup, CommentsMode::Margin);
        let start = source.rfind("Before").unwrap();
        let end = source.rfind("After").unwrap();
        assert!(source[start..end].contains("#dc-review-anchor(1)"));
        assert!(source.contains("foreground: context dc-review-margin"));
        assert!(source.contains("Check paragraph one."));

        // Reply commentReference in the same thread must not duplicate the margin anchor badge.
        let threaded_body = r#"<w:p>
            <w:commentRangeStart w:id="1"/><w:commentRangeStart w:id="2"/>
            <w:r><w:t>Threaded</w:t></w:r>
            <w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r>
            <w:commentRangeEnd w:id="2"/><w:r><w:commentReference w:id="2"/></w:r>
        </w:p>"#;
        let comments =
            format!(r#"<w:comments xmlns:w="{W_NS}" xmlns:w14="{W14}">{THREAD}</w:comments>"#);
        let extra = extensions(r#"<w15:commentEx w15:paraId="AA000002" w15:paraIdParent="AA000001"/>"#);
        let doc = format!(
            r#"<w:document xmlns:w="{W_NS}"><w:body>{threaded_body}<w:sectPr/></w:body></w:document>"#
        );
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, part) in [
            ("word/document.xml", doc.as_str()),
            ("word/comments.xml", comments.as_str()),
            ("word/commentsExtended.xml", extra.as_str()),
        ] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(part.as_bytes()).unwrap();
        }
        let bytes = zip.finish().unwrap().into_inner();
        let threaded_typ = DocxToTypstCompiler::from_docx_bytes(&bytes)
            .unwrap()
            .compile_with_options(&options(RevisionsMode::Markup, CommentsMode::Margin))
            .unwrap()
            .typst_source;
        assert_eq!(
            threaded_typ.matches("#dc-review-anchor(1)").count(),
            1,
            "threaded replies must share one margin anchor badge"
        );
    }

    #[test]
    fn margin_cards_compile_on_the_page_with_their_anchor() {
        let bytes = docx(RANGE, COMMENTS, &[]);
        let engine = DirectCoreEngine::new(EnvOptions::default());
        let output = engine
            .compile_docx_bytes_to_pdf(
                &bytes,
                &options(RevisionsMode::Markup, CommentsMode::Margin),
            )
            .unwrap();
        assert_eq!(output.pages, 1);
    }

    #[test]
    fn oversized_comment_thread_flows_into_appendix() {
        let long = "An explanation of the review decision. ".repeat(400);
        let comment =
            format!(r#"<w:comment w:id="42"><w:p><w:r><w:t>{long}</w:t></w:r></w:p></w:comment>"#);
        let engine = DirectCoreEngine::new(EnvOptions::default());
        let output = engine
            .compile_docx_bytes_to_pdf(
                &docx(RANGE, &comment, &[]),
                &options(RevisionsMode::Markup, CommentsMode::Margin),
            )
            .unwrap();
        assert!(output.pages > 1);
        let boxes = pdf_media_boxes(&output.pdf);
        assert_eq!(boxes.len(), output.pages);
        for (idx, (w, h)) in boxes.iter().enumerate() {
            assert!(
                (*w - 612.0).abs() < 1.0 && (*h - 792.0).abs() < 1.0,
                "overflow appendix page {idx} must preserve default Letter MediaBox, got ({w}, {h})"
            );
        }
    }

    fn pdf_media_boxes(pdf: &[u8]) -> Vec<(f64, f64)> {
        let text = String::from_utf8_lossy(pdf);
        let mut boxes = Vec::new();
        let mut rest = text.as_ref();
        while let Some(pos) = rest.find("/MediaBox") {
            let after = &rest[pos + "/MediaBox".len()..];
            if let Some(open) = after.find('[')
                && let Some(close) = after[open + 1..].find(']')
            {
                let nums: Vec<f64> = after[open + 1..open + 1 + close]
                    .split_ascii_whitespace()
                    .filter_map(|t| t.parse::<f64>().ok())
                    .collect();
                if nums.len() == 4 {
                    boxes.push((nums[2] - nums[0], nums[3] - nums[1]));
                }
                rest = &after[open + 1 + close..];
            } else {
                break;
            }
        }
        boxes
    }

    #[test]
    fn margin_comments_preserve_a4_and_landscape_pdf_mediabox_and_scale_proportionally() {
        let body = format!(
            r#"{RANGE}
            <w:p><w:pPr><w:sectPr>
              <w:pgSz w:w="11906" w:h="16838"/>
              <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>
            </w:sectPr></w:pPr></w:p>
            <w:p><w:r><w:t>Landscape continuation without comment anchors.</w:t></w:r></w:p>"#
        );
        let document = format!(
            r#"<w:document xmlns:w="{W_NS}"><w:body>{body}
            <w:sectPr>
              <w:pgSz w:w="16838" w:h="11906" w:orient="landscape"/>
              <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>
            </w:sectPr></w:body></w:document>"#
        );
        let annotation = format!(r#"<w:comments xmlns:w="{W_NS}">{COMMENTS}</w:comments>"#);
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, part) in [
            ("word/document.xml", document.as_str()),
            ("word/comments.xml", annotation.as_str()),
        ] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(part.as_bytes()).unwrap();
        }
        let bytes = zip.finish().unwrap().into_inner();

        let engine = DirectCoreEngine::new(EnvOptions::default());
        let output = engine
            .compile_docx_bytes_to_pdf(&bytes, &options(RevisionsMode::Markup, CommentsMode::Margin))
            .unwrap();
        assert_eq!(output.pages, 2);

        let boxes = pdf_media_boxes(&output.pdf);
        assert_eq!(boxes.len(), 2, "expected 2 PDF MediaBox entries, got {boxes:?}");
        // Page 1: A4 portrait (595.3 x 841.9 pt).
        assert!(
            (boxes[0].0 - 595.3).abs() < 0.5 && (boxes[0].1 - 841.9).abs() < 0.5,
            "page 1 MediaBox must remain A4 portrait, got {:?}",
            boxes[0]
        );
        // Page 2: A4 landscape (841.9 x 595.3 pt).
        assert!(
            (boxes[1].0 - 841.9).abs() < 0.5 && (boxes[1].1 - 595.3).abs() < 0.5,
            "page 2 MediaBox must remain A4 landscape, got {:?}",
            boxes[1]
        );

        // Inspect the page frames to verify proportional scaling and centering.
        let compiled = DocxToTypstCompiler::from_docx_bytes(&bytes)
            .unwrap()
            .compile_with_options(&options(RevisionsMode::Markup, CommentsMode::Margin))
            .unwrap();
        let env = crate::world::SharedTypstEnv::init();
        let paged = env
            .compile_to_document(
                compiled.typst_source,
                compiled.virtual_files,
                &compiled.embedded_fonts,
                compiled.compat_mode,
                compiled.hyph_zone_pt,
            )
            .unwrap();
        use typst::{
            layout::FrameItem,
            visualize::{Geometry, Paint},
        };

        for (idx, (expected_w, expected_h)) in [(595.3, 841.9), (841.9, 595.3)].into_iter().enumerate() {
            let page = &paged.pages()[idx];
            assert!(has_pane_fill(&page.frame));
            assert!((page.frame.width().to_pt() - expected_w).abs() < 0.5);
            assert!((page.frame.height().to_pt() - expected_h).abs() < 0.5);
            let (steps, top) = [(223.0, 108.48), (241.0, 58.56)][idx];
            let expected_scale = steps / 300.0;
            let scaled_group = page.frame.items().find_map(|(pt, item)| match item {
                FrameItem::Group(g) if (g.transform.sx.get() - expected_scale).abs() < 1e-6 => {
                    Some((pt, g.transform))
                }
                _ => None,
            });
            let Some((corner, FrameItem::Shape(pane, _))) = page.frame.items().next() else {
                panic!("the pane must be behind the scaled page");
            };
            let Geometry::Rect(size) = pane.geometry else {
                panic!("the pane must be rectangular");
            };
            assert!(matches!(
                pane.fill.as_ref(),
                Some(Paint::Solid(color)) if color.to_vec4_u8() == [255, 255, 255, 255]
            ));
            assert!(pane.stroke.is_none());
            assert!(corner.y.to_pt().abs() < 0.01);
            assert!((corner.x.to_pt() - expected_w * expected_scale).abs() < 0.01);
            assert!((corner.x.to_pt() + size.x.to_pt() - expected_w).abs() < 0.01);
            assert!((size.y.to_pt() - expected_h).abs() < 0.01);

            let (origin, ts) =
                scaled_group.expect("every page must be wrapped in a scaled group");
            assert!((origin.x.to_pt() - 0.96).abs() < 0.01);
            assert!((origin.y.to_pt() - top).abs() < 0.01);
            assert!((ts.sx.get() - ts.sy.get()).abs() < 1e-6, "scaling must be isotropic");
        }
    }

    fn has_pane_fill(frame: &typst::layout::Frame) -> bool {
        use typst::{
            layout::FrameItem,
            visualize::{Geometry, Paint},
        };

        frame.items().any(|(_, item)| match item {
            FrameItem::Group(group) => has_pane_fill(&group.frame),
            FrameItem::Shape(shape, _) => {
                matches!(shape.geometry, Geometry::Rect(_))
                    && shape.stroke.is_none()
                    && matches!(
                        shape.fill.as_ref(),
                        Some(Paint::Solid(color)) if color.to_vec4_u8() == [255, 255, 255, 255]
                    )
            }
            _ => false,
        })
    }

    #[test]
    fn margin_anchor_is_zero_width_and_does_not_shift_inline_text() {
        let plain_body = r#"<w:p><w:r><w:t>Alpha Beta Gamma</w:t></w:r></w:p>"#;
        let commented_body = r#"<w:p>
            <w:commentRangeStart w:id="42"/>
            <w:r><w:t>Alpha </w:t></w:r>
            <w:commentRangeEnd w:id="42"/><w:r><w:commentReference w:id="42"/></w:r>
            <w:r><w:t>Beta Gamma</w:t></w:r>
        </w:p>"#;
        let source = typ(commented_body, COMMENTS, RevisionsMode::Markup, CommentsMode::Margin);
        assert!(source.contains("#let dc-review-anchor(n) = box(width: 0pt, height: 0pt)"));
        assert!(!source.contains("\"[\" + str(n) + \"]\""));
        assert!(!source.contains("rgb(\"#D0D0D0\")"));
        let plain_src = typ(plain_body, "", RevisionsMode::Accept, CommentsMode::Hide);
        assert!(plain_src.contains("Alpha Beta Gamma"));
    }

    #[test]
    fn list_revision_formats_only_the_paragraph_mark() {
        for (change, decoration) in [("ins", "u"), ("del", "strike")] {
            let body = format!(r#"<w:p><w:pPr><w:numPr><w:numId w:val="1"/></w:numPr>
                <w:rPr><w:b/><w:{change} w:author="Ada"/></w:rPr></w:pPr>
                <w:r><w:t>Item</w:t></w:r></w:p>"#);
            let xml = revised_xml(&body, RevisionsMode::Markup);
            let doc = Document::parse(&xml).unwrap();
            let p = doc.descendants().find(|n| is_w(*n, "p")).unwrap();
            let mark = child_w(child_w(p, "pPr").unwrap(), "rPr").unwrap();
            assert!(child_w(mark, "b").is_some());
            assert!(child_w(mark, decoration).is_some());
            assert_eq!(attr_w(child_w(mark, "color").unwrap(), "val"), Some("D13438"));
            assert!(child_w(child_w(p, "r").unwrap(), "rPr").is_none());
            assert!(!revised_xml(&body, RevisionsMode::Accept).contains("D13438"));
        }
    }

    #[test]
    fn unpaired_margin_start_does_not_shade_the_remaining_story() {
        for end in [
            "",
            r#"<w:del w:id="7"><w:commentRangeEnd w:id="42"/></w:del>"#,
            r#"<w:r><w:txbxContent><w:p><w:commentRangeEnd w:id="42"/></w:p></w:txbxContent></w:r>"#,
        ] {
            let body = format!(r#"<w:p><w:commentRangeStart w:id="42"/>
                <w:r><w:t>First</w:t></w:r>{end}</w:p>
                <w:p><w:r><w:commentReference w:id="42"/></w:r>
                <w:r><w:t>Last</w:t></w:r></w:p>"#);
            let xml = margin_story(&body, RevisionsMode::Accept);
            let doc = Document::parse(&xml).unwrap();
            assert!(!doc.descendants().any(|n| is_w(n, "shd")));
            assert_eq!(xml.matches("dcr:comment=").count(), 1);
            assert!(xml.find("dcr:comment=").unwrap() < xml.find("First").unwrap());
        }
    }

    #[test]
    fn markup_does_not_open_the_pane_for_a_range_without_an_end_line() {
        for boundary in [
            r#"</w:p><w:commentRangeEnd w:id="42"/><w:p>"#,
            r#"</w:p><w:p><w:pPr/><w:r><w:t/></w:r><w:commentRangeEnd w:id="42"/>"#,
            r#"</w:p></w:tc><w:tc><w:commentRangeEnd w:id="42"/><w:p>"#,
        ] {
            let body = format!(
                r#"<w:tbl><w:tr><w:tc><w:p><w:commentRangeStart w:id="42"/>
                <w:r><w:t>Original</w:t></w:r>{boundary}
                <w:r><w:commentReference w:id="42"/><w:t>Next</w:t></w:r>
                </w:p></w:tc></w:tr></w:tbl>"#
            );
            let xml = margin_story(&body, RevisionsMode::Markup);
            assert!(!xml.contains("dcr:comment=") && !xml.contains("dcw:shd"));
            assert!(xml.contains("Original") && xml.contains("Next"));
            assert!(margin_story(&body, RevisionsMode::Accept).contains("dcr:comment="));
            let source = typ(&body, COMMENTS, RevisionsMode::Markup, CommentsMode::Margin);
            assert!(!has_margin_pane_markers(&source));
        }
    }

    #[test]
    fn reply_cannot_reopen_a_thread_with_a_block_level_end() {
        let body = r#"<w:p><w:commentRangeStart w:id="1"/><w:r><w:t>Text</w:t></w:r></w:p>
            <w:commentRangeEnd w:id="1"/><w:p><w:r>
            <w:commentReference w:id="1"/><w:commentReference w:id="2"/></w:r></w:p>"#;
        let main = format!(r#"<w:document xmlns:w="{W_NS}"><w:body>{body}</w:body></w:document>"#);
        let notes = format!(r#"<w:comments xmlns:w="{W_NS}" xmlns:w14="{W14}">{THREAD}</w:comments>"#);
        let links = extensions(r#"<w15:commentEx w15:paraId="AA000002" w15:paraIdParent="AA000001"/>"#);
        let mut parts = HashMap::from([
            (MAIN.to_owned(), main.into_bytes()),
            ("word/comments.xml".to_owned(), notes.into_bytes()),
            ("word/commentsExtended.xml".to_owned(), links.into_bytes()),
        ]);
        let pane = prepare_parts(&mut parts, RevisionsMode::Markup, CommentsMode::Margin);
        assert!(!pane.enabled());
        assert!(!std::str::from_utf8(&parts[MAIN]).unwrap().contains("dcr:comment="));
    }

    #[test]
    fn markup_places_point_ranges_and_ranges_ending_after_deleted_text() {
        for before in [
            r#"<w:commentRangeStart w:id="42"/>"#,
            r#"<w:del><w:r><w:delText>Removed</w:delText></w:r></w:del>"#,
            r#"<w:r><w:tab/></w:r>"#,
        ] {
            let body = format!(
                r#"<w:p>{before}<w:commentRangeEnd w:id="42"/>
                <w:r><w:commentReference w:id="42"/><w:t>Next</w:t></w:r></w:p>"#
            );
            assert_eq!(margin_story(&body, RevisionsMode::Markup).matches("dcr:comment=").count(), 1);
        }
    }

    #[test]
    fn markup_ignores_inactive_range_ends_and_references() {
        let body = r#"<w:p><mc:AlternateContent
            xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"
            xmlns:unknown="urn:unsupported">
            <mc:Choice Requires="unknown"><w:commentRangeEnd w:id="42"/>
            <w:r><w:commentReference w:id="42"/></w:r></mc:Choice>
            <mc:Fallback><w:r><w:t>Visible</w:t><w:commentReference w:id="42"/></w:r></mc:Fallback>
            </mc:AlternateContent></w:p>"#;
        let xml = margin_story(body, RevisionsMode::Markup);
        assert_eq!(xml.matches("dcr:comment=").count(), 1);
        assert!(xml.find("Visible").unwrap() < xml.find("dcr:comment=").unwrap());
    }

    #[test]
    fn margin_highlight_can_cross_paragraphs_and_end_outside_them() {
        let xml = margin_story(
            r#"<w:p><w:commentRangeStart w:id="42"/><w:r><w:t>One</w:t></w:r></w:p>
               <w:p><w:r><w:t>Two</w:t></w:r></w:p><w:commentRangeEnd w:id="42"/>
               <w:p><w:r><w:t>Three</w:t></w:r></w:p>"#,
            RevisionsMode::Markup,
        );
        let doc = Document::parse(&xml).unwrap();
        let shaded: Vec<_> = doc.descendants().filter(|n| is_w(*n, "p"))
            .map(|p| p.descendants().any(|n| is_w(n, "shd"))).collect();
        assert_eq!(shaded, [true, true, false]);
    }

    fn margin_story(body: &str, revisions: RevisionsMode) -> String {
        let main = format!(r#"<w:document xmlns:w="{W_NS}"><w:body>{body}</w:body></w:document>"#);
        let notes = format!(r#"<w:comments xmlns:w="{W_NS}">{COMMENTS}</w:comments>"#);
        let mut parts = HashMap::from([
            (MAIN.to_owned(), main.into_bytes()),
            ("word/comments.xml".to_owned(), notes.into_bytes()),
        ]);
        prepare_parts(&mut parts, revisions, CommentsMode::Margin);
        String::from_utf8(parts.remove(MAIN).unwrap()).unwrap()
    }

    #[test]
    fn margin_range_shades_special_runs_but_not_the_reference() {
        let doc = format!(r#"<w:document xmlns:w="{W_NS}"><w:body><w:p>
            <w:commentRangeStart w:id="42"/><w:r><w:sym w:char="0041"/></w:r>
            <w:r><w:noBreakHyphen/></w:r><w:r><w:tab/></w:r><w:r><w:br/></w:r>
            <w:commentRangeEnd w:id="42"/><w:r><w:commentReference w:id="42"/></w:r>
            </w:p></w:body></w:document>"#);
        let comments = format!(r#"<w:comments xmlns:w="{W_NS}">{COMMENTS}</w:comments>"#);
        let mut parts = HashMap::from([
            (MAIN.to_owned(), doc.into_bytes()),
            ("word/comments.xml".to_owned(), comments.into_bytes()),
        ]);
        prepare_parts(&mut parts, RevisionsMode::Markup, CommentsMode::Margin);
        let doc = parse(&parts[MAIN]).unwrap();
        assert_eq!(doc.descendants().filter(|n| is_w(*n, "shd")).count(), 4);
    }

    #[test]
    fn empty_revised_paragraph_does_not_emit_change_bar() {
        let body = r#"<w:p><w:pPr><w:rPr><w:ins w:id="1" w:author="Ada"/></w:rPr></w:pPr></w:p>
                      <w:p><w:ins w:id="2" w:author="Ada"><w:r><w:t>Real edit</w:t></w:r></w:ins></w:p>"#;
        let xml = revised_xml(body, RevisionsMode::Markup);
        assert_eq!(xml.matches(r#"dcr:changed="1""#).count(), 1);
    }

    #[test]
    fn revised_heading_keeps_its_change_bar_on_a_sticky_block() {
        for shading in ["", r#"<w:shd w:val="clear" w:fill="EEDDCC"/>"#] {
            let body = format!(
                r#"<w:p><w:pPr><w:keepNext/>{shading}</w:pPr>
                <w:ins w:author="Ada"><w:r><w:t>Heading</w:t></w:r></w:ins></w:p>
                <w:p><w:r><w:t>Following text</w:t></w:r></w:p>"#
            );
            let source = typ(&body, "", RevisionsMode::Markup, CommentsMode::Hide);
            let (before, after) = source.split_once("stroke: (left: 1.25pt").unwrap();
            let args = before.rsplit_once("#block(").unwrap().1;
            assert!(args.contains("sticky: true") && !args.contains(")["), "{args}");
            let content = after.split_once(")[").unwrap().1.split_once("Heading").unwrap().0;
            if shading.is_empty() {
                assert!(!content.contains("#block("), "{content}");
            } else {
                assert!(content.contains("EEDDCC"), "{content}");
            }
        }
    }

    #[test]
    fn markup_keeps_double_lines_across_move_hyphens() {
        for hyphen in ["noBreakHyphen", "softHyphen"] {
            let body = format!(
                r#"<w:p><w:moveFrom w:author="Lin"><w:r><w:delText>Old</w:delText>
                <w:{hyphen}/><w:delText>Word</w:delText></w:r></w:moveFrom>
                <w:moveTo w:author="Lin"><w:r><w:t>New</w:t>
                <w:{hyphen}/><w:t>Word</w:t></w:r></w:moveTo></w:p>"#
            );
            let src = typ(&body, "", RevisionsMode::Markup, CommentsMode::Hide);
            assert_eq!(src.matches("#strike(offset: -0.22em").count(), 1, "{hyphen}");
            assert_eq!(src.matches("#underline(offset: 0.9pt").count(), 1, "{hyphen}");
            assert!(src.contains("Old") && src.contains("New"));
            assert_eq!(src.matches("Word").count(), 2);
        }
    }

    #[test]
    fn named_moves_use_the_same_author_color_on_both_double_lines() {
        let body = r#"<w:p>
            <w:ins w:author="Ada"><w:r><w:t>Added</w:t></w:r></w:ins>
            <w:moveFrom w:author="Lin"><w:r><w:delText>Old</w:delText></w:r></w:moveFrom>
            <w:moveTo w:author="Lin"><w:r><w:t>New</w:t></w:r></w:moveTo></w:p>"#;
        let xml = revised_xml(body, RevisionsMode::Markup);
        let doc = Document::parse(&xml).unwrap();
        let props: Vec<_> = doc.descendants().filter(|n| is_w(*n, "rPr")).collect();
        assert_eq!(props.len(), 3);
        for &pr in &props[1..] {
            assert_eq!(attr_w(child_w(pr, "color").unwrap(), "val"), Some(AUTHOR_COLORS[1].accent));
        }
        assert!(child_w(props[1], "dstrike").is_some());
        let line = child_w(props[2], "u").unwrap();
        assert_eq!(attr_w(line, "val"), Some("double"));
        assert_eq!(attr_w(line, "color"), Some(AUTHOR_COLORS[1].accent));
    }

    #[test]
    fn cell_revisions_keep_grid_positions_and_disarm_only_deleted_fields() {
        let field = r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>
            <w:r><w:instrText>PAGE</w:instrText></w:r>
            <w:r><w:fldChar w:fldCharType="separate"/></w:r>
            <w:r><w:t>7</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#;
        let body = format!(
            r#"<w:tbl><w:tr>
            <w:tc><w:tcPr><w:cellDel w:author="Ada"/></w:tcPr><w:p>{field}</w:p></w:tc>
            <w:tc><w:tcPr><w:cellIns w:author="Lin"/></w:tcPr><w:p>{field}</w:p></w:tc>
            </w:tr></w:tbl>"#
        );
        let xml = revised_xml(&body, RevisionsMode::Markup);
        let doc = Document::parse(&xml).unwrap();
        let cells: Vec<_> = doc.descendants().filter(|n| is_w(*n, "tc")).collect();
        assert_eq!(cells.len(), 2);
        for (i, &cell) in cells.iter().enumerate() {
            assert_eq!(cell.descendants().filter(|n| is_w(*n, "fldChar")).count(), i * 3);
            assert_eq!(cell.descendants().filter(|n| is_w(*n, "instrText")).count(), i);
            let text = cell.descendants().find(|n| is_w(*n, "t")).unwrap();
            assert_eq!(text.text(), Some("7"));
            let pr = child_w(text.parent_element().unwrap(), "rPr").unwrap();
            assert!(child_w(pr, ["strike", "u"][i]).is_some());
            assert_eq!(attr_w(child_w(pr, "color").unwrap(), "val"), Some(AUTHOR_COLORS[i].accent));
        }
    }

    #[test]
    fn table_edit_paints_one_row_bar_and_preserves_cell_shading() {
        let body = r#"<w:tbl><w:tblGrid><w:gridCol w:w="2400"/><w:gridCol w:w="2400"/></w:tblGrid>
            <w:tr><w:tc><w:tcPr><w:shd w:fill="AABBCC"/></w:tcPr><w:p>
            <w:ins w:author="Ada"><w:r><w:t>Added</w:t></w:r></w:ins></w:p></w:tc>
            <w:tc><w:p><w:r><w:t>Other</w:t></w:r></w:p></w:tc></w:tr>
            <w:tr><w:tc><w:p/></w:tc><w:tc><w:p/></w:tc></w:tr></w:tbl>"#;
        let xml = revised_xml(body, RevisionsMode::Markup);
        let doc = Document::parse(&xml).unwrap();
        let flags: Vec<_> = doc.descendants().filter(|n| is_w(*n, "tr")).map(has_change_bar).collect();
        assert_eq!(flags, [true, false]);
        let source = typ(body, "", RevisionsMode::Markup, CommentsMode::Hide);
        assert!(source.contains("AABBCC"));
        assert_eq!(source.matches(&row_bar_fill(36.0)).count(), 1);
        assert!(!has_change_bar_strokes(&typ(body, "", RevisionsMode::Accept, CommentsMode::Hide)));
        assert_refined_bar(body);
    }

    #[test]
    fn change_bar_post_layout_refines_width_to_word_weight() {
        assert_refined_bar(REVISIONS);
    }

    fn assert_refined_bar(body: &str) {
        let compiled = DocxToTypstCompiler::from_docx_bytes(&docx(body, "", &[]))
            .unwrap()
            .compile_with_options(&options(RevisionsMode::Markup, CommentsMode::Hide))
            .unwrap();
        let env = crate::world::SharedTypstEnv::init();
        let paged = env
            .compile_to_document(
                compiled.typst_source,
                compiled.virtual_files,
                &compiled.embedded_fonts,
                compiled.compat_mode,
                compiled.hyph_zone_pt,
            )
            .unwrap();
        fn find_refined_bar(frame: &typst::layout::Frame) -> bool {
            use typst::layout::FrameItem;
            use typst::visualize::Geometry;
            for (_, item) in frame.items() {
                match item {
                    FrameItem::Group(g) if find_refined_bar(&g.frame) => return true,
                    FrameItem::Shape(s, _) => {
                        if let Geometry::Rect(sz) = s.geometry
                            && (sz.x.to_pt() - 0.75).abs() < 0.01
                            && sz.y.to_pt() > 2.0
                        {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            false
        }
        assert!(
            find_refined_bar(&paged.pages()[0].frame),
            "post-layout pass must refine 1.25pt change bar into crisp 0.75pt bar"
        );
    }

    #[test]
    fn markup_renders_moves_with_green_double_lines_and_change_bars() {
        let body = format!(
            r#"<w:p><w:r><w:t>Unchanged paragraph.</w:t></w:r></w:p>{REVISIONS}"#
        );
        let source = typ(&body, "", RevisionsMode::Markup, CommentsMode::Hide);
        assert!(
            source.contains("#008000")
                && source.contains("#strike(offset: -0.22em, stroke: 0.5pt)[#strike(offset: -0.40em, stroke: 0.5pt)[")
                && source.contains("#underline(offset: 0.9pt, stroke: 0.5pt)[#underline(offset: 2.3pt, stroke: 0.5pt)["),
            "moveFrom/moveTo must render green double strikethrough and double underline:\n{source}"
        );
        assert_eq!(
            source.matches("stroke: (left: 1.25pt + rgb(\"#000000\"))").count(),
            1,
            "only the revised paragraph must receive a left change bar"
        );
        let engine = DirectCoreEngine::new(EnvOptions::default());
        let pdf = engine
            .compile_docx_bytes_to_pdf(
                &docx(&body, "", &[]),
                &options(RevisionsMode::Markup, CommentsMode::Hide),
            )
            .expect("All Markup with moves and change bars must compile to PDF");
        assert!(pdf.pdf.starts_with(b"%PDF-1.") && pdf.pages == 1);
    }

    #[test]
    fn ppr_change_restores_previous_alignment_on_reject_and_marks_change_bar_in_markup() {
        let body = r#"<w:p>
            <w:pPr>
              <w:jc w:val="right"/>
              <w:pPrChange w:id="9" w:author="Reviewer">
                <w:pPr><w:jc w:val="center"/></w:pPr>
              </w:pPrChange>
            </w:pPr>
            <w:r><w:t>Aligned heading</w:t></w:r>
        </w:p>"#;
        let rejected = revised_xml(body, RevisionsMode::Reject);
        assert!(rejected.contains(r#"w:val="center""#) && !rejected.contains(r#"w:val="right""#));
        let markup = typ(body, "", RevisionsMode::Markup, CommentsMode::Hide);
        assert!(markup.contains("stroke: (left: 1.25pt + rgb(\"#000000\"))"));
    }

    #[test]
    fn deleted_cell_paragraph_mark_inherits_doc_default_spacing_in_accept() {
        let styles = format!(
            r#"<w:styles xmlns:w="{W_NS}">
              <w:docDefaults><w:pPrDefault><w:pPr><w:spacing w:after="160" w:line="259" w:lineRule="auto"/></w:pPr></w:pPrDefault></w:docDefaults>
              <w:style w:type="table" w:styleId="Grid"><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr></w:style>
            </w:styles>"#
        );
        let body = r#"<w:tbl><w:tblPr><w:tblStyle w:val="Grid"/></w:tblPr>
          <w:tblGrid><w:gridCol w:w="3000"/></w:tblGrid>
          <w:tr><w:tc><w:p>
            <w:pPr><w:rPr><w:moveFrom w:id="0"/></w:rPr></w:pPr>
            <w:moveFrom w:id="1"><w:r><w:t>moved</w:t></w:r></w:moveFrom>
          </w:p></w:tc></w:tr>
          <w:tr><w:tc><w:p><w:r><w:t>kept</w:t></w:r></w:p></w:tc></w:tr>
        </w:tbl>"#;
        let doc = format!(r#"<w:document xmlns:w="{W_NS}"><w:body>{body}</w:body></w:document>"#);
        let mut parts = HashMap::from([
            (MAIN.to_owned(), doc.into_bytes()),
            ("word/styles.xml".to_owned(), styles.into_bytes()),
        ]);
        prepare_parts(&mut parts, RevisionsMode::Accept, CommentsMode::Hide);
        let out = String::from_utf8(parts.remove(MAIN).unwrap()).unwrap();
        assert!(
            out.contains(r#"dcw:after="160""#) && out.contains(r#"dcw:line="259""#),
            "deleted table cell mark must restore docDefaults spacing:\n{out}"
        );
    }

    #[test]
    fn markup_ins_del_and_comments_share_unified_author_colors() {
        let body = r#"<w:p>
            <w:ins w:id="1" w:author="First Reviewer"><w:r><w:t>AddedA </w:t></w:r></w:ins>
            <w:del w:id="2" w:author="First Reviewer"><w:r><w:delText>RemovedA </w:delText></w:r></w:del>
            <w:ins w:id="3" w:author="Second Reviewer"><w:r><w:t>AddedB </w:t></w:r></w:ins>
            <w:del w:id="4" w:author="Second Reviewer"><w:r><w:delText>RemovedB</w:delText></w:r></w:del>
            <w:commentRangeStart w:id="10"/><w:r><w:t> NoteTarget</w:t></w:r>
            <w:commentRangeEnd w:id="10"/><w:r><w:commentReference w:id="10"/></w:r>
        </w:p>"#;
        let comments = r#"<w:comment w:id="10" w:author="Second Reviewer" w:initials="SR">
            <w:p><w:r><w:t>Check second reviewer color parity.</w:t></w:r></w:p></w:comment>"#;
        let source = typ(body, comments, RevisionsMode::Markup, CommentsMode::Margin);
        // First author gets Word Red (#D13438) for both ins & del; second author gets Word Blue (#0078D4)
        // for ins, del, comment card, and pale blue highlight (#CBDDF2).
        assert!(source.contains("#D13438"));
        assert!(source.contains("#0078D4"));
        assert!(source.contains("#CBDDF2"));
    }

    #[test]
    fn markup_rtl_revisions_and_rtl_margin_comment_compile_cleanly() {
        let body = r#"<w:tbl><w:tblGrid><w:gridCol w:w="7000"/></w:tblGrid>
          <w:tr><w:tc><w:p>
            <w:pPr><w:bidi/></w:pPr>
            <w:del w:id="1" w:author="בודקת"><w:r><w:rPr><w:rtl/></w:rPr><w:delText>נוסח ישן</w:delText></w:r></w:del>
            <w:ins w:id="2" w:author="בודקת"><w:r><w:rPr><w:rtl/></w:rPr><w:t>נוסח חדש</w:t></w:r></w:ins>
            <w:commentRangeStart w:id="5"/><w:r><w:rPr><w:rtl/></w:rPr><w:t> סעיף</w:t></w:r>
            <w:commentRangeEnd w:id="5"/><w:r><w:commentReference w:id="5"/></w:r>
          </w:p></w:tc></w:tr></w:tbl>"#;
        let comments = r#"<w:comment w:id="5" w:author="בודקת" w:initials="ב">
            <w:p><w:r><w:t>הערת בדיקה בעברית לתיקון.</w:t></w:r></w:p></w:comment>"#;
        let source = typ(body, comments, RevisionsMode::Markup, CommentsMode::Margin);
        assert!(source.contains("rtl: true"));
        assert!(source.contains("#D13438"));
        let engine = DirectCoreEngine::new(EnvOptions::default());
        let pdf = engine
            .compile_docx_bytes_to_pdf(
                &docx(body, comments, &[]),
                &options(RevisionsMode::Markup, CommentsMode::Margin),
            )
            .unwrap();
        assert!(pdf.pdf.starts_with(b"%PDF-1.") && pdf.pages == 1);
    }

    #[test]
    fn format_revisions_without_comments_keep_full_scale_and_change_bar() {
        let body = format!(
            r#"<w:p>
            <w:pPr>
              <w:jc w:val="right"/>
              <w:pPrChange w:id="1" w:author="Formatter" w:date="2026-11-12T08:15:00Z">
                <w:pPr><w:jc w:val="left"/></w:pPr>
              </w:pPrChange>
            </w:pPr>
            <w:r>
              <w:rPr>
                <w:b/>
                <w:rPrChange w:id="2" w:author="Formatter" w:date="2026-11-12T08:15:00Z">
                  <w:rPr><w:i/></w:rPr>
                </w:rPrChange>
              </w:rPr>
              <w:t>UniqueStyledSentence</w:t>
            </w:r>
        </w:p>{REVISIONS}"#
        );

        // 1) Zero comments in document: margin pane must stay closed, no 0.795x scaling.
        let doc_xml = format!(r#"<w:document xmlns:w="{W_NS}"><w:body>{body}<w:sectPr/></w:body></w:document>"#);
        let mut parts = HashMap::from([(MAIN.to_owned(), doc_xml.clone().into_bytes())]);
        let margin = prepare_parts(&mut parts, RevisionsMode::Markup, CommentsMode::Margin);
        assert!(!margin.enabled());
        assert!(!margin.has_comment_cards());
        assert!(margin.preamble().is_none());

        // 2) Orphan comments.xml (unreferenced in document.xml) must also keep margin closed.
        let orphan_comments = format!(r#"<w:comments xmlns:w="{W_NS}">{COMMENTS}</w:comments>"#);
        let mut orphan_parts = HashMap::from([
            (MAIN.to_owned(), doc_xml.into_bytes()),
            ("word/comments.xml".to_owned(), orphan_comments.into_bytes()),
        ]);
        let orphan_margin =
            prepare_parts(&mut orphan_parts, RevisionsMode::Markup, CommentsMode::Margin);
        assert!(!orphan_margin.enabled());

        let bytes = docx(&body, "", &[]);
        let compiled = DocxToTypstCompiler::from_docx_bytes(&bytes)
            .unwrap()
            .compile_with_options(&options(RevisionsMode::Markup, CommentsMode::Margin))
            .unwrap();
        let src = &compiled.typst_source;
        assert!(!has_margin_pane_markers(src));
        assert!(!src.contains("dc-review-margin"));
        assert!(!src.contains("kind: \"format\""));
        assert!(src.contains("stroke: (left: 1.25pt + rgb(\"#000000\"))"));
        assert_eq!(src.matches("UniqueStyledSentence").count(), 1);

        // Verify post-layout document is NOT scaled down by scale_margin_pages.
        let env = crate::world::SharedTypstEnv::init();
        let paged = env
            .compile_to_document(
                compiled.typst_source,
                compiled.virtual_files,
                &compiled.embedded_fonts,
                compiled.compat_mode,
                compiled.hyph_zone_pt,
            )
            .unwrap();
        assert_eq!(paged.pages().len(), 1);
        let page = &paged.pages()[0];
        let has_scaled_group = page.frame.items().any(|(_, item)| match item {
            typst::layout::FrameItem::Group(g) => g.transform.sx.get() < 0.99,
            _ => false,
        });
        assert!(
            !has_scaled_group,
            "tracking without comments must NOT compress the page"
        );
    }

    #[test]
    fn comments_with_format_revisions_emit_balloons_and_scale_pages() {
        let body = format!(
            r#"{REVISIONS}{RANGE}
        <w:p>
            <w:pPr>
              <w:jc w:val="right"/>
              <w:pPrChange w:id="1" w:author="Formatter" w:date="2026-11-12T08:15:00Z">
                <w:pPr><w:jc w:val="left"/></w:pPr>
              </w:pPrChange>
            </w:pPr>
            <w:r>
              <w:rPr>
                <w:b/>
                <w:rPrChange w:id="2" w:author="Formatter" w:date="2026-11-12T08:15:00Z">
                  <w:rPr><w:i/></w:rPr>
                </w:rPrChange>
              </w:rPr>
              <w:t>UniqueStyledSentence</w:t>
            </w:r>
        </w:p>
        <w:p>
            <w:r>
              <w:rPr>
                <w:lang w:val="en-US"/>
                <w:rPrChange w:id="3" w:author="Noise" w:date="2026-11-12T08:16:00Z">
                  <w:rPr><w:lang w:val="ru-RU"/></w:rPr>
                </w:rPrChange>
              </w:rPr>
              <w:t>LanguageOnlyChange</w:t>
            </w:r>
        </w:p>"#
        );
        let margin_markup = typ(&body, COMMENTS, RevisionsMode::Markup, CommentsMode::Margin);
        assert!(has_margin_pane_markers(&margin_markup));
        assert!(margin_markup.contains("kind: \"comment\""));
        assert!(!margin_markup.contains("kind: \"format\""));
        assert_eq!(margin_markup.matches("#dc-review-anchor(1)").count(), 1);
        assert!(margin_markup.contains("#strike[#text("));
        assert!(!margin_markup.contains("Deleted:"));
        assert_eq!(margin_markup.matches("UniqueStyledSentence").count(), 1);

        let hide_markup = typ(&body, COMMENTS, RevisionsMode::Markup, CommentsMode::Hide);
        assert!(!hide_markup.contains("kind: \"format\""));
        assert!(!hide_markup.contains("dc-review-margin"));

        let accept_margin = typ(&body, COMMENTS, RevisionsMode::Accept, CommentsMode::Margin);
        assert!(!accept_margin.contains("kind: \"format\""));
        assert!(accept_margin.contains("kind: \"comment\""));

        let engine = DirectCoreEngine::new(EnvOptions::default());
        let pdf = engine
            .compile_docx_bytes_to_pdf(
                &docx(&body, COMMENTS, &[]),
                &options(RevisionsMode::Markup, CommentsMode::Margin),
            )
            .unwrap();
        assert_eq!(pdf.pages, 1);
    }

    #[test]
    fn formatting_pane_is_opt_in_and_anchored_to_the_first_changed_run() {
        let body = r#"<w:p><w:r><w:t>Start</w:t></w:r>
            <w:r><w:rPr><w:b/><w:rPrChange w:id="1" w:author="Alice">
                <w:rPr><w:b w:val="0"/></w:rPr></w:rPrChange></w:rPr><w:t>Styled</w:t></w:r>
            <w:r><w:rPr><w:b/><w:rPrChange w:id="2" w:author="Alice">
                <w:rPr><w:b w:val="0"/></w:rPr></w:rPrChange></w:rPr><w:t>Next</w:t></w:r>
            <w:r><w:t>End</w:t></w:r></w:p>"#;
        let mode = RevisionsMode::MarkupWithFormatting;
        let source = typ(body, "", mode, CommentsMode::Hide);
        assert!(has_margin_pane_markers(&source));
        assert_eq!(source.matches("kind: \"format\"").count(), 1);
        assert_eq!(source.matches("Styled").count(), 1);
        let anchor = source.find("#dc-review-anchor(1)").unwrap();
        assert!(source.find("Start").unwrap() < anchor && anchor < source.find("Styled").unwrap());
        let plain = typ("<w:p><w:r><w:t>Text</w:t></w:r></w:p>", "", mode, CommentsMode::Hide);
        assert!(!has_margin_pane_markers(&plain));
        for mode in [RevisionsMode::Accept, RevisionsMode::Reject, RevisionsMode::Markup] {
            assert!(!has_margin_pane_markers(&typ(body, "", mode, CommentsMode::Hide)));
        }
    }

    #[test]
    fn format_balloons_attribute_each_change_to_its_author() {
        let body = format!(
            r#"{RANGE}<w:p>
              <w:pPr><w:jc w:val="right"/><w:pPrChange w:id="1" w:author="First">
                <w:pPr><w:jc w:val="left"/></w:pPr>
              </w:pPrChange></w:pPr>
              <w:r><w:rPr><w:b/><w:rPrChange w:id="2" w:author="Second">
                <w:rPr/>
              </w:rPrChange></w:rPr><w:t>Text</w:t></w:r>
            </w:p>"#
        );
        let source = typ(&body, COMMENTS, RevisionsMode::Markup, CommentsMode::Margin);
        assert!(source.contains("kind: \"comment\""));
        assert!(!source.contains("kind: \"format\""));
        let doc_xml = format!(r#"<w:document xmlns:w="{W_NS}"><w:body>{body}</w:body></w:document>"#);
        let parsed = Document::parse(&doc_xml).unwrap();
        let p_node = parsed
            .descendants()
            .find(|n| is_w(*n, "p") && n.descendants().any(|t| t.text() == Some("Text")))
            .unwrap();
        let groups = collect_paragraph_format_changes(p_node, false);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].author, "First");
        assert!(groups[0].descriptions.contains(&"Align Right".to_owned()));
        assert_eq!(groups[1].author, "Second");
        assert!(groups[1].descriptions.contains(&"Bold".to_owned()));
        let pdf = DirectCoreEngine::new(EnvOptions::default())
            .compile_docx_bytes_to_pdf(
                &docx(&body, COMMENTS, &[]),
                &options(RevisionsMode::Markup, CommentsMode::Margin),
            )
            .unwrap();
        assert_eq!(pdf.pages, 1);
    }

    #[test]
    fn rejecting_table_grid_changes_restores_previous_columns() {
        let body = r#"<w:tbl>
          <w:tblGrid><w:gridCol w:w="3200"/>
            <w:tblGridChange w:id="1" w:author="Reviewer">
              <old:tblGrid xmlns:old="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
                <old:gridCol old:w="1200"/><old:gridCol old:w="1800"/>
              </old:tblGrid>
            </w:tblGridChange>
          </w:tblGrid>
          <w:tr><w:tc><w:p><w:r><w:t>Current text</w:t></w:r></w:p></w:tc></w:tr>
        </w:tbl>"#;
        for (mode, widths) in [
            (RevisionsMode::Accept, vec!["3200"]),
            (RevisionsMode::Markup, vec!["3200"]),
            (RevisionsMode::Reject, vec!["1200", "1800"]),
        ] {
            let xml = revised_xml(body, mode);
            let doc = roxmltree::Document::parse(&xml).unwrap();
            let grid = doc.descendants().find(|n| is_w(*n, "tblGrid")).unwrap();
            assert_eq!(
                grid.children().filter(|n| is_w(*n, "gridCol"))
                    .filter_map(|n| attr_w(n, "w")).collect::<Vec<_>>(),
                widths,
            );
        }
    }

    #[test]
    fn margin_comment_highlight_uses_author_tint_and_no_cyrillic_ui_labels() {
        let source = typ(RANGE, COMMENTS, RevisionsMode::Markup, CommentsMode::Margin);
        assert!(source.contains("rgb(\"#F7C6D0\")"), "first author highlight tint must be pale red");
        assert!(!source.contains("#dc-review-bracket("), "margin comments must not inject fixed-height inline brackets");
        assert!(source.contains("2026-11-05 10:11"), "ISO timestamp must be formatted compactly");
        assert!(!source.contains("2026-11-05T10:11:12Z"));
        assert!(!source.contains("[Решено]"), "margin template must not hardcode Russian resolved label");
        assert!(!source.contains("\"Комментарии\""), "margin overflow heading must be neutral English");
        assert!(source.contains("[Resolved]"));
        assert!(source.contains("\"Comments\""));
    }

    #[test]
    fn markup_uses_the_balloon_style_for_heading_and_text_size() {
        let styles = format!(
            r#"<w:styles xmlns:w="{W_NS}">
            <w:style w:type="paragraph" w:styleId="CustomBalloon">
            <w:name w:val="Balloon Text"/>
            <w:rPr><w:rFonts w:ascii="Arial"/><w:sz w:val="21"/></w:rPr>
            </w:style></w:styles>"#
        );
        let bytes = docx(RANGE, COMMENTS, &[("word/styles.xml", &styles)]);
        let opts = options(RevisionsMode::Markup, CommentsMode::Margin);
        let compiled = DocxToTypstCompiler::from_docx_bytes(&bytes).unwrap()
            .compile_with_options(&opts).unwrap();
        let source = compiled.typst_source;
        assert!(source.contains("dc-review-size = 10.50pt"));
        assert!(source.contains("dc-review-label-font = \"Arial\""));
        assert!(source.contains("fill: rgb(\"#F8DCDD\")"));
        let engine = DirectCoreEngine::new(EnvOptions::default());
        let output = engine.compile_docx_bytes_to_pdf(&bytes, &opts).unwrap();
        assert_eq!(output.pages, 1);
    }

    #[test]
    fn margin_dense_twelve_comments_fit_single_page_without_overflow() {
        let mut body = String::new();
        let mut comments = String::new();
        for i in 1..=12 {
            let author = match i % 3 {
                1 => "Author One",
                2 => "Author Two",
                _ => "Author Three",
            };
            body.push_str(&format!(
                r#"<w:p><w:commentRangeStart w:id="{i}"/><w:r><w:t>Dense clause {i} text.</w:t></w:r><w:commentRangeEnd w:id="{i}"/><w:r><w:commentReference w:id="{i}"/></w:r></w:p>"#
            ));
            comments.push_str(&format!(
                r#"<w:comment w:id="{i}" w:author="{author}" w:date="2026-11-12T10:{i:02}:00Z"><w:p><w:r><w:t>Compact note number {i} verifying tight packing.</w:t></w:r></w:p></w:comment>"#
            ));
        }
        let engine = DirectCoreEngine::new(EnvOptions::default());
        let pdf = engine
            .compile_docx_bytes_to_pdf(
                &docx(&body, &comments, &[]),
                &options(RevisionsMode::Markup, CommentsMode::Margin),
            )
            .unwrap();
        assert_eq!(pdf.pages, 1, "12 dense margin comments must fit on 1 page without overflow");
    }

    #[test]
    fn margin_threads_keep_distinct_reply_author_colors_and_match_first_para_id() {
        let body = r#"<w:p>
            <w:commentRangeStart w:id="1"/><w:r><w:t>Threaded target</w:t></w:r>
            <w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r>
            <w:r><w:commentReference w:id="2"/></w:r>
        </w:p>"#;
        let comments = format!(
            r#"<w:comments xmlns:w="{W_NS}" xmlns:w14="{W14}">
              <w:comment w:id="1" w:author="Root Author" w:initials="RA">
                <w:p w14:paraId="AAAA0001"><w:r><w:t>First paragraph</w:t></w:r></w:p>
                <w:p w14:paraId="AAAA0002"><w:r><w:t>Second paragraph</w:t></w:r></w:p>
              </w:comment>
              <w:comment w:id="2" w:author="Reply Author" w:initials="RP">
                <w:p w14:paraId="BBBB0001"><w:r><w:t>Reply referencing first paraId</w:t></w:r></w:p>
              </w:comment>
            </w:comments>"#
        );
        // Reply links to first paraId (AAAA0001) instead of last.
        let extra = extensions(r#"<w15:commentEx w15:paraId="BBBB0001" w15:paraIdParent="AAAA0001" w15:done="0"/>"#);
        let doc = format!(
            r#"<w:document xmlns:w="{W_NS}"><w:body>{body}<w:sectPr/></w:body></w:document>"#
        );
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, part) in [
            ("word/document.xml", doc.as_str()),
            ("word/comments.xml", comments.as_str()),
            ("word/commentsExtended.xml", extra.as_str()),
        ] {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(part.as_bytes()).unwrap();
        }
        let bytes = zip.finish().unwrap().into_inner();
        let source = DocxToTypstCompiler::from_docx_bytes(&bytes)
            .unwrap()
            .compile_with_options(&options(RevisionsMode::Markup, CommentsMode::Margin))
            .unwrap()
            .typst_source;
        assert_eq!(source.matches("#dc-review-anchor(1)").count(), 1);
        assert!(source.contains("color: rgb(\"#D13438\")"));
        assert!(source.contains("color: rgb(\"#0078D4\")"));
        assert!(!source.contains("#dc-review-anchor(2)"));
        assert!(source.contains("number: 1, thread-len: 2"));
        assert!(source.contains("number: 2, thread-len: 1"));
        assert_eq!(source.matches("Reply referencing first paraId").count(), 1);
        let pdf = DirectCoreEngine::new(EnvOptions::default())
            .compile_docx_bytes_to_pdf(&bytes, &options(RevisionsMode::Markup, CommentsMode::Margin))
            .unwrap();
        assert_eq!(pdf.pages, 1);
    }

    #[test]
    fn margin_anchor_survives_style_vanish_and_field_instructions() {
        let styles = format!(
            r#"<w:styles xmlns:w="{W_NS}">
              <w:style w:type="character" w:styleId="CommentReference">
                <w:rPr><w:vanish/></w:rPr>
              </w:style>
            </w:styles>"#
        );
        let body = r#"<w:p>
            <w:r><w:fldChar w:fldCharType="begin"/></w:r>
            <w:r><w:instrText> REF _Ref1 </w:instrText><w:commentReference w:id="42"/></w:r>
            <w:r><w:fldChar w:fldCharType="separate"/></w:r>
            <w:r><w:t>Target</w:t></w:r>
            <w:r><w:fldChar w:fldCharType="end"/></w:r>
            <w:r><w:rPr><w:rStyle w:val="CommentReference"/></w:rPr><w:commentReference w:id="43"/></w:r>
        </w:p>"#;
        let comments = format!(
            r#"{COMMENTS}<w:comment w:id="43" w:author="Second" w:initials="SE">
            <w:p><w:r><w:t>Second note</w:t></w:r></w:p></w:comment>"#
        );
        let bytes = docx(body, &comments, &[("word/styles.xml", styles.as_str())]);
        let source = DocxToTypstCompiler::from_docx_bytes(&bytes)
            .unwrap()
            .compile_with_options(&options(RevisionsMode::Markup, CommentsMode::Margin))
            .unwrap()
            .typst_source;
        assert!(source.contains("#dc-review-anchor(1)"));
        assert!(source.contains("#dc-review-anchor(2)"));
    }

    #[test]
    fn margin_range_end_outside_paragraph_and_vanished_reference_still_render() {
        let body = r#"<w:p>
            <w:commentRangeStart w:id="1"/>
            <w:r><w:t>Body text before body-level range end.</w:t></w:r>
          </w:p>
          <w:commentRangeEnd w:id="1"/>
          <w:p>
            <w:commentRangeStart w:id="2"/>
            <w:r><w:t>Vanished ref target</w:t></w:r>
            <w:commentRangeEnd w:id="2"/>
            <w:r><w:rPr><w:vanish/></w:rPr><w:commentReference w:id="2"/></w:r>
          </w:p>"#;
        let comments = r#"
            <w:comment w:id="1" w:author="Alpha"><w:p><w:r><w:t>Orphan range end note</w:t></w:r></w:p></w:comment>
            <w:comment w:id="2" w:author="Beta"><w:p><w:r><w:t>Vanished ref note</w:t></w:r></w:p></w:comment>"#;
        let source = typ(body, comments, RevisionsMode::Markup, CommentsMode::Margin);
        assert!(source.contains("#dc-review-anchor(1)"));
        assert!(source.contains("#dc-review-anchor(2)"));
        let engine = DirectCoreEngine::new(EnvOptions::default());
        let pdf = engine
            .compile_docx_bytes_to_pdf(
                &docx(body, comments, &[]),
                &options(RevisionsMode::Markup, CommentsMode::Margin),
            )
            .unwrap();
        assert_eq!(pdf.pages, 1);
    }

    #[test]
    fn empty_comment_paragraphs_keep_their_original_pagination() {
        let env = crate::world::SharedTypstEnv::init();
        for anchor in [
            r#"<w:r><w:rPr><w:vanish/></w:rPr><w:commentReference w:id="42"/></w:r>"#,
            r#"<w:commentRangeStart w:id="42"/><w:commentRangeEnd w:id="42"/>"#,
        ] {
            let body = format!(
                r#"<w:p><w:r><w:t>Unannotated page</w:t></w:r></w:p>
                <w:p><w:pPr><w:pageBreakBefore/><w:spacing w:line="20" w:lineRule="exact"/></w:pPr>
                {anchor}</w:p>
                <w:p><w:r><w:t>Annotated page</w:t></w:r></w:p>"#
            );
            let bytes = docx(&body, COMMENTS, &[]);
            let compiled = DocxToTypstCompiler::from_docx_bytes(&bytes)
                .unwrap()
                .compile_with_options(&options(RevisionsMode::Markup, CommentsMode::Margin))
                .unwrap();
            assert!(!compiled.typst_source.contains('\u{2060}'));

            let paged = env
                .compile_to_document(
                    compiled.typst_source,
                    compiled.virtual_files,
                    &compiled.embedded_fonts,
                    compiled.compat_mode,
                    compiled.hyph_zone_pt,
                )
                .unwrap();
            assert_eq!(paged.pages().len(), 2);
            assert!(!has_pane_fill(&paged.pages()[0].frame));
            assert!(!has_pane_fill(&paged.pages()[1].frame));

            let unannotated = docx(&body.replace(anchor, ""), "", &[]);
            let plain = DirectCoreEngine::new(EnvOptions::default())
                .compile_docx_bytes_to_pdf(
                    &unannotated,
                    &options(RevisionsMode::Markup, CommentsMode::Margin),
                )
                .unwrap();
            assert_eq!(paged.pages().len(), plain.pages);
        }
    }

    #[test]
    fn margin_point_comment_without_text_omits_collapsed_brackets() {
        let body = r#"<w:p>
            <w:r><w:t>Anchor point here</w:t></w:r>
            <w:commentRangeStart w:id="42"/><w:commentRangeEnd w:id="42"/>
            <w:r><w:commentReference w:id="42"/></w:r>
        </w:p>"#;
        let source = typ(body, COMMENTS, RevisionsMode::Markup, CommentsMode::Margin);
        assert!(source.contains("#dc-review-anchor(1)"));
        assert!(!source.contains("#dc-review-bracket("));
    }

    #[test]
    fn default_accept_hide_mode_ignores_comments_and_format_balloons() {
        let body = format!("{REVISIONS}{RANGE}{FORMATTING}");
        let source = typ(&body, COMMENTS, RevisionsMode::Accept, CommentsMode::Hide);
        assert!(!source.contains("dc-review"));
        assert!(!source.contains("dc-margin-pane"));
        assert!(!source.contains("Check paragraph one."));
        assert!(source.contains("Inserted") && !source.contains("Deleted"));
    }
}
