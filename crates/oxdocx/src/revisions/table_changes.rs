//! Word table revision properties and vertical-merge geometry.

use std::collections::HashMap;

use roxmltree::{Document, Node};

use super::{Edits, RevisionsMode, apply_edits, insert_children, opening_end};
use crate::xml_util::{W_NS, attr_w, child_w, int_attr, is_w, structural_children};

pub(super) fn previous_properties<'a, 'input>(node: Node<'a, 'input>) -> Option<Node<'a, 'input>> {
    let (properties, change) = match node.tag_name().name() {
        "tblPr" => ("tblPr", "tblPrChange"),
        "tblPrEx" => ("tblPrEx", "tblPrExChange"),
        "tblGrid" => ("tblGrid", "tblGridChange"),
        "trPr" => ("trPr", "trPrChange"),
        "tcPr" => ("tcPr", "tcPrChange"),
        _ => return None,
    };
    child_w(child_w(node, change)?, properties)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Merge {
    Continue,
    Restart,
}

impl Merge {
    fn tracked(value: &str) -> Option<Self> {
        match value {
            "cont" => Some(Self::Continue),
            "rest" => Some(Self::Restart),
            _ => None,
        }
    }

    fn ordinary(node: Node) -> Option<Self> {
        match attr_w(node, "val").unwrap_or("continue") {
            "continue" => Some(Self::Continue),
            "restart" => Some(Self::Restart),
            _ => None,
        }
    }

    fn xml(self) -> String {
        let value = match self {
            Self::Continue => "continue",
            Self::Restart => "restart",
        };
        format!(r#"<dcw:vMerge xmlns:dcw="{W_NS}" dcw:val="{value}"/>"#)
    }
}

/// A merge is one formatting change, even when its owner contains several
/// paragraphs and every continuation has its own revision identifier.
pub(super) fn merge_label<'a, 'input>(
    paragraph: Node<'a, 'input>,
) -> Option<(Node<'a, 'input>, &'static str)> {
    let cell = paragraph.parent_element().filter(|n| is_w(*n, "tc"))?;
    let change = child_w(child_w(cell, "tcPr")?, "cellMerge")?;
    if child_w(cell, "p")? != paragraph {
        return None;
    }
    let current = attr_w(change, "vMerge").and_then(Merge::tracked);
    let original = attr_w(change, "vMergeOrig").and_then(Merge::tracked);
    match (current, original) {
        (Some(Merge::Restart), None) => Some((change, "Merged cells")),
        (None, Some(Merge::Restart)) => Some((change, "Split cells")),
        _ => None,
    }
}

fn set_merge(xml: &str, cell: Node, value: Option<Merge>, edits: &mut Edits) {
    if let Some(props) = child_w(cell, "tcPr") {
        if let Some(old) = child_w(props, "vMerge") {
            if value != Merge::ordinary(old) {
                edits.push((old.range(), value.map_or_else(String::new, Merge::xml)));
            }
        } else if let Some(value) = value {
            let merge = value.xml();
            let next = props.children().filter(Node::is_element).find(|n| {
                !["cnfStyle", "tcW", "gridSpan", "hMerge"]
                    .iter()
                    .any(|name| is_w(*n, name))
            });
            if let Some(next) = next {
                let at = next.range().start;
                edits.push((at..at, merge));
            } else {
                edits.push(insert_children(xml, props, &merge));
            }
        }
    } else if let Some(value) = value {
        let props = format!(r#"<dcw:tcPr xmlns:dcw="{W_NS}">{}</dcw:tcPr>"#, value.xml());
        let at = opening_end(xml, cell.range().start);
        if xml.as_bytes()[at - 2] == b'/' {
            edits.push(insert_children(xml, cell, &props));
        } else {
            edits.push((at..at, props));
        }
    }
}

fn merge_edits(xml: &str, root: Node, mode: RevisionsMode) -> Edits {
    let mut updates = HashMap::new();
    for table in root.descendants().filter(|n| is_w(*n, "tbl")) {
        let mut previous_unmerged = HashMap::<_, Node>::new();
        for row in structural_children(table).filter(|n| is_w(*n, "tr")) {
            let mut current_unmerged = HashMap::new();
            let mut col = int_attr(
                child_w(row, "trPr").and_then(|p| child_w(p, "gridBefore")),
                "val",
            )
            .unwrap_or(0)
            .max(0);
            for cell in structural_children(row).filter(|n| is_w(*n, "tc")) {
                let props = child_w(cell, "tcPr");
                let span = int_attr(props.and_then(|p| child_w(p, "gridSpan")), "val")
                    .unwrap_or(1)
                    .max(1);
                let slot = (col, span);
                col = col.saturating_add(span);
                let ordinary = props.and_then(|p| child_w(p, "vMerge"));
                let change = props.and_then(|p| child_w(p, "cellMerge"));
                let mut is_unmerged = ordinary.is_none();
                if let Some(change) = change {
                    let tracked = if mode == RevisionsMode::Reject {
                        let original = attr_w(change, "vMergeOrig");
                        if original.is_some_and(|value| Merge::tracked(value).is_none()) {
                            continue;
                        }
                        original.and_then(Merge::tracked)
                    } else {
                        ordinary
                            .and_then(Merge::ordinary)
                            .or_else(|| attr_w(change, "vMerge").and_then(Merge::tracked))
                    };
                    updates.insert(cell.id(), (cell, tracked));
                    is_unmerged = tracked.is_none();
                    // A revision can create a continuation below a cell without
                    // an explicit restart. Only the same grid span can own it.
                    if tracked == Some(Merge::Continue)
                        && let Some(&above) = previous_unmerged.get(&slot)
                    {
                        updates.insert(above.id(), (above, Some(Merge::Restart)));
                    }
                }
                if is_unmerged && props.is_none_or(|p| child_w(p, "hMerge").is_none()) {
                    current_unmerged.insert(slot, cell);
                }
            }
            previous_unmerged = current_unmerged;
        }
    }
    let mut edits = Vec::with_capacity(updates.len());
    for (_, (cell, value)) in updates {
        set_merge(xml, cell, value, &mut edits);
    }
    edits
}

pub(super) fn normalize_merges(xml: String, mode: RevisionsMode) -> String {
    if !xml.contains("cellMerge") {
        return xml;
    }
    let Ok(doc) = Document::parse(&xml) else {
        return xml;
    };
    let edits = merge_edits(&xml, doc.root_element(), mode);
    if edits.is_empty() {
        xml
    } else {
        apply_edits(&xml, edits)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{CommentsMode, MAIN, prepare_parts};
    use super::*;

    fn process(body: &str, mode: RevisionsMode) -> String {
        let doc = format!(r#"<w:document xmlns:w="{W_NS}"><w:body>{body}</w:body></w:document>"#);
        let mut parts = HashMap::from([(MAIN.to_owned(), doc.into_bytes())]);
        prepare_parts(&mut parts, mode, CommentsMode::Hide);
        String::from_utf8(parts.remove(MAIN).unwrap()).unwrap()
    }

    #[test]
    fn table_revisions_select_rows_cells_and_property_snapshots_together() {
        let body = r#"<w:tbl>
          <w:tblPr><w:tblW w:w="4200"/><w:tblPrChange w:id="1"><w:tblPr><w:tblW w:w="4000"/></w:tblPr></w:tblPrChange></w:tblPr>
          <w:tblGrid><w:gridCol w:w="2200"/><w:gridCol w:w="2000"/><w:tblGridChange w:id="2"><w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid></w:tblGridChange></w:tblGrid>
          <w:tr><w:tblPrEx><w:tblW w:w="4200"/><w:tblPrExChange w:id="3"><w:tblPrEx><w:tblW w:w="4000"/></w:tblPrEx></w:tblPrExChange></w:tblPrEx>
            <w:trPr><w:trHeight w:val="440"/><w:trPrChange w:id="4"><w:trPr><w:trHeight w:val="400"/></w:trPr></w:trPrChange></w:trPr>
            <w:tc><w:tcPr><w:tcW w:w="2200"/><w:tcPrChange w:id="5"><w:tcPr><w:tcW w:w="2000"/></w:tcPr></w:tcPrChange></w:tcPr><w:p><w:r><w:t>Kept</w:t></w:r></w:p></w:tc>
            <w:tc><w:tcPr><w:cellDel w:id="6"/></w:tcPr><w:p><w:r><w:t>Old cell</w:t></w:r></w:p></w:tc>
            <w:tc><w:tcPr><w:cellIns w:id="7"/></w:tcPr><w:p><w:r><w:t>New cell</w:t></w:r></w:p></w:tc>
          </w:tr>
          <w:tr><w:trPr><w:del w:id="8"/></w:trPr><w:tc><w:p><w:r><w:t>Old row</w:t></w:r></w:p></w:tc></w:tr>
          <w:tr><w:trPr><w:ins w:id="9"/></w:trPr><w:tc><w:p><w:r><w:t>New row</w:t></w:r></w:p></w:tc></w:tr>
        </w:tbl>"#;
        for (mode, text, values) in [
            (
                RevisionsMode::Accept,
                vec!["Kept", "New cell", "New row"],
                ["4200", "2200", "4200", "440", "2200"],
            ),
            (
                RevisionsMode::Reject,
                vec!["Kept", "Old cell", "Old row"],
                ["4000", "2000", "4000", "400", "2000"],
            ),
            (
                RevisionsMode::Markup,
                vec!["Kept", "Old cell", "New cell", "Old row", "New row"],
                ["4200", "2200", "4200", "440", "2200"],
            ),
        ] {
            let xml = process(body, mode);
            let doc = Document::parse(&xml).unwrap();
            let table = doc.descendants().find(|n| is_w(*n, "tbl")).unwrap();
            let row = child_w(table, "tr").unwrap();
            let cell = child_w(row, "tc").unwrap();
            let read = |parent, props, name, attr| {
                attr_w(
                    child_w(child_w(parent, props).unwrap(), name).unwrap(),
                    attr,
                )
                .unwrap()
            };
            assert_eq!(
                [
                    read(table, "tblPr", "tblW", "w"),
                    read(table, "tblGrid", "gridCol", "w"),
                    read(row, "tblPrEx", "tblW", "w"),
                    read(row, "trPr", "trHeight", "val"),
                    read(cell, "tcPr", "tcW", "w"),
                ],
                values
            );
            assert_eq!(
                table
                    .descendants()
                    .filter(|n| is_w(*n, "t"))
                    .filter_map(|n| n.text())
                    .collect::<Vec<_>>(),
                text
            );
        }
    }

    #[test]
    fn vertical_merge_uses_current_and_original_state_after_row_selection() {
        let body = r#"<w:tbl>
          <w:tr><w:tc><w:p><w:r><w:t>Owner</w:t></w:r></w:p></w:tc></w:tr>
          <w:tr><w:trPr><w:del w:id="1"/></w:trPr><w:tc><w:p/></w:tc></w:tr>
          <w:tr><w:tc><w:tcPr><w:vMerge/><w:cellMerge w:id="2" w:vMerge="cont"/></w:tcPr><w:p><w:r><w:t>Added to merge</w:t></w:r></w:p></w:tc></w:tr>
          <w:tr><w:tc><w:tcPr><w:cellMerge w:id="3" w:vMergeOrig="cont"/></w:tcPr><w:p><w:r><w:t>Former continuation</w:t></w:r></w:p></w:tc></w:tr>
        </w:tbl>"#;
        for (mode, expected) in [
            (
                RevisionsMode::Accept,
                vec![Some("restart"), Some("continue"), None],
            ),
            (
                RevisionsMode::Reject,
                vec![None, None, Some("restart"), Some("continue")],
            ),
            (
                RevisionsMode::Markup,
                vec![None, Some("restart"), Some("continue"), None],
            ),
        ] {
            let xml = process(body, mode);
            let doc = Document::parse(&xml).unwrap();
            let actual: Vec<_> = doc
                .descendants()
                .filter(|n| is_w(*n, "tc"))
                .map(|n| {
                    let merge = child_w(child_w(n, "tcPr")?, "vMerge")?;
                    Some(attr_w(merge, "val").unwrap_or("continue"))
                })
                .collect();
            assert_eq!(actual, expected);
        }
    }
}
