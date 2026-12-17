use typst_library::introspection::Tag;
use typst_library::layout::PlacementScope;
use typst_library::layout::{
    Abs, Axes, FixedAlignment, Fr, Frame, FrameItem, Point, Region, Regions, Rel, Size,
};
use typst_utils::Numeric;

use super::exclusions::{self, ActiveExclusion, AutoTableExclusionMode, ExclusionSpec};
use super::{
    Child, Composer, DeferredTableSpill, FlowResult, LineChild, MultiChild, MultiSpill, ParChild,
    ParSpill, PlacedChild, SingleChild, Stop, Work,
};

/// Distributes as many children as fit from `composer.work` into the first
/// region and returns the resulting frame.
pub fn distribute(composer: &mut Composer, regions: Regions) -> FlowResult<Frame> {
    distribute_with_break(composer, regions).map(|(frame, _)| frame)
}

/// Reports explicit region breaks so a physical page split can respect them.
pub fn distribute_with_break(
    composer: &mut Composer,
    regions: Regions,
) -> FlowResult<(Frame, bool)> {
    let page_wrap_origin = composer.page_wrap_origin();
    let exclusions = page_wrap_origin.map_or_else(Vec::new, |origin| {
        composer.page_wrap_bands.iter().map(|(_, band)| band.shifted(origin)).collect()
    });
    let mut distributor = Distributor {
        composer,
        regions,
        initial_height: regions.size.y,
        items: vec![],
        exclusions,
        page_wrap_origin,
        spacer_barriers: vec![],
        defer_tb_places: 0,
        sticky: None,
        stickable: None,
    };
    let init = distributor.snapshot();
    let (forced, explicit_break) = match distributor.run() {
        Ok(()) => (distributor.composer.work.done(), false),
        Err(Stop::Finish(forced)) => (forced, forced),
        Err(err) => return Err(err),
    };
    let region = Region::new(regions.size, regions.expand);
    distributor.finalize(region, init, forced).map(|frame| (frame, explicit_break))
}

/// State for distribution.
///
/// See [Composer] regarding lifetimes.
struct Distributor<'a, 'b, 'x, 'y, 'z> {
    /// The composer that is used to handle insertions.
    composer: &'z mut Composer<'a, 'b, 'x, 'y>,
    /// Regions which are continuously shrunk as new items are added.
    regions: Regions<'z>,
    /// Height before any content was distributed.
    initial_height: Abs,
    /// Already laid out items, not yet aligned.
    items: Vec<Item<'a, 'b>>,
    /// Active rectangular float exclusion zones in this region's coordinates.
    exclusions: Vec<ActiveExclusion>,
    page_wrap_origin: Option<Abs>,
    /// Active vertical bottom barriers `(remaining_spacer_blocks, y_end)` from
    /// anchor-relative floating tables followed by empty spacer paragraphs.
    spacer_barriers: Vec<(usize, Abs)>,
    /// Number of upcoming non-floating `#place(...)` children paired with
    /// `TopBottom` exclusions deferred to the next region.
    defer_tb_places: usize,
    /// A snapshot which can be restored to migrate a suffix of sticky blocks to
    /// the next region.
    sticky: Option<DistributionSnapshot<'a, 'b>>,
    /// Whether the current group of consecutive sticky blocks are still sticky
    /// and may migrate with the attached frame. This is `None` while we aren't
    /// processing sticky blocks. On the first sticky block, this will become
    /// `Some(true)` if migrating sticky blocks as usual would make a
    /// difference - this is given by `regions.may_progress()`. Otherwise, it
    /// is set to `Some(false)`, which is usually the case when the first
    /// sticky block in the group is at the very top of the page (then,
    /// migrating it would just lead us back to the top of the page, leading
    /// to an infinite loop). In that case, all sticky blocks of the group are
    /// also disabled, until this is reset to `None` on the first non-sticky
    /// frame we find.
    ///
    /// While this behavior of disabling stickiness of sticky blocks at the
    /// very top of the page may seem non-ideal, it is only problematic (that
    /// is, may lead to orphaned sticky blocks / headings) if the combination
    /// of 'sticky blocks + attached frame' doesn't fit in one page, in which
    /// case there is nothing Typst can do to improve the situation, as sticky
    /// blocks are supposed to always be in the same page as the subsequent
    /// frame, but that is impossible in that case, which is thus pathological.
    stickable: Option<bool>,
}

/// A snapshot of the distribution state.
struct DistributionSnapshot<'a, 'b> {
    work: Work<'a, 'b>,
    items: usize,
    exclusions: Vec<ActiveExclusion>,
    spacer_barriers: Vec<(usize, Abs)>,
    defer_tb_places: usize,
}

/// A laid out item in a distribution.
enum Item<'a, 'b> {
    /// An introspection tag.
    Tag(&'a Tag),
    /// Absolute spacing and its weakness level.
    Abs(Abs, u8),
    /// Fractional spacing or a fractional block.
    Fr(Fr, u8, Option<&'b SingleChild<'a>>),
    /// A frame for a laid out line or block.
    Frame(Frame, Axes<FixedAlignment>),
    /// A frame for an absolutely (not floatingly) placed child (`ignore_dy` is
    /// true for continuation frames of a split side-wrapped floating table).
    Placed(Frame, &'b PlacedChild<'a>, bool),
}

impl Item<'_, '_> {
    /// Whether this item should be migrated to the next region if the region
    /// consists solely of such items.
    fn migratable(&self) -> bool {
        match self {
            Self::Tag(_) => true,
            Self::Frame(frame, _) => {
                frame.size().is_zero()
                    && frame.items().all(|(_, item)| {
                        matches!(item, FrameItem::Link(_, _) | FrameItem::Tag(_))
                    })
            }
            Self::Placed(_, placed, ignore_dy) => !ignore_dy && !placed.float,
            _ => false,
        }
    }
}

impl<'a, 'b> Distributor<'a, 'b, '_, '_, '_> {
    /// Distributes content into the region.
    fn run(&mut self) -> FlowResult<()> {
        // Activate any `TopBottom` float exclusions and their paired placed
        // frames deferred from the end of the previous region.
        if !self.composer.work.deferred_tb.specs.is_empty()
            || !self.composer.work.deferred_tb.placed.is_empty()
        {
            let deferred = std::mem::take(&mut self.composer.work.deferred_tb);
            let cur_y = self.cur_y();
            for spec in deferred.specs {
                self.exclusions.push(ActiveExclusion {
                    side: spec.side,
                    y_start: cur_y + spec.y_start,
                    y_end: cur_y + spec.y_end,
                    inset: spec.inset,
                });
            }
            for placed in deferred.placed {
                self.placed(placed)?;
            }
        }

        // Place continuation fragment of a side-wrapped floating table that
        // split across the previous page break, and wrap text beside it.
        if let Some(mut spill) = self.composer.work.deferred_tbl_spill.take()
            && !spill.frames.is_empty()
        {
            let frame = spill.frames.remove(0);
            let cur_y = self.cur_y();
            let y_end = frame.height() + spill.excl.bot_pad;
            if let Some(side) = spill.excl.side() {
                self.exclusions.push(ActiveExclusion {
                    side,
                    y_start: cur_y,
                    y_end: cur_y + y_end,
                    inset: spill.excl.inset,
                });
            }
            self.items.push(Item::Placed(frame, spill.placed, true));
            if !spill.frames.is_empty() {
                self.composer.work.deferred_tbl_spill = Some(spill);
                return Err(Stop::Finish(false));
            }
        }

        // First, handle spill of a breakable block.
        if let Some(spill) = self.composer.work.spill.take() {
            self.multi_spill(spill)?;
        }

        // Next, handle leftover lines from a lazily laid-out paragraph.
        if let Some(par_spill) = self.composer.work.par_spill.take() {
            self.par_spill(par_spill)?;
        }

        // If spill are taken care of, process children until no space is left
        // or no children are left.
        while let Some(child) = self.composer.work.head() {
            self.child(child)?;
            self.composer.work.advance();
        }

        Ok(())
    }

    /// Current vertical cursor from the top of this region.
    fn cur_y(&self) -> Abs {
        self.initial_height - self.regions.size.y
    }

    /// Returns active float exclusions shifted relative to the current `cur_y`,
    /// clamped to the remaining height of this region so lines spilling to the
    /// next page return to full width.
    fn active_exclusions(&self) -> Vec<ActiveExclusion> {
        if self.exclusions.is_empty() {
            return Vec::new();
        }
        let cur_y = self.cur_y();
        let rem_h = self.regions.size.y;
        self.exclusions
            .iter()
            .filter_map(|e| {
                let mut shifted = e.shifted(cur_y);
                if rem_h.is_finite() {
                    shifted.y_end = shifted.y_end.min(rem_h);
                }
                (shifted.y_end > Abs::pt(0.1) && shifted.y_end > shifted.y_start)
                    .then_some(shifted)
            })
            .collect()
    }

    /// Processes a single child.
    ///
    /// - Returns `Ok(())` if the child was successfully processed.
    /// - Returns `Err(Stop::Finish)` if a region break should be triggered.
    /// - Returns `Err(Stop::Relayout(_))` if the region needs to be relayouted
    ///   due to an insertion (float/footnote).
    /// - Returns `Err(Stop::Error(_))` if there was a fatal error.
    fn child(&mut self, child: &'b Child<'a>) -> FlowResult<()> {
        if matches!(child, Child::Single(_) | Child::Multi(_))
            && self.composer.config.mode == super::FlowMode::Root
            && self.cur_y() == Abs::zero()
            && self.composer.work.tags.iter().rev().find_map(|tag| match tag {
                Tag::Start(content, _) => super::metadata_string(content),
                _ => None,
            }) == Some("dc-table-page-spacer")
        {
            self.flush_tags();
            return Ok(());
        }
        match child {
            Child::Tag(tag) => self.tag(tag),
            Child::Rel(amount, weakness) => self.rel(*amount, *weakness),
            Child::Fr(fr, weakness) => self.fr(*fr, *weakness),
            Child::Line(line) => self.line(line)?,
            Child::Par(par) => self.par(par)?,
            Child::Exclusion(spec) => self.exclusion(*spec)?,
            Child::Single(single) => self.single(single)?,
            Child::Multi(multi) => self.multi(multi)?,
            Child::Placed(placed) => self.placed(placed)?,
            Child::Flush => self.flush()?,
            Child::Break(weak) => self.break_(*weak)?,
        }
        Ok(())
    }

    /// Registers a rectangular float exclusion zone at the current vertical offset.
    fn exclusion(&mut self, spec: ExclusionSpec) -> FlowResult<()> {
        let is_tb = spec.side == exclusions::ExclusionSide::TopBottom;
        let overflow = spec.need > Abs::zero() && !self.regions.size.y.fits(spec.need);
        if (overflow || (is_tb && self.defer_tb_places > 0)) && self.regions.may_progress() {
            if is_tb
                && self.cur_y() > Abs::pt(0.5)
                && (self.defer_tb_places > 0 || spec.y_start > Abs::pt(2.0))
            {
                // MS Word `wrapTopAndBottom` anchored to a paragraph: when the
                // picture starts below the paragraph's opening line (`y_start > 2pt`)
                // and does not fit in the remaining page height, the anchor
                // paragraph still starts on the current page while the picture
                // and its exclusion band defer to the top of the next page.
                // When `y_start <= 2pt`, no line of the anchor paragraph fits
                // above the graphic, so both move together to the next page.
                self.composer.work.deferred_tb.specs.push(spec);
                self.defer_tb_places += 1;
                return Ok(());
            }
            if overflow {
                return Err(Stop::Finish(false));
            }
        }
        let cur_y = self.cur_y();
        let mut band = ActiveExclusion {
            side: spec.side,
            y_start: cur_y + spec.y_start,
            y_end: cur_y + spec.y_end,
            inset: spec.inset,
        };
        if let Some((page_y, origin)) = spec.page_y.zip(self.page_wrap_origin) {
            let anchor = self.composer.work.children.len();
            if self.composer.page_wrap_bands.iter().any(|(key, _)| *key == anchor) {
                return Ok(());
            }
            let page_band = ActiveExclusion {
                y_start: page_y,
                y_end: page_y + (spec.y_end - spec.y_start),
                ..band
            };
            band = page_band.shifted(origin);
            if cur_y > Abs::zero() && band.y_start < cur_y && band.y_end > Abs::zero()
                && !self.composer.rejected_page_wraps.contains(&anchor)
            {
                self.composer.page_wrap_bands.push((anchor, page_band));
                return Err(Stop::Relayout(PlacementScope::Column));
            }
        }
        self.exclusions.push(band);
        Ok(())
    }

    /// Lazily lays out a paragraph under active float exclusions and distributes its lines.
    fn par(&mut self, par: &'b ParChild<'a>) -> FlowResult<()> {
        self.apply_spacer_barriers()?;
        self.rel(par.spacing.into(), 4);
        let active = self.active_exclusions();
        let lines = par.layout(self.composer.engine, self.regions.base(), active)?;
        self.par_lines(ParSpill {
            lines,
            leading: par.leading,
            trailing_spacing: par.spacing,
        }, true)
    }

    /// A resumed paragraph has already been consumed from the child list.
    fn par_spill(&mut self, spill: ParSpill) -> FlowResult<()> {
        self.par_lines(spill, false)
    }

    fn par_lines(&mut self, mut spill: ParSpill, fresh: bool) -> FlowResult<()> {
        for i in 0..spill.lines.len() {
            if i > 0 {
                self.rel(spill.leading.into(), 5);
            }
            let had_sticky = self.sticky.is_some();
            if let Err(err) = self.line(&spill.lines[i]) {
                if matches!(err, Stop::Finish(false)) && (!fresh || i > 0) {
                    spill.lines = spill.lines.split_off(i);
                    self.composer.work.par_spill = Some(spill);
                    if fresh {
                        self.composer.work.advance();
                    }
                }
                return Err(err);
            }

            // The snapshot has the right frames, but its child cursor is
            // paragraph-granular. Resume at the first linked line, preserving
            // any earlier checkpoint in the same chain. An untouched paragraph
            // can still be laid out afresh against the next column's exclusions.
            if !had_sticky && let Some(snapshot) = &mut self.sticky {
                if fresh && i == 0 {
                    continue;
                }
                if fresh {
                    snapshot.work.advance();
                }
                snapshot.work.par_spill = Some(ParSpill {
                    lines: spill.lines[i..].to_vec(),
                    leading: spill.leading,
                    trailing_spacing: spill.trailing_spacing,
                });
            }
        }
        self.rel(spill.trailing_spacing.into(), 4);
        Ok(())
    }

    /// Processes a tag.
    fn tag(&mut self, tag: &'a Tag) {
        self.composer.work.tags.push(tag);
    }

    /// Generate items for pending tags.
    fn flush_tags(&mut self) {
        if !self.composer.work.tags.is_empty() {
            let tags = &mut self.composer.work.tags;
            self.items.extend(tags.iter().copied().map(Item::Tag));
            tags.clear();
        }
    }

    /// Processes relative spacing.
    fn rel(&mut self, amount: Rel<Abs>, weakness: u8) {
        let amount = amount.relative_to(self.regions.base().y);
        if weakness > 0 && !self.keep_weak_rel_spacing(amount, weakness) {
            return;
        }

        self.regions.size.y -= amount;
        self.items.push(Item::Abs(amount, weakness));
    }

    /// Processes fractional spacing.
    fn fr(&mut self, fr: Fr, weakness: u8) {
        if weakness > 0 && !self.keep_weak_fr_spacing(fr, weakness) {
            return;
        }

        // If we decided to keep the fr spacing, it's safe to trim previous
        // spacing as no stronger fr spacing can exist.
        self.trim_spacing();

        self.items.push(Item::Fr(fr, weakness, None));
    }

    /// Decides whether to keep weak spacing based on previous items. If there
    /// is a preceding weak spacing, it might be patched in place.
    fn keep_weak_rel_spacing(&mut self, amount: Abs, weakness: u8) -> bool {
        for item in self.items.iter_mut().rev() {
            match *item {
                // When previous weak relative spacing exists that's at most as
                // weak, we reuse the old item, set it to the maximum of both,
                // and discard the new item.
                Item::Abs(prev_amount, prev_weakness @ 1..) => {
                    if weakness <= prev_weakness
                        && (weakness < prev_weakness || amount > prev_amount)
                    {
                        self.regions.size.y -= amount - prev_amount;
                        *item = Item::Abs(amount, weakness);
                    }
                    return false;
                }
                // These are "peeked beyond" for spacing collapsing purposes.
                Item::Tag(_) | Item::Abs(_, 0) | Item::Placed(..) => {}
                // Any kind of fractional spacing destructs weak relative
                // spacing.
                Item::Fr(.., None) => return false,
                // These naturally support the spacing.
                Item::Frame(..) | Item::Fr(.., Some(_)) => return true,
            }
        }
        false
    }

    /// Decides whether to keep weak fractional spacing based on previous items.
    /// If there is a preceding weak spacing, it might be patched in place.
    fn keep_weak_fr_spacing(&mut self, fr: Fr, weakness: u8) -> bool {
        for item in self.items.iter_mut().rev() {
            match *item {
                // When previous weak fr spacing exists that's at most as weak,
                // we reuse the old item, set it to the maximum of both, and
                // discard the new item.
                Item::Fr(prev_fr, prev_weakness @ 1.., None) => {
                    if weakness <= prev_weakness
                        && (weakness < prev_weakness || fr > prev_fr)
                    {
                        *item = Item::Fr(fr, weakness, None);
                    }
                    return false;
                }
                // These are "peeked beyond" for spacing collapsing purposes.
                // Weak absolute spacing, in particular, will be trimmed once
                // we push the fractional spacing.
                Item::Tag(_) | Item::Abs(..) | Item::Placed(..) => {}
                // For weak + strong fr spacing, we keep both, same as for
                // weak + strong rel spacing.
                Item::Fr(.., None) => return true,
                // These naturally support the spacing.
                Item::Frame(..) | Item::Fr(.., Some(_)) => return true,
            }
        }
        false
    }

    /// Trims trailing weak spacing from the items.
    fn trim_spacing(&mut self) {
        for (i, item) in self.items.iter().enumerate().rev() {
            match *item {
                Item::Abs(amount, 1..) => {
                    self.regions.size.y += amount;
                    self.items.remove(i);
                    break;
                }
                Item::Fr(_, 1.., None) => {
                    self.items.remove(i);
                    break;
                }
                Item::Tag(_) | Item::Abs(..) | Item::Placed(..) => {}
                Item::Frame(..) | Item::Fr(..) => break,
            }
        }
    }

    /// The amount of trailing weak spacing.
    fn weak_spacing(&mut self) -> Abs {
        for item in self.items.iter().rev() {
            match *item {
                Item::Abs(amount, 1..) => return amount,
                Item::Tag(_) | Item::Abs(..) | Item::Placed(..) => {}
                Item::Frame(..) | Item::Fr(..) => break,
            }
        }
        Abs::zero()
    }

    /// Jumps past any active `TopBottom` exclusion bands overlapping an item
    /// of `height` starting at the current vertical cursor.
    fn skip_top_bottom_exclusions(&mut self, height: Abs) -> FlowResult<()> {
        if height <= Abs::zero() {
            return Ok(());
        }
        let cur_y = self.cur_y();
        let mut gap = exclusions::compute_top_bottom_gap(&self.exclusions, cur_y, height);
        let outer_gap = exclusions::top_bottom_gap(cur_y, height);
        gap.set_max(outer_gap);
        if gap > Abs::pt(0.05) {
            if !self.regions.size.y.fits(gap + height) && self.regions.may_progress() {
                return Err(Stop::Finish(false));
            }
            self.rel(gap.into(), 0);
        }
        Ok(())
    }

    /// A local, unpaginated frame has no page edge of its own.
    fn at_region_start(&self) -> bool {
        (self.regions.last.is_some() || !self.regions.backlog.is_empty())
            && self.regions.full.is_finite()
            && (self.regions.size.y - self.regions.full).abs() <= Abs::pt(0.01)
    }

    /// Processes a line of a paragraph.
    fn line(&mut self, line: &LineChild) -> FlowResult<()> {
        self.skip_top_bottom_exclusions(line.frame.height())?;

        let allowance = if line.top_spacing > Abs::zero() && !line.frame.is_empty() {
            line.top_spacing
                .min(line.frame.baseline().min(line.frame.height()).max(Abs::zero()))
        } else {
            Abs::zero()
        };
        let trim = if self.at_region_start() { allowance } else { Abs::zero() };
        let height = line.frame.height() - trim;

        // If the line doesn't fit and a followup region may improve things,
        // finish the region.
        if !self.regions.size.y.fits(height) && self.regions.may_progress() {
            return Err(Stop::Finish(false));
        }

        // If the line's need, which includes its own height and that of
        // following lines grouped by widow/orphan prevention, does not fit into
        // the current region, but does fit into the next region, finish the
        // region.
        if !self.regions.size.y.fits(line.need - trim)
            && self
                .regions
                .iter()
                .nth(1)
                .is_some_and(|region| region.y.fits(line.need - allowance))
        {
            return Err(Stop::Finish(false));
        }

        // Reserve before accepting the first line. The normal insertion
        // ledger deduplicates the references when their lines are visited.
        // On a fresh region keep ordinary line-by-line fallback for groups
        // that cannot fit alongside their notes.
        if !line.group_notes.is_empty() && self.regions.may_progress() {
            self.composer.reserve_line_group(&self.regions, &line.group_notes, line.need - trim)?;
        }
        let mut frame = line.frame.clone();
        if trim > Abs::zero() {
            frame.translate(Point::with_y(-trim));
            frame.size_mut().y = height;
        }
        self.frame(frame, line.align, line.sticky, false)
    }

    /// Advances any active spacer-run floating-table barriers and ensures the
    /// first block after the spacer run clears the table's measured bottom edge.
    fn apply_spacer_barriers(&mut self) -> FlowResult<()> {
        if self.spacer_barriers.is_empty() {
            return Ok(());
        }
        let mut required_y = Abs::zero();
        let mut next_barriers = Vec::with_capacity(self.spacer_barriers.len());
        for &(rem, y_end) in &self.spacer_barriers {
            if rem > 0 {
                next_barriers.push((rem - 1, y_end));
            } else {
                required_y.set_max(y_end);
            }
        }
        self.spacer_barriers = next_barriers;
        if required_y > Abs::zero() {
            let gap = required_y - self.cur_y();
            if gap > Abs::pt(0.5) {
                if !self.regions.size.y.fits(gap + Abs::pt(1.0)) && self.regions.may_progress() {
                    return Err(Stop::Finish(false));
                }
                self.rel(gap.into(), 0);
            }
        }
        Ok(())
    }

    /// Processes an unbreakable block.
    fn single(&mut self, single: &'b SingleChild<'a>) -> FlowResult<()> {
        self.apply_spacer_barriers()?;
        // Lay out the block.
        let region = Region::new(self.regions.base(), self.regions.expand);
        let active = self.active_exclusions();
        let frame = if !active.is_empty() && single.fr.is_none() {
            let _guard = exclusions::enter_with_pad(
                active,
                single.par_pad.unwrap_or_default(),
            );
            single.layout_uncached(self.composer.engine, region)?
        } else {
            single.layout(self.composer.engine, region)?
        };

        // Handle fractionally sized blocks.
        if let Some(fr) = single.fr {
            self.composer
                .footnotes(&self.regions, &frame, Abs::zero(), false, true)?;
            self.flush_tags();
            self.items.push(Item::Fr(fr, 0, Some(single)));
            return Ok(());
        }

        self.skip_top_bottom_exclusions(frame.height())?;

        // A kept paragraph was laid out in an unpaginated local region.
        // Adjust the placed copy, leaving the cached frame intact for
        // retries at another position or with a different reservation.
        let mut frame = frame;
        if self.at_region_start() && !frame.is_empty() {
            let trim = single.top_spacing().min(frame.height());
            if trim > Abs::zero() {
                frame.translate(Point::with_y(-trim));
                frame.size_mut().y -= trim;
            }
        }

        // If the block doesn't fit and a followup region may improve things,
        // finish the region.
        if !self.regions.size.y.fits(frame.height()) && self.regions.may_progress() {
            return Err(Stop::Finish(false));
        }

        self.frame(frame, single.align, single.sticky, false)
    }

    /// Processes a breakable block.
    fn multi(&mut self, multi: &'b MultiChild<'a>) -> FlowResult<()> {
        // Skip directly if the region is already (over)full. `line` and
        // `single` implicitly do this through their `fits` checks.
        if self.regions.is_full() {
            return Err(Stop::Finish(false));
        }
        self.apply_spacer_barriers()?;

        // If the cursor is already inside a TopBottom exclusion band, skip past
        // it before laying out the child block (handles both y~0 anchors and
        // non-paragraph multi blocks like tables).
        let cur_y = self.cur_y();
        let immediate_gap = exclusions::compute_top_bottom_gap(&self.exclusions, cur_y, Abs::pt(1.0));
        if immediate_gap > Abs::pt(0.05) {
            if !self.regions.size.y.fits(immediate_gap + Abs::pt(1.0)) && self.regions.may_progress() {
                return Err(Stop::Finish(false));
            }
            self.rel(immediate_gap.into(), 0);
        }

        // Lay out the block.
        let active = self.active_exclusions();
        let layout_for = |composer: &mut Composer<'a, 'b, '_, '_>, regions: Regions| {
            if !active.is_empty() {
                multi.layout_with_exclusions(composer.engine, regions, active.clone())
            } else {
                multi.layout(composer.engine, regions)
            }
        };
        let (mut frame, mut spill) = layout_for(self.composer, self.regions)?;
        if frame.is_empty()
            && spill.as_ref().is_some_and(|s| s.exist_non_empty_frame)
            && self.regions.may_progress()
        {
            // If the first frame is empty, but there are non-empty frames in
            // the spill, the whole child should be put in the next region to
            // avoid any invisible orphans at the end of this region.
            return Err(Stop::Finish(false));
        }

        let mut remaining_splits = 2u8;
        loop {
            let allow_split = remaining_splits > 0;
            let orig_height = frame.height();
            match self.frame_with_split(frame.clone(), multi.align, multi.sticky, true, allow_split) {
                Ok(()) => break,
                Err(Stop::MigrateFootnote(cap)) if remaining_splits > 0 => {
                    remaining_splits -= 1;
                    let capped_y = cap.min((orig_height - Abs::pt(0.5)).max(Abs::zero()));
                    let capped_regions = Regions {
                        size: Size::new(self.regions.size.x, capped_y),
                        ..self.regions
                    };
                    let (c_frame, c_spill) = layout_for(self.composer, capped_regions)?;
                    if !c_frame.is_empty()
                        && c_frame.height() < orig_height - Abs::pt(0.1)
                        && c_spill.is_some()
                    {
                        frame = c_frame;
                        spill = c_spill;
                        continue;
                    }
                    if c_frame.is_empty()
                        && c_spill.as_ref().is_some_and(|s| s.exist_non_empty_frame)
                        && self.regions.may_progress()
                    {
                        return Err(Stop::Finish(false));
                    }
                    // Splitting could not make strict progress; fall back to
                    // accepting the original frame and queueing the footnote.
                    remaining_splits = 0;
                }
                Err(err) => return Err(err),
            }
        }

        // If the block didn't fully fit into the current region, save it into
        // the `spill` and finish the region.
        if let Some(spill) = spill {
            self.composer.work.spill = Some(spill);
            self.composer.work.advance();
            return Err(Stop::Finish(false));
        }

        Ok(())
    }

    /// Processes spillover from a breakable block.
    fn multi_spill(&mut self, spill: MultiSpill<'a, 'b>) -> FlowResult<()> {
        // Skip directly if the region is already (over)full.
        if self.regions.is_full() {
            self.composer.work.spill = Some(spill);
            return Err(Stop::Finish(false));
        }

        // Lay out the spilled remains, applying any active exclusions (such as
        // deferred TopBottom bands at the top of the new region).
        let align = spill.align();
        let active = self.active_exclusions();
        let spill_before = spill.clone();
        let layout_for = |composer: &mut Composer<'a, 'b, '_, '_>, s: MultiSpill<'a, 'b>, regions: Regions| {
            if !active.is_empty() {
                s.layout_with_exclusions(composer.engine, regions, active.clone())
            } else {
                s.layout(composer.engine, regions)
            }
        };
        let (mut frame, mut next_spill) = layout_for(self.composer, spill, self.regions)?;
        let mut remaining_splits = 2u8;
        loop {
            let allow_split = remaining_splits > 0;
            let orig_height = frame.height();
            match self.frame_with_split(frame.clone(), align, false, true, allow_split) {
                Ok(()) => break,
                Err(Stop::MigrateFootnote(cap)) if remaining_splits > 0 => {
                    remaining_splits -= 1;
                    let capped_y = cap.min((orig_height - Abs::pt(0.5)).max(Abs::zero()));
                    let capped_regions = Regions {
                        size: Size::new(self.regions.size.x, capped_y),
                        ..self.regions
                    };
                    let (c_frame, c_spill) = layout_for(self.composer, spill_before.clone(), capped_regions)?;
                    if !c_frame.is_empty()
                        && c_frame.height() < orig_height - Abs::pt(0.1)
                        && c_spill.is_some()
                    {
                        frame = c_frame;
                        next_spill = c_spill;
                        continue;
                    }
                    if c_frame.is_empty()
                        && c_spill.as_ref().is_some_and(|s| s.exist_non_empty_frame)
                        && self.regions.may_progress()
                    {
                        self.composer.work.spill = Some(spill_before);
                        return Err(Stop::Finish(false));
                    }
                    remaining_splits = 0;
                }
                Err(Stop::Finish(false)) => {
                    self.composer.work.spill = Some(spill_before);
                    return Err(Stop::Finish(false));
                }
                Err(err) => return Err(err),
            }
        }

        // If there's still more, save it into the `spill` and finish the
        // region.
        if let Some(spill) = next_spill {
            self.composer.work.spill = Some(spill);
            return Err(Stop::Finish(false));
        }

        Ok(())
    }

    /// Processes an in-flow frame, generated from a line or block.
    fn frame(
        &mut self,
        frame: Frame,
        align: Axes<FixedAlignment>,
        sticky: bool,
        breakable: bool,
    ) -> FlowResult<()> {
        self.frame_with_split(frame, align, sticky, breakable, false)
    }

    fn frame_with_split(
        &mut self,
        frame: Frame,
        align: Axes<FixedAlignment>,
        sticky: bool,
        breakable: bool,
        allow_block_split: bool,
    ) -> FlowResult<()> {
        let prev_sticky_state = (self.sticky.is_some(), self.stickable);
        if sticky {
            if self.sticky.is_none()
                && *self.stickable.get_or_insert_with(|| self.regions.may_progress())
            {
                self.sticky = Some(self.snapshot());
            }
        } else if !frame.is_empty() {
            // Delay clearing sticky until footnotes succeed (handled below).
        }

        // Handle footnotes before mutating distributor items or clearing sticky.
        let fn_res = if allow_block_split {
            self.composer.footnotes_splittable(
                &self.regions,
                &frame,
                frame.height(),
                breakable,
                true,
            )
        } else {
            self.composer.footnotes(
                &self.regions,
                &frame,
                frame.height(),
                breakable,
                true,
            )
        };
        if let Err(err) = fn_res {
            if sticky && !prev_sticky_state.0 {
                self.sticky = None;
                self.stickable = prev_sticky_state.1;
            }
            return Err(err);
        }

        if !sticky && !frame.is_empty() {
            self.sticky = None;
            self.stickable = None;
        }

        // Push an item for the frame.
        self.regions.size.y -= frame.height();
        self.flush_tags();
        self.items.push(Item::Frame(frame, align));
        Ok(())
    }

    /// Processes an absolutely or floatingly placed child.
    fn placed(&mut self, placed: &'b PlacedChild<'a>) -> FlowResult<()> {
        if placed.float {
            // If the element is floatingly placed, let the composer handle it.
            // It might require relayout because the area available for
            // distribution shrinks. We make the spacing occupied by weak
            // spacing temporarily available again because it can collapse if it
            // ends up at a break due to the float.
            let weak_spacing = self.weak_spacing();
            // Text anchors sit at the midpoint of the interline clearance.
            let anchor = self.initial_height - self.regions.size.y - weak_spacing / 2.0;
            self.regions.size.y += weak_spacing;
            self.composer.float(
                placed,
                &self.regions,
                self.items.iter().any(|item| matches!(item, Item::Frame(..))),
                true,
                Some(anchor),
            )?;
            self.regions.size.y -= weak_spacing;
        } else {
            if self.defer_tb_places > 0 {
                self.defer_tb_places -= 1;
                self.composer.work.deferred_tb.placed.push(placed);
                return Ok(());
            }
            let frame = placed.layout(self.composer.engine, self.regions.base())?;
            if let Some(tbl_excl) = placed.tbl_excl {
                let cur_y = self.cur_y();
                let y_start = tbl_excl.y_start;
                let y_end = y_start + frame.height() + tbl_excl.bot_pad;
                let overflows = self.initial_height.is_finite()
                    && cur_y + y_end > self.initial_height + Abs::pt(4.0)
                    && self.regions.may_progress();
                if overflows {
                    if let AutoTableExclusionMode::Side(_) = tbl_excl.mode {
                        let avail = self.initial_height - (cur_y + y_start);
                        if avail >= Abs::pt(18.0) {
                            let mut frames = placed.layout_split(
                                self.composer.engine,
                                self.regions.base(),
                                avail,
                            )?;
                            if frames.len() >= 2
                                && !frames[0].is_empty()
                                && frames[0].height() <= avail + Abs::pt(2.0)
                            {
                                let first = frames.remove(0);
                                self.composer.footnotes(
                                    &self.regions,
                                    &first,
                                    Abs::zero(),
                                    true,
                                    true,
                                )?;
                                self.flush_tags();
                                self.items.push(Item::Placed(first, placed, false));
                                self.composer.work.deferred_tbl_spill = Some(DeferredTableSpill {
                                    frames,
                                    placed,
                                    excl: tbl_excl,
                                });
                                self.composer.work.advance();
                                return Err(Stop::Finish(false));
                            }
                        }
                        if cur_y > Abs::pt(2.0) {
                            return Err(Stop::Finish(false));
                        }
                    } else if y_start <= Abs::pt(2.0) && cur_y > Abs::pt(2.0) {
                        return Err(Stop::Finish(false));
                    }
                }
                match tbl_excl.mode {
                    AutoTableExclusionMode::Side(side) => {
                        self.exclusions.push(ActiveExclusion {
                            side,
                            y_start: cur_y + y_start,
                            y_end: cur_y + y_end,
                            inset: tbl_excl.inset,
                        });
                    }
                    AutoTableExclusionMode::SpacerBarrier { skip_blocks } => {
                        self.spacer_barriers.push((skip_blocks, cur_y + y_end));
                    }
                }
            }
            self.composer
                .footnotes(&self.regions, &frame, Abs::zero(), true, true)?;
            self.flush_tags();
            self.items.push(Item::Placed(frame, placed, false));
        }
        Ok(())
    }

    /// Processes a float flush.
    fn flush(&mut self) -> FlowResult<()> {
        // If there are still pending floats, finish the region instead of
        // adding more content to it.
        if !self.composer.work.floats.is_empty() {
            return Err(Stop::Finish(false));
        }
        Ok(())
    }

    /// Processes a column break.
    fn break_(&mut self, weak: bool) -> FlowResult<()> {
        // If there is a region to break into, break into it.
        if (!weak || !self.items.is_empty())
            && (!self.regions.backlog.is_empty() || self.regions.last.is_some())
        {
            self.composer.work.advance();
            return Err(Stop::Finish(true));
        }
        Ok(())
    }

    /// Arranges the produced items into an output frame.
    ///
    /// This performs alignment and resolves fractional spacing and blocks.
    fn finalize(
        mut self,
        region: Region,
        init: DistributionSnapshot<'a, 'b>,
        forced: bool,
    ) -> FlowResult<Frame> {
        if forced {
            // If this is the very end of the flow, flush pending tags.
            self.flush_tags();
        } else if !self.items.is_empty() && self.items.iter().all(Item::migratable) {
            // Restore the initial state of all items are migratable.
            self.restore(init);
        } else {
            // If we ended on a sticky block, but are not yet at the end of
            // the flow, restore the saved checkpoint to move the sticky
            // suffix to the next region.
            if let Some(snapshot) = self.sticky.take() {
                self.restore(snapshot)
            }
        }

        // If replay moved an anchor to a later page, discard its provisional
        // band here. Reject it for this page to avoid oscillating across the break.
        let remaining = self.composer.work.children.len();
        let bands = &mut self.composer.page_wrap_bands;
        let rejected = &mut self.composer.rejected_page_wraps;
        let mut retry = false;
        bands.retain(|(anchor, _)| {
            if *anchor <= remaining {
                rejected.push(*anchor);
                retry = true;
                false
            } else {
                true
            }
        });
        if retry {
            return Err(Stop::Relayout(PlacementScope::Column));
        }

        self.trim_spacing();

        let mut frs = Fr::zero();
        let mut used = Size::zero();
        let mut has_fr_child = false;

        // Determine the amount of used space and the sum of fractionals.
        for item in &self.items {
            match item {
                Item::Abs(v, _) => used.y += *v,
                Item::Fr(v, _, child) => {
                    frs += *v;
                    has_fr_child |= child.is_some();
                }
                Item::Frame(frame, _) => {
                    used.y += frame.height();
                    used.x.set_max(frame.width());
                }
                Item::Tag(_) | Item::Placed(..) => {}
            }
        }

        // When we have fractional spacing, occupy the remaining space with it.
        let mut fr_space = Abs::zero();
        if frs.get() > 0.0 && region.size.y.is_finite() {
            fr_space = region.size.y - used.y;
            used.y = region.size.y;
        }

        // Lay out fractionally sized blocks.
        let mut fr_frames = vec![];
        if has_fr_child {
            for item in &self.items {
                let Item::Fr(v, _, Some(single)) = item else { continue };
                let length = v.share(frs, fr_space);
                let pod = Region::new(Size::new(region.size.x, length), region.expand);
                let frame = single.layout(self.composer.engine, pod)?;
                used.x.set_max(frame.width());
                fr_frames.push(frame);
            }
        }

        // Also consider the width of insertions for alignment.
        if !region.expand.x {
            used.x.set_max(self.composer.insertion_width());
        }

        // Determine the region's size.
        let size = region.expand.select(region.size, used.min(region.size));
        let free = size.y - used.y;

        let mut output = Frame::soft(size);
        let mut ruler = FixedAlignment::Start;
        let mut offset = Abs::zero();
        let mut fr_frames = fr_frames.into_iter();

        // Position all items.
        let mut baseline_set = false;
        for item in self.items {
            match item {
                Item::Tag(tag) => {
                    let y = offset + ruler.position(free);
                    let pos = Point::with_y(y);
                    output.push(pos, FrameItem::Tag(tag.clone()));
                }
                Item::Abs(v, _) => {
                    offset += v;
                }
                Item::Fr(v, _, single) => {
                    let length = v.share(frs, fr_space);
                    if let Some(single) = single {
                        let frame = fr_frames.next().unwrap();
                        let x = single.align.x.position(size.x - frame.width());
                        let pos = Point::new(x, offset);
                        output.push_frame(pos, frame);
                    }
                    offset += length;
                }
                Item::Frame(frame, align) => {
                    ruler = ruler.max(align.y);

                    let x = align.x.position(size.x - frame.width());
                    let y = offset + ruler.position(free);
                    let pos = Point::new(x, y);
                    offset += frame.height();

                    // The baseline of the whole region will be the set to the
                    // baseline of the first in-flow frame. For example, of the
                    // first paragraph, if there is more than one. But also,
                    // inside the paragraph itself, this will be the first line
                    // (since each line is laid out as a separate frame).
                    if !baseline_set {
                        if frame.has_baseline() {
                            output.set_baseline(y + frame.baseline());
                        }
                        baseline_set = true;
                    }

                    output.push_frame(pos, frame);
                }
                Item::Placed(frame, placed, ignore_dy) => {
                    let x = placed.align_x.position(size.x - frame.width());
                    let y = if placed.tbl_excl.is_some() {
                        offset + ruler.position(free)
                    } else {
                        match placed.align_y.unwrap_or_default() {
                            Some(align) => align.position(size.y - frame.height()),
                            _ => offset + ruler.position(free),
                        }
                    };

                    let delta = placed.delta.zip_map(size, Rel::relative_to);
                    let pos = Point::new(x, y)
                        + Point::new(delta.x, if ignore_dy { Abs::zero() } else { delta.y });

                    output.push_frame(pos, frame);
                }
            }
        }

        Ok(output)
    }

    /// Create a snapshot of the work and items.
    fn snapshot(&self) -> DistributionSnapshot<'a, 'b> {
        DistributionSnapshot {
            work: self.composer.work.clone(),
            items: self.items.len(),
            exclusions: self.exclusions.clone(),
            spacer_barriers: self.spacer_barriers.clone(),
            defer_tb_places: self.defer_tb_places,
        }
    }

    /// Restore a snapshot of the work and items.
    fn restore(&mut self, snapshot: DistributionSnapshot<'a, 'b>) {
        *self.composer.work = snapshot.work;
        self.items.truncate(snapshot.items);
        self.exclusions = snapshot.exclusions;
        self.spacer_barriers = snapshot.spacer_barriers;
        self.defer_tb_places = snapshot.defer_tb_places;
    }
}
