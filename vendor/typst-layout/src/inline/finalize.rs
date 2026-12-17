use typst_library::introspection::SplitLocator;
use typst_library::layout::{Frame, Point};
use typst_utils::Numeric;

use super::*;

/// Turns the selected lines into frames.
#[typst_macros::time]
pub fn finalize(
    engine: &mut Engine,
    p: &Preparation,
    lines: &[Line],
    region: Size,
    expand: bool,
    locator: &mut SplitLocator<'_>,
) -> SourceResult<Fragment> {
    // Determine the resulting width: Full width of the region if we should
    // expand or there's fractional spacing, fit-to-width otherwise.
    let width = if !region.x.is_finite()
        || (!expand && !p.config.distribute_characters && lines.iter().all(|line| line.fr().is_zero()))
    {
        region.x.min(
            p.config.hanging_indent
                + lines.iter().enumerate()
                    .map(|(i, line)| line.width + p.config.wrap_inset(i))
                    .max().unwrap_or_default(),
        )
    } else {
        region.x
    };

    let active = crate::flow::exclusions::is_active();
    let mut frames: Vec<Frame> = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        let span = commit(engine, p, line, width, region.y, p.config.wrap_inset(i), locator)?;
        if active && crate::flow::exclusions::continues_line(i)
            && let Some(row) = frames.last_mut()
        {
            // The span already carries its horizontal inset. Use the tallest
            // ascent and descent across all fragments before vertical flow.
            let baseline = row.baseline().max(span.baseline());
            let offset = baseline - span.baseline();
            let rise = baseline - row.baseline();
            let height = (row.height() + rise).max(span.height() + offset);
            if rise > Abs::zero() {
                row.translate(Point::with_y(rise));
            }
            row.set_baseline(baseline);
            row.size_mut().y = height;
            row.push_frame(Point::with_y(offset), span);
        } else {
            frames.push(span);
        }
    }
    Ok(Fragment::frames(frames))
}
