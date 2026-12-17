//! Построение нативного дерева PDF `/Outlines` (Bookmarks) из zero-layout маркеров
//! `#metadata(("dc-pdf-outline", seq, level, title))<dc-pdf-outline>` в `PagedDocument`.

use std::collections::HashSet;

use krilla::destination::XyzDestination;
use krilla::geom::Point;
use krilla::outline::{Outline, OutlineNode};
use typst::foundations::{NativeElement, Value};
use typst::introspection::{Introspector, MetadataElem};
use typst_layout::PagedDocument;

/// Имя маркера контракта между `compiler.rs` и PDF-экспортом.
pub(crate) const OUTLINE_MARKER_TAG: &str = "dc-pdf-outline";

/// Максимальная длина заголовка закладки в символах (защита от PDF-лимита длины строк).
const MAX_OUTLINE_TITLE_CHARS: usize = 512;

/// Вертикальный запас над baseline первой строки заголовка (в пунктах) для `/XYZ`.
const OUTLINE_Y_OFFSET_PT: f64 = 12.0;

#[derive(Debug, Clone)]
struct OutlineEntry {
    level: u8,
    title: String,
    dest: XyzDestination,
}

#[derive(Debug)]
struct OutlineTreeNode {
    level: u8,
    title: String,
    dest: XyzDestination,
    children: Vec<OutlineTreeNode>,
}

fn sanitize_outline_title(raw: &str) -> Option<String> {
    let mut cleaned = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if matches!(ch, '\u{200b}' | '\u{2060}' | '\u{feff}' | '\u{00ad}') {
            continue;
        }
        if ch.is_control() {
            if matches!(ch, '\t' | '\n' | '\r') && !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space {
                cleaned.push(' ');
                prev_space = true;
            }
        } else {
            cleaned.push(ch);
            prev_space = false;
        }
    }
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() > MAX_OUTLINE_TITLE_CHARS {
        let mut truncated: String = trimmed
            .chars()
            .take(MAX_OUTLINE_TITLE_CHARS - 1)
            .collect();
        truncated.push('…');
        Some(truncated)
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_outline_metadata(value: &Value) -> Option<(i64, u8, String)> {
    let Value::Array(items) = value else {
        return None;
    };
    let [tag, seq, level, title] = items.as_slice() else {
        return None;
    };
    let Value::Str(tag) = tag else {
        return None;
    };
    if tag.as_str() != OUTLINE_MARKER_TAG {
        return None;
    }
    let Value::Int(seq) = seq else {
        return None;
    };
    let Value::Int(level) = level else {
        return None;
    };
    if !(1..=9).contains(level) {
        return None;
    }
    let Value::Str(title) = title else {
        return None;
    };
    let title = sanitize_outline_title(title.as_str())?;
    Some((*seq, *level as u8, title))
}

fn build_outline_tree(entries: Vec<OutlineEntry>) -> Vec<OutlineTreeNode> {
    let mut roots: Vec<OutlineTreeNode> = Vec::new();
    for entry in entries {
        let mut target = &mut roots;
        while target
            .last()
            .is_some_and(|last| last.level < entry.level)
        {
            target = &mut target.last_mut().unwrap().children;
        }
        target.push(OutlineTreeNode {
            level: entry.level,
            title: entry.title,
            dest: entry.dest,
            children: Vec::new(),
        });
    }
    roots
}

fn convert_tree_node(node: OutlineTreeNode, depth: usize) -> OutlineNode {
    let mut krilla_node = OutlineNode::new(node.title, node.dest);
    if depth == 0 {
        krilla_node = krilla_node.with_open(true);
    }
    for child in node.children {
        krilla_node.push_child(convert_tree_node(child, depth + 1));
    }
    krilla_node
}

/// Строит дерево `krilla::outline::Outline` из `#metadata(("dc-pdf-outline", seq, level, title))`
/// с дедупликацией по `seq`, безопасными границами страниц и координатами `XYZ (x=0, y-12pt)`.
///
/// Возвращает `None`, если в документе нет валидных маркеров `<dc-pdf-outline>`,
/// сохраняя штатный механизм закладок Typst (`= Заголовок`).
pub(crate) fn build_krilla_outline(doc: &PagedDocument) -> Option<Outline> {
    let pages = doc.pages();
    let page_count = pages.len();
    if page_count == 0 {
        return None;
    }

    let introspector = doc.introspector();
    let elems = introspector.query(&MetadataElem::ELEM.select());

    let mut seen_seqs: HashSet<i64> = HashSet::new();
    let mut entries: Vec<OutlineEntry> = Vec::new();

    for elem in elems.iter() {
        let Some(meta) = elem.to_packed::<MetadataElem>() else {
            continue;
        };
        let Some((seq, level, title)) = parse_outline_metadata(&meta.value) else {
            continue;
        };
        if !seen_seqs.insert(seq) {
            continue;
        }
        let Some(loc) = elem.location() else {
            continue;
        };
        let Some(pos) = introspector.position(loc) else {
            continue;
        };
        let page_index = pos.page.get().saturating_sub(1);
        if page_index >= page_count {
            continue;
        }
        let page_height = pages[page_index].frame.height().to_pt().max(0.0) as f32;
        let y = ((pos.point.y.to_pt() - OUTLINE_Y_OFFSET_PT).max(0.0) as f32).min(page_height);
        let dest = XyzDestination::new(page_index, Point::from_xy(0.0_f32, y));
        entries.push(OutlineEntry { level, title, dest });
    }

    if entries.is_empty() {
        return None;
    }

    let tree = build_outline_tree(entries);
    let mut outline = Outline::new();
    for root in tree {
        outline.push_child(convert_tree_node(root, 0));
    }
    Some(outline)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_entry(level: u8, title: &str, page: usize) -> OutlineEntry {
        OutlineEntry {
            level,
            title: title.to_string(),
            dest: XyzDestination::new(page, Point::from_xy(0.0, 10.0)),
        }
    }

    #[test]
    fn outline_tree_handles_skips_starts_at_l2_and_returns() {
        let entries = vec![
            dummy_entry(2, "Preface L2", 0),
            dummy_entry(3, "Preface Detail L3", 0),
            dummy_entry(1, "Chapter 1", 1),
            dummy_entry(3, "Skipped L3 under H1", 1),
            dummy_entry(2, "Section 1.1", 2),
            dummy_entry(3, "Subsection 1.1.1", 2),
            dummy_entry(2, "Section 1.2", 3),
            dummy_entry(1, "Chapter 2", 4),
        ];

        let tree = build_outline_tree(entries);
        assert_eq!(tree.len(), 3);
        assert_eq!(tree[0].title, "Preface L2");
        assert_eq!(tree[0].children.len(), 1);
        assert_eq!(tree[0].children[0].title, "Preface Detail L3");

        assert_eq!(tree[1].title, "Chapter 1");
        assert_eq!(tree[1].children.len(), 3);
        assert_eq!(tree[1].children[0].title, "Skipped L3 under H1");
        assert!(tree[1].children[0].children.is_empty());
        assert_eq!(tree[1].children[1].title, "Section 1.1");
        assert_eq!(tree[1].children[1].children.len(), 1);
        assert_eq!(tree[1].children[1].children[0].title, "Subsection 1.1.1");
        assert_eq!(tree[1].children[2].title, "Section 1.2");

        assert_eq!(tree[2].title, "Chapter 2");
        assert!(tree[2].children.is_empty());
    }

    #[test]
    fn sanitize_outline_title_cleans_invisibles_whitespace_and_truncates() {
        assert_eq!(sanitize_outline_title("  \u{200b}\u{feff} \t\n  "), None);
        assert_eq!(
            sanitize_outline_title("  1.2\u{00a0}Глава\u{200b}  с\tпереносом\nи\u{2060}дефисом  "),
            Some("1.2 Глава с переносом идефисом".to_string())
        );

        let long = "А".repeat(600);
        let sanitized = sanitize_outline_title(&long).expect("non-empty truncated title");
        assert_eq!(sanitized.chars().count(), MAX_OUTLINE_TITLE_CHARS);
        assert!(sanitized.ends_with('…'));
    }
}
