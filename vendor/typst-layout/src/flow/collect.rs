use std::cell::{LazyCell, RefCell};
use std::fmt::{self, Debug, Formatter};
use std::hash::Hash;

use bumpalo::Bump;
use bumpalo::boxed::Box as BumpBox;
use comemo::{Track, Tracked, TrackedMut};
use typst_library::diag::{SourceResult, bail, warning};
use typst_library::engine::{Engine, Route, Sink, Traced};
use typst_library::foundations::{
    Content, Packed, Resolve, SequenceElem, Smart, StyleChain, StyledElem,
};
use typst_library::introspection::{
    Introspector, Location, Locator, LocatorLink, SplitLocator, Tag, TagElem,
};
use typst_library::layout::{
    Abs, AlignElem, Alignment, Axes, BlockElem, ColbreakElem, FixedAlignment, FlushElem,
    Fr, Fragment, Frame, FrameParent, Inherit, PagebreakElem, PlaceElem, PlacementScope,
    Ratio, Region, Regions, Rel, Size, Sizing, Spacing, VElem,
};
use typst_library::model::{FootnoteElem, ParElem};
use typst_library::routines::Pair;
use typst_library::text::TextElem;
use typst_library::{Library, World};
use typst_utils::{LazyHash, Protected, SliceExt};

use super::exclusions::{self, ActiveExclusion, AutoTableExclusion, ExclusionSpec, ParPad};
use super::{FlowMode, layout_multi_block, layout_single_block, metadata_string};
use crate::inline::ParSituation;
use crate::modifiers::layout_and_modify;

/// Collects all elements of the flow into prepared children. These are much
/// simpler to handle than the raw elements.
#[typst_macros::time]
#[allow(clippy::too_many_arguments)]
pub fn collect<'a>(
    engine: &mut Engine,
    bump: &'a Bump,
    children: &[Pair<'a>],
    locator: Locator<'a>,
    base: Size,
    expand: bool,
    mode: FlowMode,
) -> SourceResult<Vec<Child<'a>>> {
    let has_exclusions = matches!(mode, FlowMode::Root | FlowMode::Block)
        && children.iter().any(|(c, _)| {
            metadata_string(c).is_some_and(|s| s.starts_with("dc-float-excl:"))
                || c.to_packed::<PlaceElem>().is_some_and(|p| {
                    find_table_exclusion(&p.body).is_some_and(|e| e.side().is_some())
                })
        });
    Collector {
        engine,
        bump,
        children,
        locator: locator.split(),
        base,
        expand,
        output: Vec::with_capacity(children.len()),
        par_situation: ParSituation::First,
        has_exclusions,
        par_pad: None,
    }
    .run(mode)
}

/// State for collection.
struct Collector<'a, 'x, 'y> {
    engine: &'x mut Engine<'y>,
    bump: &'a Bump,
    children: &'x [Pair<'a>],
    base: Size,
    expand: bool,
    locator: SplitLocator<'a>,
    output: Vec<Child<'a>>,
    par_situation: ParSituation,
    has_exclusions: bool,
    par_pad: Option<ParPad>,
}

impl<'a> Collector<'a, '_, '_> {
    /// Perform the collection.
    fn run(self, mode: FlowMode) -> SourceResult<Vec<Child<'a>>> {
        match mode {
            FlowMode::Root | FlowMode::Block => self.run_block(),
            FlowMode::Inline => self.run_inline(),
        }
    }

    /// Perform collection for block-level children.
    fn run_block(mut self) -> SourceResult<Vec<Child<'a>>> {
        for &(child, styles) in self.children {
            if let Some(elem) = child.to_packed::<TagElem>() {
                self.output.push(Child::Tag(&elem.tag));
                if let Some(tag_str) = metadata_string(child) {
                    if let Some(spec) = ExclusionSpec::parse(tag_str) {
                        self.output.push(Child::Exclusion(spec));
                    } else if let Some(pad) = exclusions::parse_par_pad(tag_str) {
                        self.par_pad = Some(pad);
                    }
                }
            } else if let Some(elem) = child.to_packed::<VElem>() {
                self.v(elem, styles);
            } else if let Some(elem) = child.to_packed::<ParElem>() {
                self.par(elem, styles)?;
            } else if let Some(elem) = child.to_packed::<BlockElem>() {
                self.block(elem, styles);
            } else if let Some(elem) = child.to_packed::<PlaceElem>() {
                self.place(elem, styles)?;
            } else if child.is::<FlushElem>() {
                self.output.push(Child::Flush);
            } else if let Some(elem) = child.to_packed::<ColbreakElem>() {
                self.output.push(Child::Break(elem.weak.get(styles)));
                self.par_situation = ParSituation::First;
            } else if child.is::<PagebreakElem>() {
                bail!(
                    child.span(), "pagebreaks are not allowed inside of containers";
                    hint: "try using a `#colbreak()` instead";
                );
            } else {
                self.engine.sink.warn(warning!(
                    child.span(),
                    "{} was ignored during paged export",
                    child.func().name(),
                ));
            }
        }

        Ok(self.output)
    }

    /// Perform collection for inline-level children.
    fn run_inline(mut self) -> SourceResult<Vec<Child<'a>>> {
        // Extract leading and trailing tags.
        let (start, end) = self.children.split_prefix_suffix(|(c, _)| c.is::<TagElem>());
        let inner = &self.children[start..end];
        for (c, _) in &self.children[..start] {
            if let Some(tag_str) = metadata_string(c)
                && let Some(pad) = exclusions::parse_par_pad(tag_str)
            {
                self.par_pad = Some(pad);
            }
        }

        // Compute the shared styles.
        let styles = StyleChain::trunk_from_pairs(inner).unwrap_or_default();
        let leading = styles.resolve(ParElem::leading);
        let lines = {
            let _par_guard = if exclusions::is_active() {
                let font_size = styles.resolve(TextElem::size);
                Some(exclusions::begin_par(
                    leading,
                    font_size * 1.15,
                    self.par_pad.map(|p| (p.left, p.right)),
                ))
            } else {
                None
            };

            // Layout the lines.
            crate::inline::layout_inline(
                self.engine,
                inner,
                &mut self.locator,
                styles,
                self.base,
                self.expand,
            )?
            .into_frames()
        };

        if exclusions::is_active() {
            let h = lines.iter().map(Frame::height).sum::<Abs>()
                + leading * lines.len().saturating_sub(1) as f64;
            exclusions::advance_block_y(h);
        }

        for (c, _) in &self.children[..start] {
            let elem = c.to_packed::<TagElem>().unwrap();
            self.output.push(Child::Tag(&elem.tag));
        }

        self.lines(lines, leading, styles);

        for (c, _) in &self.children[end..] {
            let elem = c.to_packed::<TagElem>().unwrap();
            self.output.push(Child::Tag(&elem.tag));
        }

        Ok(self.output)
    }

    /// Collect vertical spacing into a relative or fractional child.
    fn v(&mut self, elem: &'a Packed<VElem>, styles: StyleChain<'a>) {
        self.output.push(match elem.amount {
            Spacing::Rel(rel) => {
                let resolved = rel.resolve(styles);
                if exclusions::is_active() && !elem.weak.get(styles) {
                    exclusions::advance_block_y(resolved.relative_to(self.base.y));
                }
                Child::Rel(resolved, elem.weak.get(styles) as u8)
            }
            Spacing::Fr(fr) => Child::Fr(fr, elem.weak.get(styles) as u8),
        });
    }

    /// Collect a paragraph into [`LineChild`]ren. This already performs line
    /// layout since it is not dependent on the concrete regions.
    fn par(
        &mut self,
        elem: &'a Packed<ParElem>,
        styles: StyleChain<'a>,
    ) -> SourceResult<()> {
        let spacing = elem.spacing.resolve(styles);
        let leading = elem.leading.resolve(styles);
        let par_pad = self.par_pad.take();

        if self.has_exclusions && !exclusions::is_active() {
            let locator = self.locator.next(&elem.span());
            self.output.push(Child::Par(self.boxed(ParChild {
                elem,
                styles,
                locator,
                situation: self.par_situation,
                spacing,
                leading,
                par_pad: par_pad.unwrap_or_default(),
                expand: self.expand,
            })));
            self.par_situation = ParSituation::Consecutive;
            return Ok(());
        }

        let lines = {
            let _par_guard = if exclusions::is_active() {
                let font_size = styles.resolve(TextElem::size);
                Some(exclusions::begin_par(
                    leading,
                    font_size * 1.15,
                    par_pad.map(|p| (p.left, p.right)),
                ))
            } else {
                None
            };

            crate::inline::layout_par(
                elem,
                self.engine,
                self.locator.next(&elem.span()),
                styles,
                self.base,
                self.expand,
                self.par_situation,
            )?
            .into_frames()
        };

        if exclusions::is_active() {
            let h = lines.iter().map(Frame::height).sum::<Abs>()
                + leading * lines.len().saturating_sub(1) as f64;
            exclusions::advance_block_y(h);
        }

        self.output.push(Child::Rel(spacing.into(), 4));

        self.lines(lines, leading, styles);

        self.output.push(Child::Rel(spacing.into(), 4));
        self.par_situation = ParSituation::Consecutive;

        Ok(())
    }

    /// Collect laid-out lines.
    fn lines(&mut self, lines: Vec<Frame>, leading: Abs, styles: StyleChain<'a>) {
        for (i, line_child) in build_line_children(lines, leading, styles).into_iter().enumerate() {
            if i > 0 {
                self.output.push(Child::Rel(leading.into(), 5));
            }
            self.output.push(Child::Line(self.boxed(line_child)));
        }
    }

    /// Collect a block into a [`SingleChild`] or [`MultiChild`] depending on
    /// whether it is breakable.
    fn block(&mut self, elem: &'a Packed<BlockElem>, styles: StyleChain<'a>) {
        let locator = self.locator.next(&elem.span());
        let align = styles.resolve(AlignElem::alignment);
        let alone = self.children.len() == 1;
        let sticky = elem.sticky.get(styles);
        let breakable = elem.breakable.get(styles);
        let fr = match elem.height.get(styles) {
            Sizing::Fr(fr) => Some(fr),
            _ => None,
        };

        let fallback = LazyCell::new(|| styles.resolve(ParElem::spacing));
        let spacing = |amount| match amount {
            Smart::Auto => Child::Rel((*fallback).into(), 4),
            Smart::Custom(Spacing::Rel(rel)) => Child::Rel(rel.resolve(styles), 3),
            Smart::Custom(Spacing::Fr(fr)) => Child::Fr(fr, 2),
        };

        self.output.push(spacing(elem.above.get(styles)));
        let par_pad = self.par_pad.take();

        if !breakable || fr.is_some() {
            self.output.push(Child::Single(self.boxed(SingleChild {
                align,
                sticky,
                alone,
                fr,
                par_pad,
                elem,
                styles,
                locator,
                cell: CachedCell::new(),
            })));
        } else {
            self.output.push(Child::Multi(self.boxed(MultiChild {
                align,
                sticky,
                alone,
                par_pad,
                elem,
                styles,
                locator,
                cell: CachedCell::new(),
            })));
        };

        self.output.push(spacing(elem.below.get(styles)));
        self.par_situation = ParSituation::Other;
    }

    /// Collects a placed element into a [`PlacedChild`].
    fn place(
        &mut self,
        elem: &'a Packed<PlaceElem>,
        styles: StyleChain<'a>,
    ) -> SourceResult<()> {
        let alignment = elem.alignment.get(styles);
        let align_x = alignment.map_or(FixedAlignment::Center, |align| {
            align.x().unwrap_or_default().resolve(styles)
        });
        let align_y = alignment.map(|align| align.y().map(|y| y.resolve(styles)));
        let scope = elem.scope.get(styles);
        let float = elem.float.get(styles);

        match (float, align_y) {
            (true, Smart::Custom(None | Some(FixedAlignment::Center))) => bail!(
                elem.span(),
                "vertical floating placement must be `auto`, `top`, or `bottom`"
            ),
            (false, Smart::Auto) => bail!(
                elem.span(),
                "automatic positioning is only available for floating placement";
                hint: "you can enable floating placement with `place(float: true, ..)`";
            ),
            _ => {}
        }

        if !float && scope == PlacementScope::Parent {
            bail!(
                elem.span(),
                "parent-scoped positioning is currently only available for floating placement";
                hint: "you can enable floating placement with `place(float: true, ..)`";
            );
        }

        let locator = self.locator.next(&elem.span());
        let clearance = elem.clearance.resolve(styles);
        let delta = Axes::new(elem.dx.get(styles), elem.dy.get(styles)).resolve(styles);
        let tbl_excl = (!float).then(|| find_table_exclusion(&elem.body)).flatten();
        self.output.push(Child::Placed(self.boxed(PlacedChild {
            align_x,
            align_y,
            scope,
            float,
            clearance,
            delta,
            tbl_excl,
            elem,
            styles,
            locator,
            alignment,
            cell: CachedCell::new(),
        })));

        Ok(())
    }

    /// Wraps a value in a bump-allocated box to reduce its footprint in the
    /// [`Child`] enum.
    fn boxed<T>(&self, value: T) -> BumpBox<'a, T> {
        BumpBox::new_in(value, self.bump)
    }
}

/// Extracts a leading `#metadata("dc-tbl-excl:...")` tag from a placed table's body.
fn find_table_exclusion(content: &Content) -> Option<AutoTableExclusion> {
    if let Some(tag) = metadata_string(content) {
        return AutoTableExclusion::parse(tag);
    }
    if let Some(styled) = content.to_packed::<StyledElem>() {
        return find_table_exclusion(&styled.child);
    }
    if let Some(seq) = content.to_packed::<SequenceElem>() {
        for child in seq.children.iter().take(4) {
            if let Some(spec) = find_table_exclusion(child) {
                return Some(spec);
            }
        }
    }
    None
}

fn line_features(styles: StyleChain<'_>) -> (Abs, Abs, bool) {
    let features = styles.get_cloned(TextElem::features);
    let offset = |key: &[u8; 4]| features.0.iter().find_map(|(tag, value)| {
        (&tag.to_bytes() == key).then_some(Abs::pt(f64::from(*value) / 1000.0))
    }).unwrap_or_default();
    let keep_groups = features.0.iter()
        .any(|(tag, value)| &tag.to_bytes() == b"DCLN" && *value != 0);
    (offset(b"DCST"), offset(b"DCLG"), keep_groups)
}

/// Converts laid-out paragraph lines into [`LineChild`] items with widow/orphan
/// and sticky metadata preserved.
pub(super) fn build_line_children<'a>(
    lines: Vec<Frame>,
    leading: Abs,
    styles: StyleChain<'a>,
) -> Vec<LineChild> {
    let align = styles.resolve(AlignElem::alignment);
    let costs = styles.get(TextElem::costs);
    let para_sticky = styles.get(BlockElem::sticky);
    let (top_spacing, external_leading, keep_groups) = line_features(styles);

    // Determine whether to prevent widow and orphans.
    let len = lines.len();
    let prevent_orphans =
        costs.orphan() > Ratio::zero() && len >= 2 && !lines[1].is_empty();
    let prevent_widows =
        costs.widow() > Ratio::zero() && len >= 2 && !lines[len - 2].is_empty();
    let prevent_all = len == 3 && prevent_orphans && prevent_widows;

    // Store the heights of lines at the edges because we'll potentially
    // need these later when `lines` is already moved.
    let height_at = |i| lines.get(i).map(Frame::height).unwrap_or_default();
    let front_1 = height_at(0);
    let front_2 = height_at(1);
    let back_2 = height_at(len.saturating_sub(2));
    let back_1 = height_at(len.saturating_sub(1));

    // A protected head or tail is one pagination decision. Record its
    // references before consuming the lines so the first line can reserve
    // the note area even when the reference occurs later in the group.
    let mut head_notes = if prevent_orphans {
        super::compose::line_group_notes(&lines[..if prevent_all { 3 } else { 2 }])
    } else {
        Box::default()
    };
    let mut tail_notes = if prevent_widows && len >= 4 {
        super::compose::line_group_notes(&lines[len - 2..])
    } else {
        Box::default()
    };
    let mut out = Vec::with_capacity(len);
    for (i, mut frame) in lines.into_iter().enumerate() {
        // Apply the external leading after measuring the line. Displacing
        // individual spans earlier can enlarge a mixed line and accumulate
        // an extra gap with each successive paragraph.
        if external_leading > Abs::zero() {
            let baseline = frame.baseline();
            frame.translate(typst_library::layout::Point::with_y(external_leading));
            frame.set_baseline(baseline);
        }
        // Flattening even one short line into its parent hides the split
        // boundary used by find_footnotes_with_cap for later references.
        if keep_groups {
            frame.set_kind(typst_library::layout::FrameKind::Hard);
        }
        // To prevent widows and orphans, we require enough space for
        // - all lines if it's just three
        // - the first two lines if we're at the first line
        // - the last two lines if we're at the second to last line
        let need = if prevent_all && i == 0 {
            front_1 + leading + front_2 + leading + back_1
        } else if prevent_orphans && i == 0 {
            front_1 + leading + front_2
        } else if prevent_widows && i >= 2 && i + 2 == len {
            back_2 + leading + back_1
        } else {
            frame.height()
        };

        // Word-совместимый keepNext на уровне строк: к следующему абзацу привязывается
        // только хвост (последние 2 строки при widowControl или 1 строка без него;
        // короткий абзац 1-3 строки при widowControl привязывается целиком).
        let sticky = if !para_sticky {
            false
        } else if prevent_all || (len <= 2 && (prevent_orphans || prevent_widows)) {
            true
        } else if prevent_widows {
            i + 2 >= len
        } else {
            i + 1 >= len
        };

        let group_notes = if i == 0 {
            std::mem::take(&mut head_notes)
        } else if i + 2 == len {
            std::mem::take(&mut tail_notes)
        } else {
            Box::default()
        };
        out.push(LineChild { frame, align, need, sticky, top_spacing, group_notes });
    }
    out
}

/// A prepared child in flow layout.
///
/// The larger variants are bump-boxed to keep the enum size down.
#[derive(Debug)]
pub enum Child<'a> {
    /// An introspection tag.
    Tag(&'a Tag),
    /// Relative spacing with a specific weakness level.
    Rel(Rel<Abs>, u8),
    /// Fractional spacing with a specific weakness level.
    Fr(Fr, u8),
    /// An already layouted line of a paragraph.
    Line(BumpBox<'a, LineChild>),
    /// A lazily laid-out paragraph in a flow that contains float exclusions.
    Par(BumpBox<'a, ParChild<'a>>),
    /// A rectangular float exclusion zone (`dc-float-excl:`).
    Exclusion(ExclusionSpec),
    /// An unbreakable block.
    Single(BumpBox<'a, SingleChild<'a>>),
    /// A breakable block.
    Multi(BumpBox<'a, MultiChild<'a>>),
    /// An absolutely or floatingly placed element.
    Placed(BumpBox<'a, PlacedChild<'a>>),
    /// A place flush.
    Flush,
    /// An explicit column break.
    Break(bool),
}

/// A child that encapsulates a layouted line of a paragraph.
#[derive(Debug, Clone)]
pub struct LineChild {
    pub frame: Frame,
    pub align: Axes<FixedAlignment>,
    pub need: Abs,
    pub group_notes: Box<[Packed<FootnoteElem>]>,
    pub sticky: bool,
    pub top_spacing: Abs,
}

/// A lazily laid-out paragraph deferred until distribution so active float
/// exclusions at its exact vertical offset can shape each line.
#[derive(Debug)]
pub struct ParChild<'a> {
    pub elem: &'a Packed<ParElem>,
    pub styles: StyleChain<'a>,
    pub locator: Locator<'a>,
    pub situation: ParSituation,
    pub spacing: Abs,
    pub leading: Abs,
    pub par_pad: ParPad,
    pub expand: bool,
}

impl<'a> ParChild<'a> {
    /// Lays out the paragraph lines given the current region base size and
    /// active float exclusions relative to the paragraph's top.
    pub fn layout(
        &self,
        engine: &mut Engine,
        base: Size,
        active: Vec<ActiveExclusion>,
    ) -> SourceResult<Vec<LineChild>> {
        let _guards = if active.is_empty() {
            None
        } else {
            let guard = exclusions::enter_with_pad(active, self.par_pad);
            let font_size = self.styles.resolve(TextElem::size);
            let par_guard = exclusions::begin_par(
                self.leading,
                font_size * 1.15,
                Some((self.par_pad.left, self.par_pad.right)),
            );
            Some((guard, par_guard))
        };
        let lines = crate::inline::layout_par(
            self.elem,
            engine,
            self.locator.relayout(),
            self.styles,
            base,
            self.expand,
            self.situation,
        )?
        .into_frames();
        Ok(build_line_children(lines, self.leading, self.styles))
    }
}

/// A child that encapsulates a prepared unbreakable block.
#[derive(Debug)]
pub struct SingleChild<'a> {
    pub align: Axes<FixedAlignment>,
    pub sticky: bool,
    pub alone: bool,
    pub fr: Option<Fr>,
    pub par_pad: Option<ParPad>,
    elem: &'a Packed<BlockElem>,
    styles: StyleChain<'a>,
    locator: Locator<'a>,
    cell: CachedCell<SourceResult<Frame>>,
}

impl SingleChild<'_> {
    /// The outer region decides whether a kept paragraph opens a page.
    pub fn top_spacing(&self) -> Abs {
        line_features(self.styles).0
    }

    /// Build the child's frame given the region's base size.
    pub fn layout(&self, engine: &mut Engine, region: Region) -> SourceResult<Frame> {
        self.cell.get_or_init(region, |region| self.layout_uncached(engine, region))
    }

    /// Build the child's frame without reading or writing the per-region cache
    /// (used when active float exclusions depend on vertical offset).
    pub fn layout_uncached(
        &self,
        engine: &mut Engine,
        mut region: Region,
    ) -> SourceResult<Frame> {
        // Vertical expansion is only kept if this block is the only child.
        region.expand.y &= self.alone;
        layout_single_impl(
            engine.world,
            engine.library,
            engine.introspector.into_raw(),
            engine.traced,
            TrackedMut::reborrow_mut(&mut engine.sink),
            engine.route.track(),
            self.elem,
            self.locator.track(),
            self.styles,
            region,
        )
    }
}

/// The internal implementation of [`SingleChild::layout`].
#[allow(clippy::too_many_arguments)]
fn layout_single_impl(
    world: Tracked<dyn World + '_>,
    library: &LazyHash<Library>,
    introspector: Tracked<dyn Introspector + '_>,
    traced: Tracked<Traced>,
    sink: TrackedMut<Sink>,
    route: Tracked<Route>,
    elem: &Packed<BlockElem>,
    locator: Tracked<Locator>,
    styles: StyleChain,
    region: Region,
) -> SourceResult<Frame> {
    let introspector = Protected::from_raw(introspector);
    let link = LocatorLink::new(locator);
    let locator = Locator::link(&link);
    let mut engine = Engine {
        library,
        world,
        introspector,
        traced,
        sink,
        route: Route::extend(route),
    };

    layout_and_modify(styles, |styles| {
        layout_single_block(elem, &mut engine, locator, styles, region)
    })
}

/// A child that encapsulates a prepared breakable block.
#[derive(Debug)]
pub struct MultiChild<'a> {
    pub align: Axes<FixedAlignment>,
    pub sticky: bool,
    alone: bool,
    pub par_pad: Option<ParPad>,
    elem: &'a Packed<BlockElem>,
    styles: StyleChain<'a>,
    locator: Locator<'a>,
    cell: CachedCell<SourceResult<Fragment>>,
}

impl<'a> MultiChild<'a> {
    /// Build the child's frames given regions.
    pub fn layout<'b>(
        &'b self,
        engine: &mut Engine,
        regions: Regions,
    ) -> SourceResult<(Frame, Option<MultiSpill<'a, 'b>>)> {
        let fragment = self.layout_full(engine, regions)?;
        self.split_fragment(fragment, regions, Vec::new(), ParPad::default())
    }

    /// Build the child's frames under active float exclusions without caching.
    pub fn layout_with_exclusions<'b>(
        &'b self,
        engine: &mut Engine,
        regions: Regions,
        first_exclusions: Vec<ActiveExclusion>,
    ) -> SourceResult<(Frame, Option<MultiSpill<'a, 'b>>)> {
        let pad = self.par_pad.unwrap_or_default();
        let fragment = {
            let _guard = exclusions::enter_with_pad(first_exclusions.clone(), pad);
            self.layout_full_uncached(engine, regions)?
        };
        self.split_fragment(fragment, regions, first_exclusions, pad)
    }

    fn split_fragment<'b>(
        &'b self,
        fragment: Fragment,
        regions: Regions,
        first_exclusions: Vec<ActiveExclusion>,
        first_par_pad: ParPad,
    ) -> SourceResult<(Frame, Option<MultiSpill<'a, 'b>>)> {
        let exist_non_empty_frame = fragment.iter().any(|f| !f.is_empty());

        // Extract the first frame.
        let mut frames = fragment.into_iter();
        let frame = frames.next().unwrap();

        // If there's more, return a `spill`.
        let mut spill = None;
        if frames.next().is_some() {
            spill = Some(MultiSpill {
                exist_non_empty_frame,
                multi: self,
                full: regions.full,
                first: regions.size.y,
                committed: vec![Size::new(regions.size.x, frame.height())],
                backlog: vec![],
                min_backlog_len: regions.backlog.len(),
                first_exclusions,
                first_par_pad,
            });
        }

        Ok((frame, spill))
    }

    /// The shared internal implementation of [`Self::layout`] and
    /// [`MultiSpill::layout`].
    fn layout_full(
        &self,
        engine: &mut Engine,
        regions: Regions,
    ) -> SourceResult<Fragment> {
        self.cell
            .get_or_init(regions, |regions| self.layout_full_uncached(engine, regions))
    }

    fn layout_full_uncached(
        &self,
        engine: &mut Engine,
        mut regions: Regions,
    ) -> SourceResult<Fragment> {
        // Vertical expansion is only kept if this block is the only child.
        regions.expand.y &= self.alone;
        layout_multi_impl(
            engine.world,
            engine.library,
            engine.introspector.into_raw(),
            engine.traced,
            TrackedMut::reborrow_mut(&mut engine.sink),
            engine.route.track(),
            self.elem,
            self.locator.track(),
            self.styles,
            regions,
        )
    }
}

/// The internal implementation of [`MultiChild::layout_full`].
#[allow(clippy::too_many_arguments)]
fn layout_multi_impl(
    world: Tracked<dyn World + '_>,
    library: &LazyHash<Library>,
    introspector: Tracked<dyn Introspector + '_>,
    traced: Tracked<Traced>,
    sink: TrackedMut<Sink>,
    route: Tracked<Route>,
    elem: &Packed<BlockElem>,
    locator: Tracked<Locator>,
    styles: StyleChain,
    regions: Regions,
) -> SourceResult<Fragment> {
    let introspector = Protected::from_raw(introspector);
    let link = LocatorLink::new(locator);
    let locator = Locator::link(&link);
    let mut engine = Engine {
        library,
        world,
        introspector,
        traced,
        sink,
        route: Route::extend(route),
    };

    layout_and_modify(styles, |styles| {
        layout_multi_block(elem, &mut engine, locator, styles, regions)
    })
}

/// The spilled remains of a `MultiChild` that broke across two regions.
#[derive(Debug, Clone)]
pub struct MultiSpill<'a, 'b> {
    pub(super) exist_non_empty_frame: bool,
    multi: &'b MultiChild<'a>,
    first: Abs,
    full: Abs,
    // Actual width and occupied height of each emitted region, independent
    // of the height available to the next fragment.
    committed: Vec<Size>,
    backlog: Vec<Abs>,
    min_backlog_len: usize,
    first_exclusions: Vec<ActiveExclusion>,
    first_par_pad: ParPad,
}

impl MultiSpill<'_, '_> {
    /// Build the spill's frames given regions, optionally applying active
    /// exclusions (such as deferred `TopBottom` bands) on the newly spilled
    /// region.
    pub fn layout(
        self,
        engine: &mut Engine,
        regions: Regions,
    ) -> SourceResult<(Frame, Option<Self>)> {
        self.layout_with_exclusions(engine, regions, Vec::new())
    }

    pub fn layout_with_exclusions(
        mut self,
        engine: &mut Engine,
        regions: Regions,
        spill_exclusions: Vec<ActiveExclusion>,
    ) -> SourceResult<(Frame, Option<Self>)> {
        // The first region becomes unchangeable and committed to our backlog.
        self.backlog.push(regions.size.y);

        // The remaining regions are ephemeral and may be replaced.
        let mut backlog: Vec<_> =
            self.backlog.iter().chain(regions.backlog).copied().collect();

        // Remove unnecessary backlog items to prevent it from growing
        // unnecessarily, changing the region's hash.
        while backlog.len() > self.min_backlog_len
            && backlog.last().copied() == regions.last
        {
            backlog.pop();
        }

        // Build the pod with the merged regions.
        let pod = Regions {
            size: Size::new(regions.size.x, self.first),
            expand: regions.expand,
            full: self.full,
            backlog: &backlog,
            last: regions.last,
        };

        // Extract the not-yet-processed frames.
        let spill_region_idx = self.backlog.len();
        // Replaying the prefix at the new column width would change how
        // much text the skipped frames consume. Keep their original line
        // widths and rebreak just the continuation against the new column.
        let mut first = self.first_exclusions.clone();
        let mut y = Abs::zero();
        for size in &self.committed {
            if !size.x.approx_eq(regions.size.x) && size.y > Abs::zero() {
                first.push(ActiveExclusion {
                    side: exclusions::ExclusionSide::PriorRegion,
                    y_start: y,
                    y_end: y + size.y,
                    inset: regions.size.x - size.x,
                });
            }
            y += size.y;
        }
        let fragment = if first.is_empty() && spill_exclusions.is_empty() {
            self.multi.layout_full(engine, pod)?
        } else {
            let later = (!spill_exclusions.is_empty()).then_some((spill_region_idx, spill_exclusions));
            let _guard = exclusions::enter_with_spill(
                first,
                later,
                self.first_par_pad,
            );
            self.multi.layout_full_uncached(engine, pod)?
        };
        let mut frames = fragment.into_iter().skip(self.backlog.len());

        // Ensure that the backlog never shrinks, so that unwrapping below is at
        // least fairly safe. Note that the whole region juggling here is
        // fundamentally not ideal: It is a compatibility layer between the old
        // (all regions provided upfront) & new (each region provided on-demand,
        // like an iterator) layout model. This approach is not 100% correct, as
        // in the old model later regions could have an effect on earlier
        // frames, but it's the best we can do for now, until the multi
        // layouters are refactored to the new model.
        self.min_backlog_len = self.min_backlog_len.max(backlog.len());

        // Save the first frame.
        let frame = frames.next().unwrap();

        // If there's more, return a `spill`.
        let mut spill = None;
        if frames.next().is_some() {
            self.committed.push(Size::new(regions.size.x, frame.height()));
            spill = Some(self);
        }

        Ok((frame, spill))
    }

    /// The alignment of the breakable block.
    pub fn align(&self) -> Axes<FixedAlignment> {
        self.multi.align
    }
}

/// A child that encapsulates a prepared placed element.
#[derive(Debug)]
pub struct PlacedChild<'a> {
    pub align_x: FixedAlignment,
    pub align_y: Smart<Option<FixedAlignment>>,
    pub scope: PlacementScope,
    pub float: bool,
    pub clearance: Abs,
    pub delta: Axes<Rel<Abs>>,
    pub tbl_excl: Option<AutoTableExclusion>,
    elem: &'a Packed<PlaceElem>,
    styles: StyleChain<'a>,
    locator: Locator<'a>,
    alignment: Smart<Alignment>,
    cell: CachedCell<SourceResult<Frame>>,
}

impl PlacedChild<'_> {
    /// Positioning metadata for a DirectCore full-width float.
    pub fn positioned_float(&self) -> Option<(bool, Abs)> {
        let label = self.elem.label()?.resolve();
        if &*label == "dc-anchor-float" {
            return Some((false, Abs::zero()));
        }
        let milli_pt = label.strip_prefix("dc-page-float-")?.parse::<u32>().ok()?;
        Some((true, Abs::pt(f64::from(milli_pt) / 1000.0)))
    }

    /// Distances above and below a text-anchored table spanning the columns.
    pub fn column_table_gaps(&self) -> Option<(Abs, Abs)> {
        let label = self.elem.label()?.resolve();
        let (above, below) = label.strip_prefix("dc-column-table-")?.split_once('-')?;
        let points = |value: &str| value.parse::<u32>().ok()
            .map(|milli| Abs::pt(f64::from(milli) / 1000.0));
        Some((points(above)?, points(below)?))
    }

    /// Build the child's frame given the region's base size.
    pub fn layout(&self, engine: &mut Engine, base: Size) -> SourceResult<Frame> {
        self.cell.get_or_init(base, |base| {
            let _pause = exclusions::pause();
            let align = self.alignment.unwrap_or_else(|| Alignment::CENTER);
            let aligned = AlignElem::alignment.set(align).wrap();
            let styles = self.styles.chain(&aligned);

            let mut frame = layout_and_modify(styles, |styles| {
                crate::layout_frame(
                    engine,
                    &self.elem.body,
                    self.locator.relayout(),
                    styles,
                    Region::new(base, Axes::splat(false)),
                )
            })?;

            if self.float {
                frame.set_parent(FrameParent::new(
                    self.elem.location().unwrap(),
                    Inherit::Yes,
                ));
            }

            Ok(frame)
        })
    }

    /// Lays out the placed body across regions so a side-wrapped floating table
    /// that overflows the current page can split cleanly onto the next page.
    pub fn layout_split(
        &self,
        engine: &mut Engine,
        base: Size,
        first_height: Abs,
    ) -> SourceResult<Vec<Frame>> {
        let _pause = exclusions::pause();
        let align = self.alignment.unwrap_or_else(|| Alignment::CENTER);
        let aligned = AlignElem::alignment.set(align).wrap();
        let styles = self.styles.chain(&aligned);
        let backlog = [base.y];
        let regions = Regions {
            size: Size::new(base.x, first_height),
            full: base.y,
            backlog: &backlog,
            last: Some(base.y),
            expand: Axes::splat(false),
        };
        let frag = crate::layout_fragment(
            engine,
            &self.elem.body,
            self.locator.relayout(),
            styles,
            regions,
        )?;
        Ok(frag.into_frames())
    }

    /// The element's location.
    pub fn location(&self) -> Location {
        self.elem.location().unwrap()
    }
}

/// Wraps a parameterized computation and caches its latest output.
///
/// - When the computation is performed multiple times consecutively with the
///   same argument, reuses the cache.
/// - When the argument changes, the new output is cached.
#[derive(Clone)]
struct CachedCell<T>(RefCell<Option<(u128, T)>>);

impl<T> CachedCell<T> {
    /// Create an empty cached cell.
    fn new() -> Self {
        Self(RefCell::new(None))
    }

    /// Perform the computation `f` with caching.
    fn get_or_init<F, I>(&self, input: I, f: F) -> T
    where
        I: Hash,
        T: Clone,
        F: FnOnce(I) -> T,
    {
        let input_hash = typst_utils::hash128(&input);

        let mut slot = self.0.borrow_mut();
        if let Some((hash, output)) = &*slot
            && *hash == input_hash
        {
            return output.clone();
        }

        let output = f(input);
        *slot = Some((input_hash, output.clone()));
        output
    }
}

impl<T> Default for CachedCell<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Debug for CachedCell<T> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.pad("CachedCell(..)")
    }
}
