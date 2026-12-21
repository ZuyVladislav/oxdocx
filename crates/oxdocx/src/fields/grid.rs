use super::formula::{Address, Reference};
use super::story::hidden;
use crate::xml_util::{attr_w, child_w, is_w};
use roxmltree::{Node, NodeId};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

struct Cell<'a> {
    columns: Range<usize>,
    value_at: Node<'a, 'a>,
}

pub(super) struct Table<'a> {
    rows: Vec<Vec<Cell<'a>>>,
    positions: HashMap<NodeId, (Address, usize)>,
}

fn table_children<'a>(node: Node<'a, 'a>, local: &str, found: &mut Vec<Node<'a, 'a>>) {
    for child in node.children().filter(|n| n.is_element()) {
        if is_w(child, local) {
            found.push(child);
        } else if crate::xml_util::is_ns(child, crate::xml_util::MC_NS, "AlternateContent") {
            if let Some(branch) = crate::xml_util::alternate_content_branch(child) {
                table_children(branch, local, found);
            }
        } else if ["sdt", "sdtContent", "customXml", "ins", "moveTo"]
            .iter()
            .any(|wrapper| is_w(child, wrapper))
        {
            table_children(child, local, found);
        }
    }
}

fn grid_number(node: Node<'_, '_>, property: &str, default: usize) -> usize {
    child_w(node, property)
        .and_then(|n| attr_w(n, "val"))
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

impl<'a> Table<'a> {
    pub fn read(node: Node<'a, 'a>) -> Self {
        let mut rows: Vec<Vec<Cell<'a>>> = Vec::new();
        let mut positions = HashMap::new();
        let mut table_rows = Vec::new();
        table_children(node, "tr", &mut table_rows);
        for tr in table_rows {
            let row_properties = child_w(tr, "trPr");
            if row_properties.and_then(|n| child_w(n, "del")).is_some() {
                continue;
            }
            let row = rows.len();
            let mut col = row_properties.map_or(0, |n| grid_number(n, "gridBefore", 0));
            let mut table_cells = Vec::new();
            table_children(tr, "tc", &mut table_cells);
            let mut cells = Vec::new();
            for tc in table_cells {
                let properties = child_w(tc, "tcPr");
                let span = properties
                    .map_or(1, |n| grid_number(n, "gridSpan", 1))
                    .max(1);
                let next_col = col.saturating_add(span);
                let columns = col..next_col;
                let merge = properties.and_then(|n| child_w(n, "vMerge"));
                let continuation = merge.is_some_and(|m| attr_w(m, "val") != Some("restart"));
                let value_at = if continuation {
                    rows.last()
                        .and_then(|previous| previous.iter().find(|cell| cell.columns == columns))
                        .map_or(tc, |cell| cell.value_at)
                } else {
                    tc
                };
                positions.insert(tc.id(), (Address { row, col }, next_col));
                cells.push(Cell { columns, value_at });
                col = next_col;
            }
            rows.push(cells);
        }
        Self { rows, positions }
    }

    pub fn referenced(&self, owner: NodeId, reference: Reference) -> Option<Vec<Node<'a, 'a>>> {
        let (cell, next_column) = *self.positions.get(&owner)?;
        let (rows, cols) = match reference {
            Reference::Above => (0..cell.row, cell.col..cell.col.saturating_add(1)),
            Reference::Below => (
                cell.row + 1..self.rows.len(),
                cell.col..cell.col.saturating_add(1),
            ),
            Reference::Left => (cell.row..cell.row + 1, 0..cell.col),
            Reference::Right => (cell.row..cell.row + 1, next_column..usize::MAX),
            Reference::Range(a, b) => (
                a.row.min(b.row)..a.row.max(b.row).saturating_add(1),
                a.col.min(b.col)..a.col.max(b.col).saturating_add(1),
            ),
        };
        let mut seen = HashSet::new();
        Some(
            self.rows
                .get(rows.start.min(self.rows.len())..rows.end.min(self.rows.len()))?
                .iter()
                .flatten()
                .filter(|c| c.columns.start < cols.end && c.columns.end > cols.start)
                .filter_map(|c| seen.insert(c.value_at.id()).then_some(c.value_at))
                .collect(),
        )
    }
}

pub(super) fn cell_text<'a>(cell: Node<'a, 'a>) -> impl Iterator<Item = Node<'a, 'a>> {
    cell.descendants().filter(move |n| {
        is_w(*n, "t")
            && n.ancestors()
                .take_while(|a| *a != cell)
                .all(|a| !hidden(a) && !is_w(a, "tc") && !is_w(a, "drawing") && !is_w(a, "pict"))
    })
}
