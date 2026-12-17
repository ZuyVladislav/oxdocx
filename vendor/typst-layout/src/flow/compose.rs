use std::num::NonZeroUsize;

use typst_library::diag::SourceResult;
use typst_library::engine::Engine;
use typst_library::foundations::{Content, NativeElement, Packed, Resolve, Smart};
use typst_library::introspection::{
    Counter, CounterDisplayElem, CounterState, CounterUpdate, Location, Locator,
    SplitLocator, Tag,
};
use typst_library::layout::{
    Abs, Axes, Dir, FixedAlignment, Fragment, Frame, FrameItem, FrameParent, Inherit,
    OuterHAlignment, PlacementScope, Point, Region, Regions, Rel, Size,
};
use typst_library::model::{
    FootnoteElem, FootnoteEntry, LineNumberingScope, Numbering, ParLineMarker,
};
use typst_library::pdf::ArtifactKind;
use typst_library::visualize::{FixedStroke, Geometry};
use typst_syntax::Span;
use typst_utils::{NonZeroExt, Numeric};

use super::exclusions::ActiveExclusion;
use super::{
    Config, FlowMode, FlowResult, LineNumberConfig, PlacedChild, Stop, Work, distribute,
};

enum NoteOrigin<'a> {
    Frame(&'a Frame),
    Float(&'a Frame),
    Lines(&'a [Packed<FootnoteElem>]),
}

/// Collect the references only. The actual line frames stay in the flow,
/// where their spacing, tags and floating anchors are still processed once.
pub(super) fn line_group_notes(lines: &[Frame]) -> Box<[Packed<FootnoteElem>]> {
    find_in_frames::<FootnoteElem>(lines).into_iter().map(|(_, note)| note).collect()
}

/// Composes the contents of a single page/region. A region can have multiple
/// columns/subregions.
///
/// The composer is primarily concerned with layout of out-of-flow insertions
/// (floats and footnotes).  It does this in per-page and per-column loops that
/// rerun when a new float is added (since it affects the regions available to
/// the distributor).
///
/// To lay out the in-flow contents of individual subregions, the composer
/// invokes [distribution](distribute()).
pub fn compose<'a, 'b>(
    engine: &mut Engine,
    work: &mut Work<'a, 'b>,
    config: &Config,
    locator: Locator,
    regions: Regions,
    page_top: Option<Abs>,
    column_table: Option<PositionedFloat<'a, 'b>>,
) -> SourceResult<(Frame, Option<PositionedFloat<'a, 'b>>, ColumnBalance)> {
    let mut page_insertions = Insertions::default();
    if let Some(fixed) = column_table {
        page_insertions.skips.push(fixed.placed.location());
        page_insertions.positioned = Some(fixed);
    }
    Composer {
        engine,
        config,
        page_base: regions.base(),
        page_top,
        column: 0,
        balance: ColumnBalance::default(),
        page_insertions,
        column_insertions: Insertions::default(),
        page_wrap_bands: vec![],
        rejected_page_wraps: vec![],
        work,
        footnote_spill: None,
        footnote_queue: vec![],
    }
    .page(locator, regions)
}

/// Natural column heights before page-level insertions and alignment.
#[derive(Debug, Default, Clone, Copy)]
pub struct ColumnBalance {
    pub occupied: Abs,
    pub excess: Abs,
    /// Remaining child count identifies a break inside the same block.
    pub interior_split: Option<usize>,
}

/// State for composition.
///
/// Sadly, we need that many lifetimes because &mut references are invariant and
/// it would force the lifetimes of various things to be equal if they
/// shared a lifetime.
///
/// The only interesting lifetimes are 'a and 'b. See [Work] for more details
/// about them.
pub struct Composer<'a, 'b, 'x, 'y> {
    pub engine: &'x mut Engine<'y>,
    pub work: &'x mut Work<'a, 'b>,
    pub config: &'x Config<'x>,
    column: usize,
    balance: ColumnBalance,
    page_base: Size,
    page_top: Option<Abs>,
    page_insertions: Insertions<'a, 'b>,
    column_insertions: Insertions<'a, 'b>,
    // Retain physical coordinates when a top float shifts the flow origin
    // on retry. The remaining child count identifies the anchor in this flow.
    pub(super) page_wrap_bands: Vec<(usize, ActiveExclusion)>,
    pub(super) rejected_page_wraps: Vec<usize>,
    // These are here because they have to survive relayout (we could lose the
    // footnotes otherwise). For floats, we revisit them anyway, so it's okay to
    // use `work.floats` directly. This is not super clean; probably there's a
    // better way.
    footnote_spill: Option<std::vec::IntoIter<Frame>>,
    footnote_queue: Vec<Packed<FootnoteElem>>,
}

impl<'a, 'b> Composer<'a, 'b, '_, '_> {
    /// Lay out a container/page region, including container/page insertions.
    fn page(
        mut self,
        locator: Locator,
        regions: Regions,
    ) -> SourceResult<(Frame, Option<PositionedFloat<'a, 'b>>, ColumnBalance)> {
        // This loop can restart region layout when requested to do so by a
        // `Stop`. This happens when there is a parent-scoped float.
        let checkpoint = self.work.clone();
        let output = loop {
            // Shrink the available space by the space used by page
            // insertions.
            let mut pod = regions;
            pod.size.y -= self.page_insertions.height();

            match self.page_contents(locator.relayout(), pod) {
                Ok(frame) => break frame,
                Err(Stop::Finish(_) | Stop::MigrateFootnote(_)) => unreachable!(),
                Err(Stop::Relayout(PlacementScope::Column)) => unreachable!(),
                Err(Stop::Relayout(PlacementScope::Parent)) => {
                    *self.work = checkpoint.clone();
                    continue;
                }
                Err(Stop::Error(err)) => return Err(err),
            };
        };
        drop(checkpoint);

        let column_table = self.page_insertions.positioned.as_ref()
            .filter(|fixed| fixed.placed.column_table_gaps().is_some()).cloned();
        let frame = self.page_insertions.finalize(self.work, self.config, output);
        Ok((frame, column_table, self.balance))
    }

    /// Lay out the inner contents of a container/page.
    fn page_contents(&mut self, locator: Locator, regions: Regions) -> FlowResult<Frame> {
        // No point in create column regions, if there's just one!
        if self.config.columns.count == 1 {
            return self.column(locator, regions);
        }

        // Create a backlog for multi-column layout.
        let column_height = regions.size.y;
        let backlog: Vec<_> = std::iter::once(&column_height)
            .chain(regions.backlog)
            .flat_map(|&h| std::iter::repeat_n(h, self.config.columns.count))
            .skip(1)
            .collect();

        // Subregions for column layout.
        let mut inner = Regions {
            size: Size::new(self.config.columns.width, column_height),
            backlog: &backlog,
            expand: Axes::new(true, regions.expand.y),
            ..regions
        };

        // The size of the merged frame hosting multiple columns.
        let size = Size::new(
            regions.size.x,
            if regions.expand.y { regions.size.y } else { Abs::zero() },
        );

        self.balance = ColumnBalance::default();
        let mut output = Frame::hard(size);
        let mut offset = Abs::zero();
        let mut locator = locator.split();

        // Lay out the columns and stitch them together.
        for i in 0..self.config.columns.count {
            self.column = i;
            let (width, gutter) = self.config.columns.definitions
                .and_then(|defs| defs.get(i)).copied()
                .unwrap_or((self.config.columns.width, self.config.columns.gutter));
            inner.size.x = width;
            let start = self.work.children;
            let continued = self.work.spill.is_some();
            let frame = self.column(locator.next(&()), inner)?;

            if !regions.expand.y {
                self.balance.occupied += frame.height();
                if i == 0 && self.config.columns.count == 2
                    && self.work.spill.as_ref().is_some_and(|s| s.exist_non_empty_frame)
                {
                    // Leave the opening and split blocks out of the count. A
                    // short fragment with no complete block between its edges
                    // takes its height directly from the visible lines.
                    let rest = self.work.children.len();
                    let consumed = &start[..start.len().saturating_sub(rest)];
                    let mut blocks = consumed.iter().filter(|child| {
                        matches!(child, super::Child::Multi(_) | super::Child::Single(_))
                    });
                    let edge_blocks = if continued { 1 } else { 2 };
                    if blocks.nth(edge_blocks).is_some() {
                        self.balance.interior_split = Some(rest);
                    }
                }
                if i + 1 == self.config.columns.count {
                    self.balance.excess = frame.height() - output.height();
                }
                output.size_mut().y.set_max(frame.height());
            }

            let width = frame.width();
            let x = if self.config.columns.dir == Dir::LTR {
                offset
            } else {
                regions.size.x - offset - width
            };
            offset += width + gutter;

            // During distribution, the baseline of the region is set to the
            // baseline of the first frame - e.g., the first paragraph line.
            // However, this does not propagate outwards unless we also update
            // the baseline of the column that region is in.
            if i == 0 && frame.has_baseline() {
                output.set_baseline(frame.baseline());
            }

            output.push_frame(Point::with_x(x), frame);
            inner.next();
        }

        if let Some(fixed) = &self.page_insertions.positioned {
            let x = fixed.placed.align_x.position(regions.size.x - fixed.frame.width())
                + fixed.placed.delta.x.relative_to(regions.size.x);
            output.push_frame(Point::new(x, fixed.top - self.page_insertions.top_size), fixed.frame.clone());
        }
        Ok(output)
    }

    /// Lay out a column, including column insertions.
    fn column(&mut self, locator: Locator, regions: Regions) -> FlowResult<Frame> {
        // Reset column insertion when starting a new column.
        self.column_insertions = Insertions::default();
        self.page_wrap_bands.clear();
        self.rejected_page_wraps.clear();

        // Process footnote spill.
        if let Some(spill) = self.work.footnote_spill.take() {
            self.footnote_spill(spill, regions.base())?;
        }

        // This loop can restart column layout when requested to do so by a
        // `Stop`. This happens when there is a column-scoped float.
        let checkpoint = self.work.clone();
        let mut inner = loop {
            // Shrink the available space by the space used by column
            // insertions.
            let mut pod = regions;
            pod.size.y -= self.column_insertions.height();

            match self.column_contents(pod) {
                Ok(frame) => break frame,
                Err(Stop::Finish(_) | Stop::MigrateFootnote(_)) => unreachable!(),
                Err(Stop::Relayout(PlacementScope::Column)) => {
                    *self.work = checkpoint.clone();
                    continue;
                }
                err => return err,
            }
        };
        drop(checkpoint);

        self.release_moved_notes(&mut inner, regions.expand.y);
        self.work.footnotes.extend(self.footnote_queue.drain(..));
        if let Some(spill) = self.footnote_spill.take() {
            self.work.footnote_spill = Some(spill);
        }

        let insertions = std::mem::take(&mut self.column_insertions);
        let mut output = insertions.finalize(self.work, self.config, inner);

        // Lay out per-column line numbers.
        if let Some(line_config) = &self.config.line_numbers {
            layout_line_numbers(
                self.engine,
                self.config,
                line_config,
                locator,
                self.column,
                &mut output,
            )?;
        }

        Ok(output)
    }

    /// Physical origin of ordinary single-column body distribution.
    pub(super) fn page_wrap_origin(&self) -> Option<Abs> {
        if self.config.columns.count != 1 || self.page_insertions.positioned.is_some() {
            return None;
        }
        self.page_top.map(|top| {
            top + self.page_insertions.top_size + self.column_insertions.top_size
        })
    }

    /// Lay out the inner contents of a column, including column insertions.
    ///
    /// Pending floats and footnotes are also laid out at this step. For those,
    /// however, we forbid footnote migration (moving the frame containing the
    /// footnote reference if the corresponding entry doesn't fit), allowing
    /// the footnote invariant to be broken, as it would require handling a
    /// [`Stop::Finish`] at this point, but that is exclusively handled by the
    /// distributor.
    fn column_contents(&mut self, regions: Regions) -> FlowResult<Frame> {
        // Process pending footnotes.
        for note in std::mem::take(&mut self.work.footnotes) {
            self.footnote(note, &mut regions.clone(), Abs::zero(), false)?;
        }

        // Process pending floats.
        for placed in std::mem::take(&mut self.work.floats) {
            self.float(placed, &regions, false, false, None)?;
        }

        if let Some(fixed) = self.page_insertions.positioned.clone() {
            return self.around_page_float(regions, fixed);
        }
        distribute(self, regions)
    }

    /// Distribute into two text rectangles on the same physical page.
    fn around_page_float(
        &mut self,
        regions: Regions,
        fixed: PositionedFloat<'a, 'b>,
    ) -> FlowResult<Frame> {
        let height = regions.size.y;
        let shared_band = self.config.columns.count > 1;
        let table_top = fixed.top - self.page_insertions.top_size - self.column_insertions.top_size;
        let top = table_top - fixed.above;
        let bottom = table_top + fixed.frame.height() + fixed.gap;
        let below_height = height - bottom;
        if top < Abs::zero() || (top.is_zero() && !shared_band) || below_height <= Abs::zero() {
            // A later footnote or float can consume the original rectangle.
            // Keep the table in the ordinary bottom-float area in that case.
            self.page_insertions.positioned = None;
            self.page_insertions.push_float(fixed.placed, fixed.frame, FixedAlignment::End);
            return Err(Stop::Relayout(PlacementScope::Parent));
        }

        let mut backlog = Vec::with_capacity(regions.backlog.len() + 1);
        backlog.push(below_height);
        backlog.extend(regions.backlog);
        let upper = Regions {
            size: Size::new(regions.size.x, top),
            expand: Axes::new(regions.expand.x, false),
            backlog: &backlog,
            ..regions
        };
        let (above, explicit_break) = super::distribute::distribute_with_break(self, upper)?;
        // Count the unused part of the upper rectangle against the clearance.
        // This preserves the flow-height reservation of an ordinary float.
        let remainder = (fixed.placed.clearance - fixed.gap - (top - above.height())).max(Abs::zero());
        let lower = Regions { size: Size::new(regions.size.x, (below_height - remainder).max(Abs::zero())), ..regions };
        let below = if explicit_break || self.work.done() {
            Frame::soft(Size::zero())
        } else {
            distribute(self, lower)?
        };

        let width = if shared_band {
            regions.size.x
        } else {
            above.width().max(below.width()).max(fixed.frame.width())
        };
        let mut output = Frame::soft(Size::new(
            width,
            if regions.expand.y { height } else { bottom + below.height() },
        ));
        if above.has_baseline() {
            output.set_baseline(above.baseline());
        }
        output.push_frame(Point::zero(), above);
        if !shared_band {
            let x = fixed.placed.align_x.position(width - fixed.frame.width())
                + fixed.placed.delta.x.relative_to(width);
            output.push_frame(Point::new(x, table_top), fixed.frame);
        }
        output.push_frame(Point::with_y(bottom), below);
        Ok(output)
    }

    /// Lays out an item with floating placement.
    ///
    /// This is called from within [`distribute()`]. When the float fits, this
    /// returns an `Err(Stop::Relayout(..))`, which bubbles all the way through
    /// distribution and is handled in [`Self::page`] or [`Self::column`]
    /// (depending on `placed.scope`).
    ///
    /// When the float does not fit, it is queued into `work.floats`. The
    /// value of `clearance` indicates that between the float and flow content
    /// is needed --- it is set if there are already distributed items.
    ///
    /// The value of `migratable` determines whether footnotes within the float
    /// should be allowed to prompt its migration if they don't fit in order to
    /// respect the footnote invariant (entries in the same page as the
    /// references), triggering [`Stop::Finish`]. This is usually `true` within
    /// the distributor, as it can handle that particular flow event, and
    /// `false` elsewhere.
    pub fn float(
        &mut self,
        placed: &'b PlacedChild<'a>,
        regions: &Regions,
        clearance: bool,
        migratable: bool,
        anchor: Option<Abs>,
    ) -> FlowResult<()> {
        // If the float is already processed, skip it.
        let loc = placed.location();
        if self.skipped(loc) {
            return Ok(());
        }

        // If there is already a queued float, queue this one as well. We
        // don't want to disrupt the order.
        if !self.work.floats.is_empty() {
            self.work.floats.push(placed);
            return Ok(());
        }

        // Determine the base size of the chosen scope.
        let base = match placed.scope {
            PlacementScope::Column => regions.base(),
            PlacementScope::Parent => self.page_base,
        };

        // Lay out the placed element.
        let frame = placed.layout(self.engine, base)?;

        // Determine the remaining space in the scope. This is exact for column
        // placement, but only an approximation for page placement.
        let remaining = match placed.scope {
            PlacementScope::Column => regions.size.y,
            PlacementScope::Parent => {
                let remaining: Abs = regions
                    .iter()
                    .map(|size| size.y)
                    .take(self.config.columns.count - self.column)
                    .sum();
                remaining / self.config.columns.count as f64
            }
        };

        // We only require clearance if there is other content.
        let clearance = if clearance { placed.clearance } else { Abs::zero() };
        let need = frame.height() + clearance;

        // If the float doesn't fit, queue it for the next region.
        if !remaining.fits(need) && regions.may_progress() {
            self.work.floats.push(placed);
            return Ok(());
        }

        // Handle footnotes in the float.
        self.footnotes_impl(regions, NoteOrigin::Float(&frame), need, false, migratable, false)?;

        if self.config.columns.count > 1
            && placed.scope == PlacementScope::Parent
            && self.page_insertions.positioned.is_none()
            && let Some((above, gap)) = placed.column_table_gaps()
            && let Some(anchor) = anchor
        {
            let start = self.page_insertions.top_size + self.column_insertions.top_size;
            let offset = placed.delta.y.relative_to(base.y);
            let top = (start + anchor + offset).max(start + above);
            if top + frame.height() + gap + self.page_insertions.bottom_size + self.column_insertions.bottom_size
                < self.page_base.y
            {
                self.page_insertions.positioned = Some(PositionedFloat { placed, frame, top, above, gap });
                self.page_insertions.skips.push(loc);
                return Err(Stop::Relayout(PlacementScope::Parent));
            }
            // Retry the anchor at the next page's origin when the table fits
            // there at its authored offset. Leave the marker in the flow.
            if offset > Abs::zero()
                && self.column + 1 == self.config.columns.count
                && regions.may_progress()
                && regions.iter().nth(1).is_some_and(|next| {
                    offset.max(above) + frame.height() + gap < next.y
                })
            {
                return Err(Stop::Finish(false));
            }
        }

        if let Some((page_relative, gap)) = placed.positioned_float()
            && let Some(origin) = if page_relative {
                self.page_top
            } else {
                (self.config.mode == FlowMode::Block).then(Abs::zero)
            }
            && self.config.columns.count == 1
            && placed.scope == PlacementScope::Parent
            && self.page_insertions.positioned.is_none()
            && let top = placed.delta.y.relative_to(base.y) - origin
            && top > self.page_insertions.top_size + self.column_insertions.top_size
            && top + frame.height() + gap + self.page_insertions.bottom_size + self.column_insertions.bottom_size
                < self.page_base.y
        {
            self.page_insertions.positioned = Some(PositionedFloat { placed, frame, top, above: Abs::zero(), gap });
            self.page_insertions.skips.push(loc);
            return Err(Stop::Relayout(PlacementScope::Parent));
        }

        // Determine the float's vertical alignment. We can unwrap the inner
        // `Option` because `Custom(None)` is checked for during collection.
        let align_y = placed.align_y.map(Option::unwrap).unwrap_or_else(|| {
            // When the float's vertical midpoint would be above the middle of
            // the page if it were layouted in-flow, we use top alignment.
            // Otherwise, we use bottom alignment.
            let used = base.y - remaining;
            let half = need / 2.0;
            let ratio = (used + half) / base.y;
            if ratio <= 0.5 { FixedAlignment::Start } else { FixedAlignment::End }
        });

        // Select the insertion area where we'll put this float.
        let area = match placed.scope {
            PlacementScope::Column => &mut self.column_insertions,
            PlacementScope::Parent => &mut self.page_insertions,
        };

        area.push_float(placed, frame, align_y);
        area.skips.push(loc);

        // Trigger relayout.
        Err(Stop::Relayout(placed.scope))
    }

    /// Lays out footnotes in the `frame` if this is the root flow and there are
    /// any. The value of `breakable` indicates whether the element that
    /// produced the frame is breakable. If not, the frame is treated as atomic.
    ///
    /// The value of `migratable` indicates whether footnote migration should be
    /// possible (at least for the first footnote found in the frame, as it is
    /// forbidden for the second footnote onwards). It is usually `true` within
    /// the distributor and `false` elsewhere, as the distributor can handle
    /// [`Stop::Finish`] which is returned when migration is requested.
    pub fn footnotes(
        &mut self,
        regions: &Regions,
        frame: &Frame,
        flow_need: Abs,
        breakable: bool,
        migratable: bool,
    ) -> FlowResult<()> {
        self.footnotes_impl(regions, NoteOrigin::Frame(frame), flow_need, breakable, migratable, false)
    }

    /// Variant of [`Self::footnotes`] that allows a breakable block to split
    /// before the line hosting a footnote whose entry does not fit.
    pub fn footnotes_splittable(
        &mut self,
        regions: &Regions,
        frame: &Frame,
        flow_need: Abs,
        breakable: bool,
        migratable: bool,
    ) -> FlowResult<()> {
        self.footnotes_impl(regions, NoteOrigin::Frame(frame), flow_need, breakable, migratable, true)
    }

    pub(super) fn reserve_line_group(
        &mut self,
        regions: &Regions,
        notes: &[Packed<FootnoteElem>],
        need: Abs,
    ) -> FlowResult<()> {
        self.footnotes_impl(regions, NoteOrigin::Lines(notes), need, false, true, false)
    }

    fn footnotes_impl(
        &mut self,
        regions: &Regions,
        origin: NoteOrigin<'_>,
        flow_need: Abs,
        breakable: bool,
        migratable: bool,
        allow_block_split: bool,
    ) -> FlowResult<()> {
        // Footnotes are only supported at the root level.
        if self.config.mode != FlowMode::Root {
            return Ok(());
        }

        // A fixed-slot paragraph measured by the compiler owns its
        // widow split. Its provisional first fragment is not a keep group.
        let measured = breakable && self.work.tags.iter().any(|tag| {
            matches!(tag, Tag::Start(content, _)
                if super::metadata_string(content) == Some("dc-measured-note-host"))
        });

        // Search for footnotes.
        let mut notes: Vec<(Abs, Option<Abs>, Packed<FootnoteElem>)> = vec![];
        for tag in &self.work.tags {
            let Tag::Start(elem, _) = tag else { continue };
            let Some(note) = elem.to_packed::<FootnoteElem>() else { continue };
            notes.push((Abs::zero(), None, note.clone()));
        }
        match origin {
            NoteOrigin::Frame(frame) | NoteOrigin::Float(frame) => {
                find_footnotes_with_cap(&mut notes, frame, Abs::zero(), None);
            }
            NoteOrigin::Lines(group) => {
                notes.extend(group.iter().cloned().map(|note| (Abs::zero(), None, note)));
            }
        }
        if notes.is_empty() {
            return Ok(());
        }

        let mut relayout = false;
        let mut regions = *regions;

        // The first footnote's origin frame should be migratable if the region
        // may progress (already checked by the footnote function) and if the
        // origin frame isn't breakable (checked here).
        let can_split = migratable && breakable && allow_block_split;
        let mut migratable = migratable && !breakable;

        for (y, split_cap, elem) in notes {
            // A reference in a kept cell paragraph travels with its block.
            // For ordinary rows the enclosing group can span several pages,
            // so only reserve up to the marker and let the row split.
            let flow_need = if !breakable {
                flow_need
            } else if can_split
                && elem.label().is_some_and(|label| label.resolve().starts_with("dc-fn-kept-"))
            {
                split_cap.map_or(y, |cap| y.max(cap))
            } else {
                y
            };

            // Process the footnote.
            let split_for_note = if can_split && !relayout {
                // The enclosing group can include trailing table insets or
                // more lines. Cutting at its bottom can leave the reference
                // in the shortened fragment without the first note line.
                Some(split_cap.map(|cap| cap.min(y)))
            } else {
                None
            };
            let area = &self.column_insertions;
            let location = elem.location().unwrap();
            let entries = area.footnotes.len();
            let height = area.footnotes_height;
            let start = area.skips.len();
            let queued = self.footnote_queue.len();
            let had_spill = self.footnote_spill.is_some();
            let result = self.footnote_impl(
                elem, &mut regions, flow_need, migratable, split_for_note, relayout,
            );
            let area = &mut self.column_insertions;
            if area.footnotes.len() != entries || self.footnote_queue.len() != queued {
                if matches!(origin, NoteOrigin::Float(_)) || measured {
                    // Only a contiguous suffix can move. Float anchors
                    // and premeasured splits have a separate flow owner.
                    area.reservations.clear();
                } else {
                    area.reservations.push(NoteReservation {
                        location, entries, height, skips: start..area.skips.len(), queued, had_spill,
                    });
                }
            }
            match result {
                // The footnote was already processed or queued.
                Ok(()) => {}
                // First handle more footnotes before relayouting.
                Err(Stop::Relayout(_)) => relayout = true,
                // Either of
                // - A `Stop::Finish` / `Stop::MigrateFootnote` indicating that
                //   the frame's origin element (or its tail line) should
                //   migrate to uphold the footnote invariant.
                // - A fatal error.
                err => return err,
            }

            // We only migrate the origin frame if the first footnote's first
            // line didn't fit.
            migratable = false;
        }

        // If this is set, we laid out at least one footnote, so we need a
        // relayout.
        if relayout {
            return Err(Stop::Relayout(PlacementScope::Column));
        }

        Ok(())
    }

    /// Commit only the prefix whose references survived the final break.
    /// Do not refill the released space: this would re-admit the rejected
    /// keep chain, reserve its note again and oscillate at the same break.
    fn release_moved_notes(&mut self, inner: &mut Frame, expand: bool) {
        let area = &mut self.column_insertions;
        if area.reservations.is_empty() {
            return;
        }
        let marks = find_in_frame::<FootnoteElem>(inner);
        let before = area.bottom_size;
        while let Some(entry) = area.reservations.pop() {
            if marks.iter().any(|(_, note)| note.location() == Some(entry.location)) {
                break;
            }
            area.skips.drain(entry.skips);
            area.footnotes.truncate(entry.entries);
            area.bottom_size -= area.footnotes_height - entry.height;
            area.footnotes_height = entry.height;
            self.footnote_queue.truncate(entry.queued);
            if !entry.had_spill {
                area.bottom_size -= std::mem::take(&mut area.split_clearance);
                self.footnote_spill = None;
            }
        }
        if area.footnotes.is_empty()
            && let Some(rule) = area.footnote_separator.take()
        {
            area.bottom_size -= rule.height() + self.config.footnote.clearance;
        }
        if area.bottom_size != before {
            area.width = area.top_floats.iter().chain(&area.bottom_floats)
                .map(|(_, frame)| frame)
                .chain(&area.footnotes)
                .chain(&area.footnote_separator)
                .map(Frame::width)
                .fold(Abs::zero(), Abs::max);
            if expand {
                inner.size_mut().y += before - area.bottom_size;
            }
        }
    }

    /// Handles a single footnote.
    fn footnote(
        &mut self,
        elem: Packed<FootnoteElem>,
        regions: &mut Regions,
        flow_need: Abs,
        migratable: bool,
    ) -> FlowResult<()> {
        self.footnote_impl(elem, regions, flow_need, migratable, None, false)
    }

    fn footnote_impl(
        &mut self,
        elem: Packed<FootnoteElem>,
        regions: &mut Regions,
        flow_need: Abs,
        migratable: bool,
        split_cap: Option<Option<Abs>>,
        defer_queue_on_relayout: bool,
    ) -> FlowResult<()> {
        // Ignore reference footnotes and already processed ones.
        let loc = elem.location().unwrap();
        if elem.is_ref() || self.skipped(loc)
            || self.footnote_queue.iter().any(|queued| queued.location() == Some(loc))
        {
            return Ok(());
        }

        // If there is already a queued spill or footnote, queue this one as
        // well. We don't want to disrupt the order.
        let area = &mut self.column_insertions;
        if self.footnote_spill.is_some() || !self.footnote_queue.is_empty() {
            if let Some(reject) = self.config.footnote.reject_partition {
                reject.set(true);
            }
            self.footnote_queue.push(elem);
            return Ok(());
        }

        // If there weren't any footnotes so far, account for the footnote
        // separator.
        let mut separator = None;
        let mut separator_need = Abs::zero();
        if area.footnotes.is_empty() {
            let frame =
                layout_footnote_separator(self.engine, self.config, regions.base())?;
            separator_need += self.config.footnote.clearance + frame.height();
            separator = Some(frame);
        }

        // Prepare regions for the footnote.
        let mut pod = *regions;
        pod.expand.y = false;
        let gap = self.config.footnote.gap;
        let cont_sep_height = separator
            .as_ref()
            .or(area.footnote_separator.as_ref())
            .map(Frame::height)
            .unwrap_or_default();
        let cont_need = if self.config.footnote.continuation_separator == Some(false) {
            gap
        } else {
            self.config.footnote.clearance + cont_sep_height + gap
        };
        let adjusted_backlog: Vec<Abs>;
        if cont_need > Abs::zero() && self.config.footnote.columns.is_none() {
            let shrink = |h: Abs| {
                if h.is_finite() && h > cont_need + Abs::pt(12.0) {
                    h - cont_need
                } else {
                    h
                }
            };
            if !pod.backlog.is_empty() {
                adjusted_backlog = pod.backlog.iter().copied().map(shrink).collect();
                pod.backlog = &adjusted_backlog;
            }
            pod.last = pod.last.map(shrink);
        }
        if let Some(columns) = self.config.footnote.columns {
            let available = pod.size.y + area.footnotes_height - flow_need - separator_need;
            // The compiler's existing right inset narrows each note without
            // changing its width when the page run falls back to one stack.
            pod.size.y = area.footnote_tail(available, columns.count.get(), gap).max(Abs::zero()) - gap;
        } else {
            pod.size.y -= flow_need + separator_need + gap;
        }

        // Only the first fragment competes with the host for the
        // remaining column. Keep the actual frame height for placement.
        let split_room = if pod.may_break() && !area.footnotes.is_empty()
            && self.config.footnote.columns.is_none()
        {
            note_split_room(&elem).filter(|&room| pod.size.y > room).unwrap_or_default()
        } else {
            Abs::zero()
        };
        pod.size.y -= split_room;

        // Layout the footnote entry.
        let frames = layout_footnote(self.engine, self.config, &elem, pod)?.into_frames();

        // Find nested footnotes in the entry.
        let nested = find_in_frames::<FootnoteElem>(&frames);

        // Check if there are any non-empty frames.
        let exist_non_empty_frame = frames.iter().any(|f| !f.is_empty());

        // Extract the first frame.
        let mut iter = frames.into_iter();
        let first = iter.next().unwrap();

        if first.is_empty() && exist_non_empty_frame {
            if defer_queue_on_relayout {
                // Earlier footnotes in this same frame already changed column
                // insertions; relayout first so the host block re-breaks with
                // the updated page height before deciding whether to migrate
                // or queue this footnote.
                return Err(Stop::Relayout(PlacementScope::Column));
            }
            if let Some(cap_opt) = split_cap {
                if let Some(cap) = cap_opt
                    && regions.may_break()
                {
                    return Err(Stop::MigrateFootnote(cap));
                }
                if cap_opt.is_none() && regions.may_progress() {
                    return Err(Stop::Finish(false));
                }
            }
            if migratable && regions.may_progress() {
                return Err(Stop::Finish(false));
            } else if regions.may_progress() || !flow_need.is_zero() {
                if let Some(reject) = self.config.footnote.reject_partition {
                    reject.set(true);
                }
                self.footnote_queue.push(elem);
                return Ok(());
            }
        }

        // Save the separator.
        if let Some(frame) = separator {
            area.push_footnote_separator(self.config, frame);
            regions.size.y -= separator_need;
        }

        // Save the footnote's frame.
        let added_height = area.push_footnote(self.config, first);
        area.skips.push(loc);
        regions.size.y -= added_height;

        // Save the spill.
        if !iter.as_slice().is_empty() {
            // The body must not refill the split slot on relayout. Put it
            // above the separator so the stack remains bottom aligned.
            area.split_clearance = split_room;
            area.bottom_size += split_room;
            regions.size.y -= split_room;
            self.footnote_spill = Some(iter);
        }

        // Lay out nested footnotes.
        for (_, note) in nested {
            match self.footnote(note, regions, flow_need, migratable) {
                // This footnote was already processed or queued.
                Ok(_) => {}
                // Footnotes always request a relayout when processed for the
                // first time, so we ignore a relayout request since we're
                // about to do so afterwards. Without this check, the first
                // inner footnote interrupts processing of the following ones.
                Err(Stop::Relayout(_)) => {}
                // Either of
                // - A `Stop::Finish` indicating that the frame's origin element
                //   should migrate to uphold the footnote invariant.
                // - A fatal error.
                err => return err,
            }
        }

        // Since we laid out a footnote, we need a relayout.
        Err(Stop::Relayout(PlacementScope::Column))
    }

    /// Handles spillover from a footnote.
    fn footnote_spill(
        &mut self,
        mut iter: std::vec::IntoIter<Frame>,
        base: Size,
    ) -> SourceResult<()> {
        let area = &mut self.column_insertions;

        // Create and save the continuation separator (full column width by default).
        let separator =
            layout_footnote_continuation_separator(self.engine, self.config, base)?;
        area.push_footnote_separator(self.config, separator);

        // Save the footnote's frame.
        let frame = iter.next().unwrap();
        area.push_footnote(self.config, frame);

        // Save the spill.
        if !iter.as_slice().is_empty() {
            self.footnote_spill = Some(iter);
        }

        Ok(())
    }

    /// Checks whether an insertion was already processed and doesn't need to be
    /// handled again.
    fn skipped(&self, loc: Location) -> bool {
        self.work.skips.contains(&loc)
            || self.page_insertions.skips.contains(&loc)
            || self.column_insertions.skips.contains(&loc)
    }

    /// The amount of width needed by insertions.
    pub fn insertion_width(&self) -> Abs {
        self.column_insertions.width.max(self.page_insertions.width)
    }
}

/// Lay out the footnote separator, typically a line.
fn layout_footnote_separator(
    engine: &mut Engine,
    config: &Config,
    base: Size,
) -> SourceResult<Frame> {
    crate::layout_frame(
        engine,
        &config.footnote.separator,
        Locator::root(),
        config.shared,
        Region::new(base, Axes::new(config.footnote.expand, false)),
    )
}

/// Lay out the footnote continuation separator used when a footnote spills
/// across pages. Expands a standard horizontal separator rule to 100% column
/// width while preserving stroke, vertical position, and vertical slot height.
fn layout_footnote_continuation_separator(
    engine: &mut Engine,
    config: &Config,
    base: Size,
) -> SourceResult<Frame> {
    if config.footnote.continuation_separator == Some(false) {
        return Ok(Frame::soft(Size::zero()));
    }
    let mut frame = layout_footnote_separator(engine, config, base)?;
    if base.x.is_finite() && base.x > Abs::zero() {
        expand_separator_to_full_width(&mut frame, base.x);
    }
    Ok(frame)
}

/// Expands a single-rule footnote separator frame to `full_width` across the
/// column while keeping its vertical slot height, rule vertical coordinate,
/// stroke, and introspection tags intact. Custom text separators and empty
/// separators are left untouched.
fn expand_separator_to_full_width(frame: &mut Frame, full_width: Abs) {
    if frame_contains_text(frame) {
        return;
    }
    let mut rules: Vec<(Abs, FixedStroke, Span)> = Vec::new();
    let mut non_rule_shapes = 0usize;
    collect_horizontal_rules(frame, Abs::zero(), &mut rules, &mut non_rule_shapes);
    if rules.len() != 1 || non_rule_shapes != 0 {
        return;
    }
    let (rule_y, stroke, span) = rules.pop().unwrap();
    let height = frame.height();
    let mut tags: Vec<(Point, Tag)> = Vec::new();
    collect_tags(frame, Point::zero(), &mut tags);

    let mut expanded = Frame::soft(Size::new(full_width, height));
    if frame.has_baseline() {
        expanded.set_baseline(frame.baseline());
    }
    let line = Geometry::Line(Point::with_x(full_width)).stroked(stroke);
    let mut inserted_line = false;
    for (pos, tag) in tags {
        if !inserted_line && matches!(tag, Tag::End(..)) {
            expanded.push(Point::new(Abs::zero(), rule_y), FrameItem::Shape(line.clone(), span));
            inserted_line = true;
        }
        expanded.push(pos, FrameItem::Tag(tag));
    }
    if !inserted_line {
        expanded.push(Point::new(Abs::zero(), rule_y), FrameItem::Shape(line, span));
    }
    *frame = expanded;
}

fn frame_contains_text(frame: &Frame) -> bool {
    for (_, item) in frame.items() {
        match item {
            FrameItem::Text(_) => return true,
            FrameItem::Group(group) if frame_contains_text(&group.frame) => return true,
            _ => {}
        }
    }
    false
}

fn collect_horizontal_rules(
    frame: &Frame,
    y_offset: Abs,
    rules: &mut Vec<(Abs, FixedStroke, Span)>,
    non_rule_shapes: &mut usize,
) {
    for (pos, item) in frame.items() {
        let y = y_offset + pos.y;
        match item {
            FrameItem::Group(group) => {
                collect_horizontal_rules(&group.frame, y, rules, non_rule_shapes);
            }
            FrameItem::Shape(shape, span) => match shape.geometry {
                Geometry::Line(end)
                    if end.y.abs() <= Abs::pt(0.5) && end.x.abs() > Abs::pt(10.0) =>
                {
                    if let Some(stroke) = shape.stroke.clone() {
                        rules.push((y, stroke, *span));
                    } else {
                        *non_rule_shapes += 1;
                    }
                }
                Geometry::Rect(size)
                    if size.y > Abs::zero()
                        && size.y <= Abs::pt(3.0)
                        && size.x > Abs::pt(10.0) =>
                {
                    let stroke = shape.stroke.clone().unwrap_or_else(|| FixedStroke {
                        paint: shape
                            .fill
                            .clone()
                            .unwrap_or_else(|| FixedStroke::default().paint),
                        thickness: size.y,
                        ..FixedStroke::default()
                    });
                    rules.push((y + size.y / 2.0, stroke, *span));
                }
                _ => {
                    *non_rule_shapes += 1;
                }
            },
            _ => {}
        }
    }
}

fn collect_tags(frame: &Frame, offset: Point, out: &mut Vec<(Point, Tag)>) {
    for (pos, item) in frame.items() {
        let p = offset + *pos;
        match item {
            FrameItem::Group(group) => collect_tags(&group.frame, p, out),
            FrameItem::Tag(tag) => out.push((p, tag.clone())),
            _ => {}
        }
    }
}

/// Lay out a footnote.
fn layout_footnote(
    engine: &mut Engine,
    config: &Config,
    elem: &Packed<FootnoteElem>,
    pod: Regions,
) -> SourceResult<Fragment> {
    let loc = elem.location().unwrap();
    crate::layout_fragment(
        engine,
        &FootnoteEntry::new(elem.clone())
            .pack()
            .spanned(elem.span())
            // We attach a well-known derived location to the entry so that the
            // note can link to this entry without first querying for it.
            .located(loc.variant(1)),
        Locator::synthesize(loc),
        config.shared,
        pod,
    )
    .map(|mut fragment| {
        for frame in &mut fragment {
            frame.set_parent(FrameParent::new(loc, Inherit::No));
        }
        fragment
    })
}

#[derive(Clone)]
pub(super) struct PositionedFloat<'a, 'b> {
    placed: &'b PlacedChild<'a>,
    frame: Frame,
    top: Abs,
    above: Abs,
    gap: Abs,
}

/// A body reference can move after its entry has reduced the column.
/// Keep the state before that entry, including any notes nested in it.
struct NoteReservation {
    location: Location,
    entries: usize,
    height: Abs,
    skips: std::ops::Range<usize>,
    queued: usize,
    had_spill: bool,
}

/// An additive list of insertions.
#[derive(Default)]
struct Insertions<'a, 'b> {
    positioned: Option<PositionedFloat<'a, 'b>>,
    top_floats: Vec<(&'b PlacedChild<'a>, Frame)>,
    bottom_floats: Vec<(&'b PlacedChild<'a>, Frame)>,
    footnotes: Vec<Frame>,
    reservations: Vec<NoteReservation>,
    footnotes_height: Abs,
    split_clearance: Abs,
    footnote_separator: Option<Frame>,
    top_size: Abs,
    bottom_size: Abs,
    width: Abs,
    skips: Vec<Location>,
}

impl<'a, 'b> Insertions<'a, 'b> {
    /// Add a float to the top or bottom area.
    fn push_float(
        &mut self,
        placed: &'b PlacedChild<'a>,
        frame: Frame,
        align_y: FixedAlignment,
    ) {
        self.width.set_max(frame.width());

        let amount = frame.height() + placed.clearance;
        let pair = (placed, frame);

        if align_y == FixedAlignment::Start {
            self.top_size += amount;
            self.top_floats.push(pair);
        } else {
            self.bottom_size += amount;
            self.bottom_floats.push(pair);
        }
    }

    /// Add a footnote to the bottom area.
    fn push_footnote(&mut self, config: &Config, frame: Frame) -> Abs {
        self.width.set_max(frame.width());
        let gap = config.footnote.gap;
        let entry_height = gap + frame.height();
        self.footnotes.push(frame);
        let added = config.footnote.columns.map_or(entry_height, |columns| {
            let stacked = self.footnotes_height + entry_height;
            let height = self.balanced_footnote_height(columns.count.get(), gap, stacked);
            (height - self.footnotes_height).max(Abs::zero())
        });
        self.footnotes_height += added;
        self.bottom_size += added;
        added
    }

    /// Greedily fill ordered columns to a prescribed height and return the
    /// largest entry that fits after all entries already accepted on the page.
    fn footnote_tail(&self, cap: Abs, columns: usize, gap: Abs) -> Abs {
        let mut remaining = cap;
        let mut column = 1;
        for frame in &self.footnotes {
            let height = gap + frame.height();
            if !remaining.fits(height) {
                column += 1;
                remaining = cap;
            }
            if column > columns || !remaining.fits(height) {
                return -Abs::inf();
            }
            remaining -= height;
        }
        if column < columns { cap } else { remaining }
    }

    /// Find the smallest height allowing the accepted notes to fit into
    /// contiguous, top-aligned columns. The height never shrinks on append.
    fn balanced_footnote_height(&self, columns: usize, gap: Abs, mut max: Abs) -> Abs {
        let mut min = self.footnotes_height.max(
            self.footnotes.iter().map(|frame| frame.height() + gap).max().unwrap_or_default()
        );
        for _ in 0..24 {
            if max - min <= Abs::pt(0.001) {
                break;
            }
            let mid = (min + max) / 2.0;
            if self.footnote_tail(mid, columns, gap) >= Abs::zero() {
                max = mid;
            } else {
                min = mid;
            }
        }
        max
    }

    /// Add a footnote separator to the bottom area.
    fn push_footnote_separator(&mut self, config: &Config, frame: Frame) {
        self.width.set_max(frame.width());
        self.bottom_size += config.footnote.clearance + frame.height();
        self.footnote_separator = Some(frame);
    }

    /// The combined height of the top and bottom area (including clearances).
    /// Subtracting this from the total region size yields the available space
    /// for distribution.
    fn height(&self) -> Abs {
        self.top_size + self.bottom_size
    }

    /// Produce a frame for the full region based on the `inner` frame produced
    /// by distribution or column layout.
    fn finalize(self, work: &mut Work, config: &Config, inner: Frame) -> Frame {
        work.extend_skips(&self.skips);

        if self.top_floats.is_empty()
            && self.bottom_floats.is_empty()
            && self.footnote_separator.is_none()
            && self.footnotes.is_empty()
        {
            return inner;
        }

        let size = inner.size() + Size::with_y(self.height());

        let mut output = Frame::soft(size);
        let mut offset_top = Abs::zero();
        let mut offset_bottom = size.y - self.bottom_size;

        for (placed, frame) in self.top_floats {
            let x = placed.align_x.position(size.x - frame.width());
            let y = offset_top;
            let delta = placed.delta.zip_map(size, Rel::relative_to).to_point();
            offset_top += frame.height() + placed.clearance;
            output.push_frame(Point::new(x, y) + delta, frame);
        }

        // Technically, if the flow has floats and footnotes, it's probably not
        // going to be within a block but correspond to the main page flow,
        // where the baseline doesn't matter. However, we'd keep the baseline
        // correct anyways in case future enhancements enable deeper
        // manipulation of this flow.
        if inner.has_baseline() {
            output.set_baseline(self.top_size + inner.baseline());
        }

        output.push_frame(Point::with_y(self.top_size), inner);

        // We put floats first and then footnotes. This differs from what LaTeX
        // does and is a little inconsistent w.r.t column vs page floats (page
        // floats are below footnotes because footnotes are per column), but
        // it's what most people (including myself) seem to intuitively expect.
        // We experimented with the LaTeX ordering in 0.12.0-rc1, but folks were
        // surprised and considered this strange. In LaTeX, it can be changed
        // with `\usepackage[bottom]{footmisc}`. We could also consider adding
        // configuration in the future.
        for (placed, frame) in self.bottom_floats {
            offset_bottom += placed.clearance;
            let x = placed.align_x.position(size.x - frame.width());
            let y = offset_bottom;
            let delta = if placed.positioned_float().is_some() {
                Point::zero()
            } else if placed.column_table_gaps().is_some() {
                Point::with_x(placed.delta.x.relative_to(size.x))
            } else {
                placed.delta.zip_map(size, Rel::relative_to).to_point()
            };
            offset_bottom += frame.height();
            output.push_frame(Point::new(x, y) + delta, frame);
        }

        if let Some(frame) = self.footnote_separator {
            offset_bottom += config.footnote.clearance + self.split_clearance;
            let y = offset_bottom;
            offset_bottom += frame.height();
            output.push_frame(Point::with_y(y), frame);
        }

        let gap = config.footnote.gap;
        if let Some(columns) = config.footnote.columns {
            let step = columns.width(size.x) + columns.gutter;
            let mut used = Abs::zero();
            let mut index = 0;
            for frame in self.footnotes {
                let height = gap + frame.height();
                if !self.footnotes_height.fits(used + height) {
                    index += 1;
                    used = Abs::zero();
                }
                let index = if config.columns.dir == Dir::LTR {
                    index
                } else {
                    columns.count.get() - 1 - index
                };
                output.push_frame(Point::new(step * index as f64, offset_bottom + used + gap), frame);
                used += height;
            }
            if columns.separator && !self.footnotes_height.is_zero() {
                let stroke = FixedStroke { thickness: Abs::pt(0.75), ..FixedStroke::default() };
                for index in 1..columns.count.get() {
                    let x = step * index as f64 - columns.gutter / 2.0;
                    let shape = Geometry::Line(Point::with_y(self.footnotes_height)).stroked(stroke.clone());
                    output.push(Point::new(x, offset_bottom), FrameItem::Shape(shape, Span::detached()));
                }
            }
        } else {
            for frame in self.footnotes {
                offset_bottom += gap;
                let y = offset_bottom;
                offset_bottom += frame.height();
                output.push_frame(Point::with_y(y), frame);
            }
        }

        output
    }
}

/// Lay out the given collected lines' line numbers to an output frame.
///
/// The numbers are placed either on the left margin (left border of the frame)
/// or on the right margin (right border). Before they are placed, a line number
/// counter reset is inserted if we're in the first column of the page being
/// currently laid out and the user requested for line numbers to be reset at
/// the start of every page.
fn layout_line_numbers(
    engine: &mut Engine,
    config: &Config,
    line_config: &LineNumberConfig,
    locator: Locator,
    column: usize,
    output: &mut Frame,
) -> SourceResult<()> {
    let mut locator = locator.split();

    // Reset page-scoped line numbers if currently at the first column.
    if column == 0 && line_config.scope == LineNumberingScope::Page {
        let reset = layout_line_number_reset(engine, config, &mut locator)?;
        output.push_frame(Point::zero(), reset);
    }

    // Find all line markers.
    let mut lines = find_in_frame::<ParLineMarker>(output);
    if lines.is_empty() {
        return Ok(());
    }

    // Assume the line numbers aren't sorted by height. They must be sorted so
    // we can deduplicate line numbers below based on vertical proximity.
    lines.sort_by_key(|&(y, _)| y);

    // Used for horizontal alignment.
    let mut max_number_width = Abs::zero();

    // This is used to skip lines that are too close together.
    let mut prev_bottom = None;

    // Buffer line number frames so we can align them horizontally later before
    // placing, based on the width of the largest line number.
    let mut line_numbers = vec![];

    // Layout the lines.
    for &(y, ref marker) in &lines {
        if prev_bottom.is_some_and(|bottom| y < bottom) {
            // Lines are too close together. Display as the same line number.
            continue;
        }

        // Layout the number and record its width in search of the maximum.
        let frame = layout_line_number(engine, config, &mut locator, &marker.numbering)?;

        // Note that this line.y is larger than the previous due to sorting.
        // Therefore, the check at the top of the loop ensures no line numbers
        // will reasonably intersect with each other. We enforce a minimum
        // spacing of 1pt between consecutive line numbers in case a zero-height
        // frame is used.
        prev_bottom = Some(y + frame.height().max(Abs::pt(1.0)));
        max_number_width.set_max(frame.width());
        line_numbers.push((y, marker, frame));
    }

    for (y, marker, frame) in line_numbers {
        // The last column will always place line numbers at the end
        // margin. This should become configurable in the future.
        let margin = {
            let opposite =
                config.columns.count >= 2 && column + 1 == config.columns.count;
            if opposite { OuterHAlignment::End } else { marker.number_margin }
                .resolve(config.shared)
        };

        // Determine how much space to leave between the column and the number.
        let clearance = match marker.number_clearance {
            Smart::Auto => line_config.default_clearance,
            Smart::Custom(rel) => rel.resolve(config.shared),
        };

        // Compute the base X position.
        let x = match margin {
            // Move the number to the left of the left edge (at 0pt) by the maximum
            // width and the clearance.
            FixedAlignment::Start => -max_number_width - clearance,
            // Move the number to the right edge and add clearance.
            FixedAlignment::End => output.width() + clearance,
            // Can't happen due to `OuterHAlignment`.
            FixedAlignment::Center => unreachable!(),
        };

        // Determine how much to shift the number due to its alignment.
        let shift = {
            let align = marker
                .number_align
                .map(|align| align.resolve(config.shared))
                .unwrap_or_else(|| margin.inv());
            align.position(max_number_width - frame.width())
        };

        // Compute the final position of the number and add it to the output.
        let pos = Point::new(x + shift, y);
        output.push_frame(pos, frame);
    }

    Ok(())
}

/// Creates a frame that resets the line number counter.
fn layout_line_number_reset(
    engine: &mut Engine,
    config: &Config,
    locator: &mut SplitLocator,
) -> SourceResult<Frame> {
    let counter = Counter::of(ParLineMarker::ELEM);
    let update = CounterUpdate::Set(CounterState::init(false));
    let content = counter.update(Span::detached(), update);
    crate::layout_frame(
        engine,
        &content,
        locator.next(&()),
        config.shared,
        Region::new(Axes::splat(Abs::zero()), Axes::splat(false)),
    )
}

/// Layout the line number associated with the given line marker.
///
/// Produces a counter update and counter display with counter key
/// `ParLineMarker`. We use `ParLineMarker` as it is an element which is not
/// exposed to the user and we don't want to expose the line number counter at
/// the moment, given that its semantics are inconsistent with that of normal
/// counters (the counter is updated based on height and not on frame order /
/// layer). When we find a solution to this, we should switch to a counter on
/// `ParLine` instead, thus exposing the counter as `counter(par.line)` to the
/// user.
fn layout_line_number(
    engine: &mut Engine,
    config: &Config,
    locator: &mut SplitLocator,
    numbering: &Numbering,
) -> SourceResult<Frame> {
    let counter = Counter::of(ParLineMarker::ELEM);
    let update = CounterUpdate::Step(NonZeroUsize::ONE);
    let numbering = Smart::Custom(numbering.clone());

    // Combine counter update and display into the content we'll layout.
    let content = Content::sequence(vec![
        counter.clone().update(Span::detached(), update),
        CounterDisplayElem::new(counter, numbering, false).pack(),
    ]);
    let content = content.artifact(ArtifactKind::LineNumber);

    // Layout the number.
    let mut frame = crate::layout_frame(
        engine,
        &content,
        locator.next(&()),
        config.shared,
        Region::new(Axes::splat(Abs::inf()), Axes::splat(false)),
    )?;

    // Ensure the baseline of the line number aligns with the line's baseline.
    frame.translate(Point::with_y(-frame.baseline()));

    Ok(frame)
}

/// Collect all matching elements and their vertical positions in the frame.
///
/// On each subframe we encounter, we add that subframe's position to `prev_y`,
/// until we reach a tag, at which point we add the tag's position and finish.
/// That gives us the absolute height of the tag from the start of the root
/// frame.
fn find_in_frame<T: NativeElement>(frame: &Frame) -> Vec<(Abs, Packed<T>)> {
    let mut output = vec![];
    find_in_frame_impl(&mut output, frame, Abs::zero());
    output
}

/// Collect all matching elements and their vertical positions in the frames.
fn find_in_frames<T: NativeElement>(frames: &[Frame]) -> Vec<(Abs, Packed<T>)> {
    let mut output = vec![];
    for frame in frames {
        find_in_frame_impl(&mut output, frame, Abs::zero());
    }
    output
}

fn find_in_frame_impl<T: NativeElement>(
    output: &mut Vec<(Abs, Packed<T>)>,
    frame: &Frame,
    y_offset: Abs,
) {
    for (pos, item) in frame.items() {
        let y = y_offset + pos.y;
        match item {
            FrameItem::Group(group) => find_in_frame_impl(output, &group.frame, y),
            FrameItem::Tag(Tag::Start(elem, _)) => {
                if let Some(elem) = elem.to_packed::<T>() {
                    output.push((y, elem.clone()));
                }
            }
            _ => {}
        }
    }
}

/// Collect footnotes inside `frame` together with an optional vertical split cap
/// (`Some(cap)`) that excludes the line/item hosting the footnote while keeping
/// preceding lines in the same breakable block. `None` means the footnote sits
/// in the first line/item of the block, so only whole-block migration applies.
fn find_footnotes_with_cap(
    output: &mut Vec<(Abs, Option<Abs>, Packed<FootnoteElem>)>,
    frame: &Frame,
    y_offset: Abs,
    split_cap: Option<Abs>,
) {
    let has_direct_text = frame
        .items()
        .any(|(_, item)| matches!(item, FrameItem::Text(_)));
    let mut min_prev_mid: Option<Abs> = None;
    for (pos, item) in frame.items() {
        let y = y_offset + pos.y;
        match item {
            FrameItem::Group(group) => {
                let child_cap = if !has_direct_text
                    && min_prev_mid.is_some_and(|mid| mid <= pos.y + Abs::pt(0.5))
                {
                    let bottom = y + group.frame.height();
                    Some((bottom - Abs::pt(0.5)).max(Abs::zero()))
                } else {
                    split_cap
                };
                find_footnotes_with_cap(output, &group.frame, y, child_cap);
                if !group.frame.is_empty() && group.frame.height() > Abs::zero() {
                    let mid = pos.y + group.frame.height() * 0.5;
                    min_prev_mid = Some(match min_prev_mid {
                        Some(prev) => prev.min(mid),
                        None => mid,
                    });
                }
            }
            FrameItem::Tag(Tag::Start(elem, _)) => {
                if let Some(elem) = elem.to_packed::<FootnoteElem>() {
                    output.push((y, split_cap, elem.clone()));
                }
            }
            _ => {}
        }
    }
}

fn note_split_room(note: &FootnoteElem) -> Option<Abs> {
    use typst_library::foundations::SequenceElem;
    use typst_library::model::FootnoteBody;
    let FootnoteBody::Content(body) = &note.body else { return None };
    let head = body.to_packed::<SequenceElem>()?.children.first()?;
    let value = super::metadata_string(head)?.strip_prefix("dc-note-split-room:")?;
    let pt = value.parse::<f64>().ok()?;
    (pt.is_finite() && pt > 0.0).then(|| Abs::pt(pt))
}

#[cfg(test)]
mod tests {
    use super::*;
    use typst_library::introspection::Location;
    use typst_library::layout::GroupItem;
    use typst_library::model::FootnoteBody;
    use typst_library::visualize::Shape;

    fn make_footnote_tag() -> Tag {
        let elem = FootnoteElem::new(FootnoteBody::Content(Content::empty()))
            .pack()
            .located(Location::new(42));
        Tag::Start(
            elem,
            typst_library::introspection::TagFlags {
                introspectable: true,
                tagged: false,
            },
        )
    }

    #[test]
    fn continuation_separator_expands_nested_rtl_rule_to_full_width() {
        let stroke = FixedStroke {
            thickness: Abs::pt(0.55),
            ..FixedStroke::default()
        };
        let mut inner = Frame::soft(Size::new(Abs::pt(144.0), Abs::pt(1.0)));
        inner.push(
            Point::new(Abs::zero(), Abs::pt(0.5)),
            FrameItem::Shape(
                Geometry::Line(Point::with_x(Abs::pt(144.0))).stroked(stroke.clone()),
                Span::detached(),
            ),
        );

        // Wrap in a padded right-aligned group (height 12pt, rule at x=324pt, y=0.5pt).
        let mut outer = Frame::soft(Size::new(Abs::pt(468.0), Abs::pt(12.0)));
        outer.push_frame(Point::new(Abs::pt(324.0), Abs::pt(0.0)), inner);

        expand_separator_to_full_width(&mut outer, Abs::pt(468.0));

        assert!((outer.width().to_pt() - 468.0).abs() < 1e-6);
        assert!((outer.height().to_pt() - 12.0).abs() < 1e-6);
        let shapes: Vec<(Point, &Shape)> = outer
            .items()
            .filter_map(|(pos, item)| match item {
                FrameItem::Shape(shape, _) => Some((*pos, shape)),
                _ => None,
            })
            .collect();
        assert_eq!(shapes.len(), 1);
        assert!((shapes[0].0.x.to_pt() - 0.0).abs() < 1e-6);
        assert!((shapes[0].0.y.to_pt() - 0.5).abs() < 1e-6);
        match shapes[0].1.geometry {
            Geometry::Line(end) => {
                assert!((end.x.to_pt() - 468.0).abs() < 1e-6);
                assert!(end.y.to_pt().abs() < 1e-6);
            }
            ref other => panic!("expected Geometry::Line, got {other:?}"),
        }
        assert_eq!(
            shapes[0].1.stroke.as_ref().map(|s| s.thickness),
            Some(Abs::pt(0.55))
        );
    }

    #[test]
    fn continuation_separator_leaves_empty_and_multi_shape_frames_untouched() {
        let mut empty = Frame::soft(Size::new(Abs::pt(100.0), Abs::pt(8.0)));
        expand_separator_to_full_width(&mut empty, Abs::pt(468.0));
        assert_eq!(empty.items().count(), 0);
        assert!((empty.width().to_pt() - 100.0).abs() < 1e-6);

        let mut two_lines = Frame::soft(Size::new(Abs::pt(144.0), Abs::pt(6.0)));
        let line = Geometry::Line(Point::with_x(Abs::pt(144.0))).stroked(FixedStroke::default());
        two_lines.push(Point::new(Abs::zero(), Abs::pt(1.0)), FrameItem::Shape(line.clone(), Span::detached()));
        two_lines.push(Point::new(Abs::zero(), Abs::pt(4.0)), FrameItem::Shape(line, Span::detached()));
        expand_separator_to_full_width(&mut two_lines, Abs::pt(468.0));
        assert!((two_lines.width().to_pt() - 144.0).abs() < 1e-6);
    }

    #[test]
    fn find_footnotes_with_cap_distinguishes_first_and_subsequent_lines() {
        let mut line1 = Frame::soft(Size::new(Abs::pt(300.0), Abs::pt(14.0)));
        line1.push(Point::new(Abs::pt(10.0), Abs::pt(10.0)), FrameItem::Tag(make_footnote_tag()));

        let mut line2 = Frame::soft(Size::new(Abs::pt(300.0), Abs::pt(14.0)));
        line2.push(Point::new(Abs::pt(10.0), Abs::pt(10.0)), FrameItem::Tag(make_footnote_tag()));

        let mut block = Frame::soft(Size::new(Abs::pt(300.0), Abs::pt(30.0)));
        block.push(Point::new(Abs::zero(), Abs::pt(0.0)), FrameItem::Group(GroupItem::new(line1)));
        block.push(Point::new(Abs::zero(), Abs::pt(16.0)), FrameItem::Group(GroupItem::new(line2)));

        let mut found = Vec::new();
        find_footnotes_with_cap(&mut found, &block, Abs::zero(), None);
        assert_eq!(found.len(), 2);
        // First line has no preceding lines -> whole-block migration only (`None`).
        assert_eq!(found[0].1, None);
        assert!((found[0].0.to_pt() - 10.0).abs() < 1e-6);
        // Second line (`y=16..30`) yields a split cap just below its bottom (`29.5pt`).
        let cap = found[1].1.expect("expected split cap for second line");
        assert!((cap.to_pt() - 29.5).abs() < 1e-6);
        assert!((found[1].0.to_pt() - 26.0).abs() < 1e-6);
    }

    #[test]
    fn find_footnotes_with_cap_ignores_horizontal_siblings_on_same_line() {
        let left_box = Frame::soft(Size::new(Abs::pt(80.0), Abs::pt(14.0)));
        let mut right_box = Frame::soft(Size::new(Abs::pt(80.0), Abs::pt(14.0)));
        right_box.push(Point::new(Abs::pt(5.0), Abs::pt(10.0)), FrameItem::Tag(make_footnote_tag()));

        let mut single_line = Frame::soft(Size::new(Abs::pt(200.0), Abs::pt(14.0)));
        single_line.push(Point::new(Abs::pt(0.0), Abs::pt(0.0)), FrameItem::Group(GroupItem::new(left_box)));
        single_line.push(Point::new(Abs::pt(90.0), Abs::pt(0.0)), FrameItem::Group(GroupItem::new(right_box)));

        let mut found = Vec::new();
        find_footnotes_with_cap(&mut found, &single_line, Abs::zero(), None);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, None);
    }
}
