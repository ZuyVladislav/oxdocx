use typst_library::diag::SourceResult;
use typst_library::engine::Engine;
use typst_library::foundations::Value;
use typst_library::introspection::{ManualPageCounter, MetadataElem, Tag};
use typst_library::layout::{Abs, Frame, FrameItem, Point};

use super::LayoutedPage;
use crate::Page;

fn value_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Float(v) => Some(*v),
        Value::Int(v) => Some(*v as f64),
        _ => None,
    }
}

fn read_pane_marker(item: &FrameItem) -> Option<(f64, f64, f64)> {
    let FrameItem::Tag(Tag::Start(content, _)) = item else {
        return None;
    };
    let metadata = content.to_packed::<MetadataElem>()?;
    let Value::Array(values) = &metadata.value else {
        return None;
    };
    let [Value::Str(tag), orig_w, orig_h, pane_w] = values.as_slice() else {
        return None;
    };
    if tag.as_str() != "dc-margin-pane" {
        return None;
    }
    Some((value_f64(orig_w)?, value_f64(orig_h)?, value_f64(pane_w)?))
}

/// Return original paper dimensions and the right review pane width, in points.
pub fn find_pane_marker(frame: &Frame) -> Option<(f64, f64, f64)> {
    for (_, item) in frame.items() {
        if let Some(found) = read_pane_marker(item) {
            return Some(found);
        }
        if let FrameItem::Group(group) = item
            && let Some(found) = find_pane_marker(&group.frame)
        {
            return Some(found);
        }
    }
    None
}

/// Piece together the inner page frame and the marginals. We can only do this
/// at the very end because inside/outside margins require knowledge of the
/// physical page number, which is unknown during parallel layout.
pub fn finalize(
    engine: &mut Engine,
    counter: &mut ManualPageCounter,
    tags: &mut Vec<Tag>,
    LayoutedPage {
        mut inner,
        mut margin,
        margin_two_sided,
        mut bleed,
        bleed_two_sided,
        binding,
        header,
        footer,
        background,
        foreground,
        fill,
        numbering,
        supplement,
    }: LayoutedPage,
) -> SourceResult<Page> {
    // If two sided, left becomes inside and right becomes outside.
    // Thus, for left-bound pages, we want to swap on even pages and
    // for right-bound pages, we want to swap on odd pages.
    let swap = binding.swap(counter.physical());
    if margin_two_sided {
        if swap {
            std::mem::swap(&mut margin.left, &mut margin.right);
            // The physical review pane is outside the sheet. Only the paper
            // margins change sides, even when this page has no comments.
            if let Some((paper, _, _)) = foreground.as_ref().and_then(find_pane_marker) {
                let extra = inner.width() + margin.left + margin.right - Abs::pt(paper);
                if extra > Abs::pt(0.0) && extra <= margin.left {
                    margin.left -= extra;
                    margin.right += extra;
                }
            }
        }
        apply_facing_pads(&mut inner, swap);
    }
    if bleed_two_sided && swap {
        std::mem::swap(&mut bleed.left, &mut bleed.right);
    }

    // Create a frame for the full page.
    let mut frame = Frame::hard(inner.size() + margin.sum_by_axis());

    // Add tags.
    for tag in tags.drain(..) {
        frame.push(Point::zero(), FrameItem::Tag(tag));
    }

    let bleed_origin = Point::new(-bleed.left, -bleed.top);

    // Add the "before" marginals. The order in which we push things here is
    // important as it affects the relative ordering of introspectable elements
    // and thus how counters resolve.
    if let Some(background) = background {
        frame.push_frame(bleed_origin, background);
    }
    if let Some(header) = header {
        frame.push_frame(Point::with_x(margin.left), header);
    }

    // Add the inner contents.
    frame.push_frame(Point::new(margin.left, margin.top), inner);

    // Add the "after" marginals.
    if let Some(footer) = footer {
        let y = frame.height() - footer.height();
        frame.push_frame(Point::new(margin.left, y), footer);
    }
    if let Some(foreground) = foreground {
        frame.push_frame(bleed_origin, foreground);
    }

    // Apply counter updates from within the page to the manual page counter.
    counter.visit(engine, &frame)?;

    // Get this page's number and then bump the counter for the next page.
    let number = counter.logical();
    counter.step();

    Ok(Page { frame, bleed, fill, numbering, supplement, number })
}

fn apply_facing_pads(frame: &mut Frame, swap: bool) {
    frame.retain(|item| {
        if let FrameItem::Group(group) = item {
            if let Some(twips) = group.label.and_then(|label| {
                label.resolve().strip_prefix(crate::pad::FACING_PAD_PREFIX)?.parse::<i64>().ok()
            }) {
                group.label = None;
                if swap {
                    // The sum of the two insets is unchanged by mirroring.
                    group.frame.translate_visual(Point::with_x(Abs::pt(twips as f64 / 20.0)));
                }
            }
            apply_facing_pads(&mut group.frame, swap);
        }
        true
    });
}
