mod layouter;
mod lines;
mod repeated;
mod rowspans;

pub use self::layouter::GridLayouter;

use typst_library::diag::SourceResult;
use typst_library::engine::Engine;
use typst_library::foundations::{
    Content, NativeElement, Packed, SequenceElem, StyleChain, StyledElem, Value,
};
use typst_library::introspection::{Location, Locator, MetadataElem, SplitLocator, Tag, TagFlags};
use typst_library::layout::grid::resolve::Cell;
use typst_library::layout::{
    Abs, Alignment, BlockBody, BlockElem, Fragment, Frame, FrameItem, FrameParent, GridCell, GridElem,
    Inherit, Point, Regions, Sides, VAlignment,
};
use typst_library::model::{TableCell, TableElem};

use self::layouter::RowPiece;
use self::lines::{
    LineSegment, generate_line_segments, hline_stroke_at_column, vline_stroke_at_row,
};
use self::rowspans::{Rowspan, UnbreakableRowGroup};

/// Layout the cell into the given regions.
///
/// The `disambiguator` indicates which instance of this cell this should be
/// layouted as. For normal cells, it is always `0`, but for headers and
/// footers, it indicates the index of the header/footer among all. See the
/// [`Locator`] docs for more details on the concepts behind this.
pub fn layout_cell(
    cell: &Cell,
    engine: &mut Engine,
    locator: Locator,
    styles: StyleChain,
    regions: Regions,
    is_repeated: bool,
) -> SourceResult<Fragment> {
    layout_cell_with_opts(cell, engine, locator, styles, regions, is_repeated, false)
}

pub fn layout_cell_with_opts(
    cell: &Cell,
    engine: &mut Engine,
    locator: Locator,
    styles: StyleChain,
    regions: Regions,
    is_repeated: bool,
    force_top_valign: bool,
) -> SourceResult<Fragment> {
    // HACK: manually generate tags for table and grid cells. Ideally table and
    // grid cells could just be marked as locatable, but the tags are somehow
    // considered significant for layouting. This hack together with a check in
    // the grid layouter makes the test suite pass.
    let mut locator = locator.split();
    let mut tags = None;
    let mut body_override: Option<Content> = None;
    if let Some(table_cell) = cell.body.to_packed::<TableCell>() {
        let mut table_cell = table_cell.clone();
        table_cell.is_repeated.set(is_repeated);
        if force_top_valign {
            if let typst_library::foundations::Smart::Custom(al) = table_cell.align.get(styles) {
                if matches!(al.y(), Some(VAlignment::Horizon | VAlignment::Bottom)) {
                    let top_al = match al.x() {
                        Some(hx) => (Alignment::from(hx) + Alignment::TOP).unwrap_or(Alignment::TOP),
                        None => Alignment::TOP,
                    };
                    table_cell.align.set(typst_library::foundations::Smart::Custom(top_al));
                    body_override = Some(table_cell.clone().pack());
                }
            }
        }
        if let Some(body) = mark_terminal_block(&table_cell.body, styles) {
            table_cell.body = body;
            body_override = Some(table_cell.clone().pack());
        }
        tags = Some(generate_tags(table_cell, &mut locator, engine));
    } else if let Some(grid_cell) = cell.body.to_packed::<GridCell>() {
        let mut grid_cell = grid_cell.clone();
        grid_cell.is_repeated.set(is_repeated);
        // A minimum-height spacer and the actual text occupy separate
        // tracks of a nested grid. The text still owns its terminal gap.
        if let Some(body) = mark_terminal_block(&grid_cell.body, styles) {
            grid_cell.body = body;
            body_override = Some(grid_cell.clone().pack());
        }
        tags = Some(generate_tags(grid_cell, &mut locator, engine));
    }

    let locator = locator.next(&cell.body.span());
    let body_ref = body_override.as_ref().unwrap_or(&cell.body);
    let mut fragment =
        crate::layout_fragment(engine, body_ref, locator.relayout(), styles, regions)?;
    if regions.may_progress()
        && let Some(gap) = terminal_gap(body_ref)
        && gap < regions.size.y
        && fragment.iter().next().is_some_and(|first| {
            first.height() + gap > regions.size.y && contains_glyphs(first)
        })
        && !fragment.iter().skip(1).any(contains_glyphs)
    {
        // The last paragraph must fit together with its after-spacing.
        // A reserve must not move the entire cell or shorten earlier pieces.
        let mut reduced = regions;
        reduced.size.y -= gap;
        let alternative = crate::layout_fragment(engine, body_ref, locator, styles, reduced)?;
        if alternative.iter().next().is_some_and(contains_glyphs)
            && alternative.iter().skip(1).any(contains_glyphs)
        {
            fragment = alternative;
        }
    }

    // Manually insert tags.
    let mut frames = fragment.into_frames();
    if let Some((elem, loc, key)) = tags
        && let Some((first, remainder)) = frames.split_first_mut()
    {
        let flags = TagFlags { introspectable: true, tagged: true };
        if remainder.is_empty() {
            first.prepend(Point::zero(), FrameItem::Tag(Tag::Start(elem, flags)));
            first.push(Point::zero(), FrameItem::Tag(Tag::End(loc, key, flags)));
        } else {
            // If there is more than one frame, set the logical parent of all
            // frames to the cell, which converts them to group frames. Then
            // prepend the start and end tags containing no content. The first
            // frame is also a logical child to guarantee correct ordering
            // in the introspector, since logical children are currently
            // inserted immediately after the start tag of the parent element
            // preceding any content within the parent element's tags.
            for frame in frames.iter_mut() {
                frame.set_parent(FrameParent::new(loc, Inherit::Yes));
            }
            frames.first_mut().unwrap().prepend_multiple([
                (Point::zero(), FrameItem::Tag(Tag::Start(elem, flags))),
                (Point::zero(), FrameItem::Tag(Tag::End(loc, key, flags))),
            ]);
        }
    }

    Ok(Fragment::frames(frames))
}

/// Only the cell's leading marker owns its final paragraph. Do not pick
/// up spacing from a nested table or another block in the same cell.
fn terminal_gap(body: &Content) -> Option<Abs> {
    let cell = body.to_packed::<TableCell>()?;
    let seq = cell.body.to_packed::<SequenceElem>()?;
    let marker = seq.children.first()?.to_packed::<MetadataElem>()?;
    let Value::Str(value) = &marker.value else { return None };
    let gap = value.as_str().strip_prefix("dc-cell-tail:")?.parse::<f64>().ok()?;
    (gap.is_finite() && gap > 0.0).then(|| Abs::pt(gap))
}

fn mark_terminal_block(content: &Content, styles: StyleChain) -> Option<Content> {
    mark_cell_content(content, styles, true)
}

fn mark_cell_content(content: &Content, styles: StyleChain, allow_wrapper: bool) -> Option<Content> {
    if let Some(styled) = content.to_packed::<StyledElem>() {
        let mut styled = styled.clone();
        let styles = styles.chain(&styled.styles);
        let child = mark_cell_content(&styled.child, styles, allow_wrapper)?;
        styled.child = child;
        return Some(styled.pack());
    }
    if let Some(sequence) = content.to_packed::<SequenceElem>() {
        let (index, block) = sequence.children.iter().enumerate().find_map(|(index, content)| {
            mark_cell_content(content, styles, allow_wrapper).map(|block| (index, block))
        })?;
        let mut sequence = sequence.clone();
        sequence.children[index] = block;
        return Some(sequence.pack());
    }
    let block = content.to_packed::<BlockElem>()?;
    let BlockBody::Content(body) = block.body.get_ref(styles).as_ref()? else {
        return None;
    };
    if let Some(head) = body.to_packed::<SequenceElem>().and_then(|s| s.children.first())
        && let Some(marker) = head.to_packed::<MetadataElem>()
        && matches!(&marker.value, Value::Str(s) if s.as_str() == "dc-terminal-after")
    {
        return Some(BlockElem::multi_layouter(block.clone(), layout_terminal_block).pack());
    }
    // Look through the row-height wrapper, never through arbitrary nested blocks.
    if !allow_wrapper {
        return None;
    }
    let inner = mark_cell_content(body, styles, false)?;
    let mut outer = block.clone();
    outer.body.set(Some(BlockBody::Content(inner)));
    Some(outer.pack())
}

fn layout_terminal_block(
    block: &Packed<BlockElem>,
    engine: &mut Engine,
    locator: Locator,
    styles: StyleChain,
    regions: Regions,
) -> SourceResult<Fragment> {
    let inset = block.inset.resolve(styles).unwrap_or_default();
    let padded = crate::layout_fragment(
        engine, &block.clone().pack(), locator.relayout(), styles, regions,
    )?;
    // A trailing gap is material only on the fragment that ends the
    // paragraph. Check an empty first fragment too: the padding alone
    // might have prevented a legitimate line break.
    if !padded.iter().skip(1).any(contains_glyphs) {
        return Ok(padded);
    }

    let mut plain = block.clone();
    plain.inset.set(Sides::default());
    let plain = plain.pack();
    let mut natural_regions = regions;
    natural_regions.expand.y = false;
    let mut fragment =
        crate::layout_fragment(engine, &plain, locator, styles, natural_regions)?;
    if fragment.iter().filter(|frame| contains_glyphs(frame)).nth(1).is_none() {
        return Ok(padded);
    }
    let Some((last, region)) = fragment.iter_mut().zip(regions.iter()).last() else {
        return Ok(padded);
    };
    let mut size = last.size();
    let remaining = (region.y - size.y).max(Abs::zero());
    size.y += inset.bottom.relative_to(region.y).min(remaining);
    last.set_size(size);
    Ok(fragment)
}

fn contains_glyphs(frame: &Frame) -> bool {
    frame.items().any(|(_, item)| match item {
        FrameItem::Text(text) => !text.glyphs.is_empty(),
        FrameItem::Group(group) => contains_glyphs(&group.frame),
        _ => false,
    })
}

fn generate_tags<T: NativeElement>(
    mut cell: Packed<T>,
    locator: &mut SplitLocator,
    engine: &mut Engine,
) -> (Content, Location, u128) {
    let key = typst_utils::hash128(&cell);
    let loc = locator.next_location(engine, key, cell.span());
    cell.set_location(loc);
    (cell.pack(), loc, key)
}

/// Layout the grid.
#[typst_macros::time(span = elem.span())]
pub fn layout_grid(
    elem: &Packed<GridElem>,
    engine: &mut Engine,
    locator: Locator,
    styles: StyleChain,
    regions: Regions,
) -> SourceResult<Fragment> {
    let grid = elem.grid.as_ref().unwrap();
    GridLayouter::new(grid, regions, locator, styles, elem.span()).layout(engine)
}

/// Layout the table.
#[typst_macros::time(span = elem.span())]
pub fn layout_table(
    elem: &Packed<TableElem>,
    engine: &mut Engine,
    locator: Locator,
    styles: StyleChain,
    regions: Regions,
) -> SourceResult<Fragment> {
    let grid = elem.grid.as_ref().unwrap();
    GridLayouter::new(grid, regions, locator, styles, elem.span()).layout(engine)
}
