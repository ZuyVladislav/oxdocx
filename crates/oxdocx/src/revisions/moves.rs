//! Resolve the authors of moved content from complete ranges in the same story.

use super::{Revision, RevisionKind};
use crate::xml_util::{W_NS, attr_w, in_selected_alternate_content, is_w};
use roxmltree::{Node, NodeId};
use std::collections::{BTreeMap, HashMap};

type Scope = (NodeId, RevisionKind);
type Named<'a> = (Scope, &'a str);

fn scope(node: Node, root: Node) -> NodeId {
    node.ancestors()
        .find(|n| is_w(*n, "txbxContent") || is_w(*n, "footnote") || is_w(*n, "endnote"))
        .unwrap_or(root)
        .id()
}

#[derive(Default)]
struct Endpoints<'a, 'input> {
    start: Option<Node<'a, 'input>>,
    end: Option<Node<'a, 'input>>,
    ambiguous: bool,
}

pub(super) fn authors<'a>(root: Node<'a, '_>) -> HashMap<NodeId, &'a str> {
    let mut endpoints = HashMap::<(Scope, &str), Endpoints>::new();
    for node in root.descendants().filter(Node::is_element) {
        if node.tag_name().namespace() != Some(W_NS) {
            continue;
        }
        let (kind, start) = match node.tag_name().name() {
            "moveFromRangeStart" => (RevisionKind::MoveFrom, true),
            "moveFromRangeEnd" => (RevisionKind::MoveFrom, false),
            "moveToRangeStart" => (RevisionKind::MoveTo, true),
            "moveToRangeEnd" => (RevisionKind::MoveTo, false),
            _ => continue,
        };
        if !in_selected_alternate_content(node) {
            continue;
        }
        let Some(id) = attr_w(node, "id").filter(|id| !id.is_empty()) else {
            continue;
        };
        let range = endpoints
            .entry(((scope(node, root), kind), id))
            .or_default();
        let slot = if start {
            &mut range.start
        } else {
            &mut range.end
        };
        range.ambiguous |= slot.replace(node).is_some();
    }

    let complete: Vec<_> = endpoints
        .into_iter()
        .filter_map(|((scope, _), endpoints)| {
            let (start, end) = (endpoints.start?, endpoints.end?);
            (!endpoints.ambiguous && start.range().end <= end.range().start)
                .then_some((scope, start, end))
        })
        .collect();
    if complete.is_empty() {
        return HashMap::new();
    }

    // The same boundary ID closes one side. The shared range name links the
    // source and destination, which can use different boundary IDs.
    let mut named = HashMap::<Named<'a>, Option<NodeId>>::new();
    for &(scope, start, _) in &complete {
        if let Some(name) = attr_w(start, "name").filter(|name| !name.is_empty()) {
            named
                .entry((scope, name))
                .and_modify(|entry| *entry = None)
                .or_insert(Some(start.id()));
        }
    }
    let stated: HashMap<_, _> = complete
        .iter()
        .filter_map(|&(_, start, _)| {
            attr_w(start, "author")
                .filter(|author| !author.trim().is_empty())
                .map(|author| (start.id(), author))
        })
        .collect();

    let mut starts = HashMap::new();
    let mut ends = HashMap::new();
    for (scope, start, end) in complete {
        let offset = start.range().start;
        let author = stated.get(&start.id()).copied().or_else(|| {
            let name = attr_w(start, "name")?;
            if named.get(&(scope, name)).copied().flatten() != Some(start.id()) {
                return None;
            }
            let (story, kind) = scope;
            let opposite = if kind == RevisionKind::MoveFrom {
                RevisionKind::MoveTo
            } else {
                RevisionKind::MoveFrom
            };
            let paired = named.get(&((story, opposite), name)).copied().flatten()?;
            stated.get(&paired).copied()
        });
        starts.insert(start.id(), (scope, offset, author));
        ends.insert(end.id(), (scope, offset));
    }

    let mut active = HashMap::<Scope, BTreeMap<usize, Option<&str>>>::new();
    let mut authors = HashMap::new();
    for node in root.descendants().filter(Node::is_element) {
        if let Some(&(scope, offset, author)) = starts.get(&node.id()) {
            active.entry(scope).or_default().insert(offset, author);
        } else if let Some(&(scope, offset)) = ends.get(&node.id()) {
            if let Some(ranges) = active.get_mut(&scope) {
                ranges.remove(&offset);
            }
        } else if let Some(rev) = Revision::of(node)
            && rev.author.trim().is_empty()
            && matches!(rev.kind, RevisionKind::MoveFrom | RevisionKind::MoveTo)
            && in_selected_alternate_content(node)
            && let Some((_, Some(author))) = active
                .get(&(scope(node, root), rev.kind))
                .and_then(BTreeMap::last_key_value)
        {
            authors.insert(node.id(), *author);
        }
    }
    authors
}

#[cfg(test)]
mod tests {
    use super::*;
    use roxmltree::Document;

    #[test]
    fn incomplete_or_ambiguous_boundaries_do_not_supply_an_author() {
        let xml = format!(
            r#"<w:body xmlns:w="{W_NS}">
          <w:moveFromRangeStart w:id="1" w:name="Current" w:author="Main editor"/>
          <w:p><w:moveFrom w:id="8"/><w:r><w:txbxContent>
            <w:p><w:moveFrom w:id="9"/></w:p>
            <w:moveFromRangeEnd w:id="1"/>
          </w:txbxContent></w:r></w:p>
          <w:moveFromRangeEnd w:id="1"/>
          <w:moveToRangeStart w:id="2" w:name="Current"/>
          <w:p><w:moveTo w:id="10"/></w:p>
          <w:moveToRangeEnd w:id="2"/>
          <w:moveToRangeStart w:id="3" w:name="Duplicated" w:author="Duplicate editor"/>
          <w:moveToRangeStart w:id="3" w:name="Duplicated" w:author="Another editor"/>
          <w:p><w:moveTo w:id="11"/></w:p>
          <w:moveToRangeEnd w:id="3"/>
          <w:moveToRangeStart w:id="4" w:name="Unclosed" w:author="Unknown editor"/>
          <w:p><w:moveTo w:id="12"/></w:p>
        </w:body>"#
        );
        let doc = Document::parse(&xml).unwrap();
        let authors = authors(doc.root_element());
        let author = |id| {
            doc.descendants()
                .find(|&n| attr_w(n, "id") == Some(id))
                .and_then(|n| authors.get(&n.id()).copied())
        };
        assert_eq!(author("8"), Some("Main editor"));
        assert_eq!(author("10"), Some("Main editor"));
        assert_eq!(author("9"), None);
        assert_eq!(author("11"), None);
        assert_eq!(author("12"), None);
    }
}
