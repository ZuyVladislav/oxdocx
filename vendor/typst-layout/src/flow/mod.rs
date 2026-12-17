//! Layout of content into a [`Frame`] or [`Fragment`].

mod block;
mod collect;
mod compose;
mod distribute;
pub(crate) mod exclusions;

pub(crate) use self::block::unbreakable_pod;

use std::cell::Cell;
use std::num::NonZeroUsize;
use std::rc::Rc;

use bumpalo::Bump;
use comemo::{Track, Tracked, TrackedMut};
use ecow::EcoVec;
use rustc_hash::FxHashSet;
use typst_library::diag::{At, SourceDiagnostic, SourceResult, bail};
use typst_library::engine::{Engine, Route, Sink, Traced};
use typst_library::foundations::{Content, Packed, Resolve, SequenceElem, StyleChain, Value};
use typst_library::introspection::{
    Introspector, Location, Locator, LocatorLink, MetadataElem, SplitLocator, Tag, TagElem,
};
use typst_library::layout::{
    Abs, Axes, ColumnsElem, Dir, Em, Fragment, Frame, PageElem, PlacementScope, Region,
    Regions, Rel, Size,
};
use typst_library::model::{FootnoteElem, FootnoteEntry, LineNumberingScope, ParLine};
use typst_library::pdf::ArtifactKind;
use typst_library::routines::{Arenas, FragmentKind, Pair, RealizationKind};
use typst_library::text::TextElem;
use typst_library::{Library, World};
use typst_utils::{LazyHash, NonZeroExt, Numeric, Protected};

use self::block::{layout_multi_block, layout_single_block};
use self::collect::{
    Child, LineChild, MultiChild, MultiSpill, ParChild, PlacedChild, SingleChild, collect,
};
use self::compose::{ColumnBalance, Composer, PositionedFloat, compose};
use self::distribute::distribute;

/// Lays out content into a single region, producing a single frame.
pub fn layout_frame(
    engine: &mut Engine,
    content: &Content,
    locator: Locator,
    styles: StyleChain,
    region: Region,
) -> SourceResult<Frame> {
    layout_fragment(engine, content, locator, styles, region.into())
        .map(Fragment::into_frame)
}

/// Lays out content into multiple regions.
///
/// When laying out into just one region, prefer [`layout_frame`].
pub fn layout_fragment(
    engine: &mut Engine,
    content: &Content,
    locator: Locator,
    styles: StyleChain,
    regions: Regions,
) -> SourceResult<Fragment> {
    layout_fragment_impl(
        engine.world,
        engine.library,
        engine.introspector.into_raw(),
        engine.traced,
        TrackedMut::reborrow_mut(&mut engine.sink),
        engine.route.track(),
        content,
        locator.track(),
        styles,
        regions,
        NonZeroUsize::ONE,
        Rel::zero(),
    )
}

/// Layout the columns.
///
/// This is different from just laying out into column-sized regions as the
/// columns can interact due to parent-scoped placed elements.
#[typst_macros::time(span = elem.span())]
pub fn layout_columns(
    elem: &Packed<ColumnsElem>,
    engine: &mut Engine,
    locator: Locator,
    styles: StyleChain,
    regions: Regions,
) -> SourceResult<Fragment> {
    layout_fragment_impl(
        engine.world,
        engine.library,
        engine.introspector.into_raw(),
        engine.traced,
        TrackedMut::reborrow_mut(&mut engine.sink),
        engine.route.track(),
        &elem.body,
        locator.track(),
        styles,
        regions,
        elem.count.get(styles),
        elem.gutter.resolve(styles),
    )
}

/// The internal implementation of [`layout_fragment`].
/// DirectCore-RS: не складываем одноразовые фрагменты в глобальный кэш comemo.
#[allow(clippy::too_many_arguments)]
fn layout_fragment_impl(
    world: Tracked<dyn World + '_>,
    library: &LazyHash<Library>,
    introspector: Tracked<dyn Introspector + '_>,
    traced: Tracked<Traced>,
    sink: TrackedMut<Sink>,
    route: Tracked<Route>,
    content: &Content,
    locator: Tracked<Locator>,
    styles: StyleChain,
    regions: Regions,
    columns: NonZeroUsize,
    column_gutter: Rel<Abs>,
) -> SourceResult<Fragment> {
    if !regions.size.x.is_finite() && regions.expand.x {
        bail!(content.span(), "cannot expand into infinite width");
    }
    if !regions.size.y.is_finite() && regions.expand.y {
        bail!(content.span(), "cannot expand into infinite height");
    }

    let introspector = Protected::from_raw(introspector);
    let link = LocatorLink::new(locator);
    let mut locator = Locator::link(&link).split();
    let mut engine = Engine {
        library,
        world,
        introspector,
        traced,
        sink,
        route: Route::extend(route),
    };

    engine.route.check_layout_depth().at(content.span())?;

    let mut kind = FragmentKind::Block;
    let arenas = Arenas::default();
    let children = (engine.library.routines.realize)(
        RealizationKind::Fragment { kind: &mut kind },
        &mut engine,
        &mut locator,
        &arenas,
        content,
        styles,
    )?;

    let mut balance_columns = false;
    let mut column_defs = None;
    if columns.get() > 1 {
        // Each metadata element can realize as a start/end tag pair. Read
        // the complete prefix, including widths after balance and margins,
        // without picking up markers from later in the flow.
        let prefix = children.iter().take_while(|(c, _)| {
            c.is::<TagElem>() || c.is::<MetadataElem>()
        });
        for (elem, _) in prefix {
            match metadata_string(elem) {
                Some("dc-balance-columns") => balance_columns = true,
                Some(value) if value.starts_with("dc-column-defs:") => {
                    column_defs = parse_column_definitions(value)
                        .filter(|defs| defs.len() == columns.get());
                }
                _ => {}
            }
        }
    }
    layout_flow(
        &mut engine,
        &children,
        &mut locator,
        styles,
        regions,
        columns,
        column_gutter,
        kind.into(),
        column_defs.as_deref(),
        None,
        None,
        None,
        balance_columns,
    )
}

pub(crate) fn metadata_string(elem: &Content) -> Option<&str> {
    match metadata_value(elem)? {
        Value::Str(value) => Some(value.as_str()),
        _ => None,
    }
}

fn metadata_value(elem: &Content) -> Option<&Value> {
    let metadata = elem.to_packed::<MetadataElem>().or_else(|| {
        let Tag::Start(content, _) = &elem.to_packed::<TagElem>()?.tag else {
            return None;
        };
        content.to_packed::<MetadataElem>()
    })?;
    Some(&metadata.value)
}

pub(crate) fn parse_column_definitions(value: &str) -> Option<Vec<(Abs, Abs)>> {
    let values = value.strip_prefix("dc-column-defs:")?.split(':')
        .map(str::parse::<f64>).collect::<Result<Vec<_>, _>>().ok()?;
    let pairs = values.chunks_exact(2);
    if values.len() < 4 || !pairs.remainder().is_empty() {
        return None;
    }
    pairs.map(|p| {
        (p[0].is_finite() && p[0] > 0.0 && p[1].is_finite() && p[1] >= 0.0)
            .then(|| (Abs::pt(p[0]), Abs::pt(p[1])))
    }).collect()
}

/// The mode a flow can be laid out in.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub enum FlowMode {
    /// A root flow with block-level elements. Like `FlowMode::Block`, but can
    /// additionally host footnotes and line numbers.
    Root,
    /// A flow whose children are block-level elements.
    Block,
    /// A flow whose children are inline-level elements.
    Inline,
}

impl From<FragmentKind> for FlowMode {
    fn from(value: FragmentKind) -> Self {
        match value {
            FragmentKind::Inline => Self::Inline,
            FragmentKind::Block => Self::Block,
        }
    }
}

/// Lays out realized content into regions, potentially with columns.
#[allow(clippy::too_many_arguments)]
pub fn layout_flow<'a>(
    engine: &mut Engine,
    children: &[Pair<'a>],
    locator: &mut SplitLocator<'a>,
    shared: StyleChain<'a>,
    regions: Regions,
    columns: NonZeroUsize,
    column_gutter: Rel<Abs>,
    mode: FlowMode,
    column_defs: Option<&[(Abs, Abs)]>,
    footnote_columns: Option<(FootnoteColumns, &Cell<bool>)>,
    following_heights: Option<[Abs; 2]>,
    page_tops: Option<[Abs; 3]>,
    balance_columns: bool,
) -> SourceResult<Fragment> {
    // Pause outer float exclusions when laying out a nested flow inside an
    // active inline paragraph (e.g. inline `#box[...]`, formulas, textboxes).
    let _nested_pause = if exclusions::is_in_par() {
        Some(exclusions::pause())
    } else {
        None
    };

    // Prepare configuration that is shared across the whole flow.
    let mut config = configuration(shared, regions, columns, column_gutter, mode, column_defs);
    if mode == FlowMode::Root {
        for (child, _) in children.iter().take(12) {
            match metadata_string(child) {
                Some("dc-footnote-cont-sep:none") => {
                    config.footnote.continuation_separator = Some(false);
                }
                Some("dc-footnote-cont-sep:full") => {
                    config.footnote.continuation_separator = Some(true);
                }
                _ => {}
            }
        }
    }
    if let Some((columns, reject)) = footnote_columns
        && regions.size.x.is_finite() && columns.width(regions.size.x) > Abs::zero()
    {
        config.footnote.columns = Some(columns);
        config.footnote.reject_partition = Some(reject);
    }

    // A full-width Word table after a column strip may start with only its
    // header on the closing page. The regular grid still repeats it on the
    // next page when the first data row cannot fit here.
    let opening_table_header = if mode == FlowMode::Block && !regions.expand.y {
        children.iter().take(4).find_map(|(child, _)| {
            let Value::Array(values) = metadata_value(child)? else { return None };
            let [Value::Str(tag), Value::Content(header)] = values.as_slice() else { return None };
            (tag.as_str() == "dc-opening-table-header").then_some(header)
        })
    } else {
        None
    };

    let column_metric = |prefix: &str| if balance_columns {
        children.iter().take_while(|(child, _)| {
            child.is::<TagElem>() || child.is::<MetadataElem>()
        }).find_map(|(child, _)| {
            let value = metadata_string(child)?.strip_prefix(prefix)?;
            value.parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.0).map(Abs::pt)
        })
    } else {
        None
    };

    let column_tail = column_metric("dc-column-tail:");
    let balance_end = column_metric("dc-balance-end:").unwrap_or_default();

    // Collect the elements into pre-processed children. These are much easier
    // to handle than the raw elements.
    let continuation_margins = if mode == FlowMode::Block && !regions.expand.y {
        children.iter().take(12).find_map(|(child, _)| {
            let values = metadata_string(child)?.strip_prefix("dc-column-margins:")?;
            let mut fields = values.split(':');
            let parse = |value: &str| value.parse::<f64>().ok()
                .filter(|value| value.is_finite()).map(Abs::pt);
            let top = parse(fields.next()?)?;
            let bottom = parse(fields.next()?)?;
            let clearance = match fields.next() {
                Some(value) => parse(value)?.max(Abs::zero()),
                None => Abs::zero(),
            };
            Some((top, bottom, clearance))
        })
    } else {
        None
    };
    // The distributor also consults later regions when deciding whether an
    // unbreakable child should move. Describe their real sizes up front so a
    // column cannot defer work forever in anticipation of a taller page.
    let resized_backlog;
    let mut regions = if let Some((top, bottom, clearance)) = continuation_margins {
        let resize = |height: Abs| (height - top - bottom - clearance).max(Abs::pt(1.0));
        resized_backlog = regions.backlog.iter().copied().map(resize).collect::<Vec<_>>();
        Regions {
            size: Size::new(regions.size.x, (regions.size.y - clearance).max(Abs::zero())),
            full: regions.full - clearance,
            backlog: &resized_backlog,
            last: regions.last.map(resize),
            ..regions
        }
    } else {
        regions
    };
    // A facing footer can reserve additional height through the page
    // run's alternating margins. Its background carries the actual body
    // top across explicit page breaks in that run.
    let footer_body_top = if mode == FlowMode::Root && following_heights.is_some() {
        shared.get_ref(PageElem::background).as_ref()
            .and_then(|background| background.to_packed::<SequenceElem>())
            .and_then(|sequence| sequence.children.first())
            .and_then(metadata_string)
            .and_then(|marker| marker.strip_prefix("dc-footer-body-top:"))
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|value| value.is_finite())
            .map(Abs::pt)
    } else {
        None
    };
    let has_first_margin = footer_body_top.is_some() && children.iter().take(12).any(|(child, _)| {
        metadata_string(child).is_some_and(|value| value.starts_with("dc-first-mar:"))
    });

    let bump = Bump::new();
    let children = collect(
        engine,
        &bump,
        children,
        locator.next(&()),
        Size::new(config.columns.width, regions.full),
        regions.expand.x,
        mode,
    )?;

    let mut work = Work::new(&children);
    let mut finished = vec![];

    // This loop runs once per region produced by the flow layout.
    loop {
        // Exclusions pushed by a parent page only apply to the opening region
        // of a breakable block, unless targeted spill exclusions were registered
        // for this spilled region index (e.g. deferred TopBottom float on page N+1).
        let _later_region_pause = if !finished.is_empty() {
            Some(exclusions::enter_later_region(finished.len()))
        } else {
            None
        };
        if let Some(heights) = following_heights {
            // Give breakable children a useful lookahead. On the taller parity an
            // oversized item must be allowed to overflow, as no later page fits it.
            regions.last = Some(regions.full.max(heights[finished.len() % 2]));
        }
        let page_top = page_tops.map(|tops| tops[match finished.len() {
            0 => 0,
            n => 1 + (n - 1) % 2,
        }]);
        let footer_shift = if finished.is_empty() && has_first_margin {
            Abs::zero()
        } else {
            page_top.zip(footer_body_top)
                .map_or(Abs::zero(), |(reserved_top, actual_top)| {
                    (reserved_top - actual_top).max(Abs::zero())
                })
        };
        let page_top = page_top.map(|top| top - footer_shift);
        let region_locator = locator.next(&());
        // A continuous section starts at the current cursor. Its own page
        // margins take effect on whatever part of the section spills over.
        let pod = regions;
        let top_inset = if finished.is_empty() { Abs::zero() } else {
            continuation_margins.map_or(Abs::zero(), |(top, _, _)| top)
        };
        let checkpoint = balance_columns.then(|| work.clone());
        let (mut frame, column_table, mut geometry) = compose(
            engine, &mut work, &config, region_locator.relayout(), pod, page_top, None,
        )?;
        if let Some(checkpoint) = checkpoint
            && !regions.expand.y && regions.size.y.is_finite() && work.done()
            && frame.height() > Abs::zero()
            && let Some(height) = balanced_column_height(
                engine, &checkpoint, &config, &region_locator, pod, page_top, column_table.as_ref(),
                frame.has_baseline(),
                // Only repartition a continuation that would otherwise
                // finish in one column. Leave a full page untouched.
                if !finished.is_empty() && config.columns.count == 2
                    && frame.has_baseline() && geometry.occupied == frame.height()
                {
                    balance_end
                } else {
                    Abs::zero()
                },
            )
        {
            work = checkpoint;
            let pod = Regions { size: Size::new(pod.size.x, height), ..pod };
            (frame, _, geometry) = compose(
                engine, &mut work, &config, region_locator, pod, page_top, column_table,
            )?;
        }
        if let Some(tail) = column_tail && work.done() {
            frame.size_mut().y += geometry.visible_tail(tail);
        }
        if finished.is_empty() && (frame.is_empty() || frame.height() <= Abs::pt(0.05))
            && !work.done() && regions.size.y > Abs::zero()
            && let Some(header) = opening_table_header
        {
            let header = layout_frame(
                engine, header, locator.next(&()), shared,
                Region::new(Size::new(pod.size.x, Abs::inf()), Axes::new(pod.expand.x, false)),
            )?;
            if !header.is_empty() && pod.size.y.fits(header.height()) {
                frame = header;
            }
        }
        if top_inset != Abs::zero() {
            frame.translate(typst_library::layout::Point::with_y(top_inset));
            frame.size_mut().y = (frame.height() + top_inset).max(Abs::zero());
        }
        if footer_shift > Abs::zero() {
            frame.translate(typst_library::layout::Point::with_y(-footer_shift));
        }
        finished.push(frame);
        if config.footnote.reject_partition.is_some_and(Cell::get) {
            break;
        }

        // Terminate the loop when everything is processed, though draining the
        // backlog if necessary.
        if work.done() && (!regions.expand.y || regions.backlog.is_empty()) {
            break;
        }

        if let Some(heights) = following_heights {
            regions.last = Some(heights[(finished.len() - 1) % 2]);
        }
        regions.next();
    }

    Ok(Fragment::frames(finished))
}

impl ColumnBalance {
    fn visible_tail(self, tail: Abs) -> Abs {
        (tail + self.excess.min(Abs::zero())).max(Abs::zero())
    }

    fn improves_geometry(self, other: Self) -> bool {
        !self.occupied.fits(other.occupied) && self.excess.abs() < other.excess.abs()
    }
}

// Project the excess in the final column over all tracks. A new
// partition is only useful if its extra height costs less than this
// allowance. Earlier columns may be taller for an indivisible block.
fn balance_cost(peak: Abs, last_excess: Abs, columns: usize) -> Abs {
    peak + last_excess.max(Abs::zero()) / columns as f64
}

#[test]
fn column_cost_accounts_for_the_terminal_overflow() {
    let full = balance_cost(Abs::pt(60.0), Abs::pt(12.0), 2);
    assert_eq!(full, Abs::pt(66.0));
    assert!(balance_cost(Abs::pt(61.0), Abs::pt(-8.0), 2) < full);
    assert!(balance_cost(Abs::pt(70.0), Abs::pt(-20.0), 2) > full);
    assert_eq!(balance_cost(Abs::pt(60.0), Abs::pt(12.0), 3), Abs::pt(64.0));
}


#[test]
fn closing_margin_uses_only_the_uncovered_part_of_the_last_column() {
    let balance = |excess| ColumnBalance {
        occupied: Abs::pt(100.0),
        excess: Abs::pt(excess),
        interior_split: None,
    };
    assert_eq!(balance(-12.0).visible_tail(Abs::pt(8.0)), Abs::zero());
    assert_eq!(balance(-3.0).visible_tail(Abs::pt(8.0)), Abs::pt(5.0));
    assert_eq!(balance(4.0).visible_tail(Abs::pt(8.0)), Abs::pt(8.0));
    let taller = ColumnBalance {
        occupied: Abs::pt(108.0),
        excess: Abs::pt(-18.0),
        interior_split: None,
    };
    assert!(balance(9.0).improves_geometry(taller));
    assert!(!balance(9.0).improves_geometry(balance(-12.0)));
    assert!(!balance(21.0).improves_geometry(taller));
}

/// Find a smaller height only after the section's remaining content fits in
/// this region. Earlier pages still fill normally, including table row splits.
fn balanced_column_height<'a, 'b>(
    engine: &Engine,
    checkpoint: &Work<'a, 'b>,
    config: &Config,
    locator: &Locator,
    regions: Regions,
    page_top: Option<Abs>,
    column_table: Option<&PositionedFloat<'a, 'b>>,
    first_column_has_baseline: bool,
    balance_end: Abs,
) -> Option<Abs> {
    let search = |reserve: Abs| {
        let mut min = Abs::zero();
        let mut max = regions.size.y;
        let mut best = None;
        let mut cost = Abs::inf();
        let mut chosen = ColumnBalance::default();
        for _ in 0..12 {
            if max - min <= Abs::pt(0.1) {
                break;
            }
            let height = (min + max) / 2.0;
            let pod = Regions { size: Size::new(regions.size.x, height), ..regions };
            let mut work = checkpoint.clone();
            let mut sink = Sink::default();
            let mut trial = Engine {
                world: engine.world,
                library: engine.library,
                introspector: engine.introspector,
                traced: engine.traced,
                sink: sink.track_mut(),
                route: Route::extend(engine.route.track()),
            };
            // Keep the anchor found in the unbalanced flow. The candidate heights
            // should only change where text wraps around the table.
            let fits = compose(
                &mut trial, &mut work, config, locator.relayout(), pod, page_top, column_table.cloned(),
            ).is_ok_and(|(frame, placed, balance)| {
                // Shrinking the region must not move every line out of the
                // first column just because its leading is discarded in the next.
                let complete = (column_table.is_none() || placed.is_some())
                    && (!first_column_has_baseline || frame.has_baseline())
                    && work.done() && height.fits(frame.height());
                if complete {
                    // A shorter trial region can force a group of linked lines
                    // into the last column. Score the actual occupied heights.
                    let peak = frame.height() + balance.visible_tail(reserve);
                    let score = balance_cost(peak, balance.excess + reserve, config.columns.count);
                    // An earlier break can restore weak paragraph spacing and
                    // leave an even larger gap. Do not pay for both effects only
                    // to move the taller edge to the preceding column.
                    if score <= cost || (reserve == Abs::zero() && balance.improves_geometry(chosen)) {
                        best = Some(height);
                        cost = score;
                        chosen = balance;
                    }
                }
                complete && height.fits(frame.height() + balance.visible_tail(reserve))
            });
            if fits {
                max = height;
            } else {
                min = height;
            }
        }
        best.map(|height| (height, chosen.interior_split))
    };
    let (natural, split) = search(Abs::zero())?;
    // A bare mark can only shift lines within the existing split. It
    // cannot move a whole paragraph or print a blank line.
    if balance_end > Abs::zero() && split.is_some()
        && let Some((height, next)) = search(balance_end)
        && next == split
    {
        return Some(height);
    }
    Some(natural)
}

/// Determine the flow's configuration.
fn configuration<'x>(
    shared: StyleChain<'x>,
    regions: Regions,
    columns: NonZeroUsize,
    column_gutter: Rel<Abs>,
    mode: FlowMode,
    column_defs: Option<&'x [(Abs, Abs)]>,
) -> Config<'x> {
    Config {
        mode,
        shared,
        columns: {
            let mut count = columns.get();
            if !regions.size.x.is_finite() {
                count = 1;
            }

            let gutter = column_gutter.relative_to(regions.base().x);
            let width = (regions.size.x - gutter * (count - 1) as f64) / count as f64;
            let dir = shared.resolve(TextElem::dir);
            ColumnConfig { count, width, gutter, dir, definitions: column_defs }
        },
        footnote: FootnoteConfig {
            separator: shared
                .get_cloned(FootnoteEntry::separator)
                .artifact(ArtifactKind::Other),
            continuation_separator: None,
            clearance: shared.resolve(FootnoteEntry::clearance),
            gap: shared.resolve(FootnoteEntry::gap),
            expand: regions.expand.x,
            columns: None,
            reject_partition: None,
        },
        line_numbers: (mode == FlowMode::Root).then(|| LineNumberConfig {
            scope: shared.get(ParLine::numbering_scope),
            default_clearance: {
                let width = if shared.get(PageElem::flipped) {
                    shared.resolve(PageElem::height)
                } else {
                    shared.resolve(PageElem::width)
                };

                // Clamp below is safe (min <= max): if the font size is
                // negative, we set min = max = 0; otherwise,
                // `0.75 * size <= 2.5 * size` for zero and positive sizes.
                (0.026 * width.unwrap_or_default()).clamp(
                    Em::new(0.75).resolve(shared).max(Abs::zero()),
                    Em::new(2.5).resolve(shared).max(Abs::zero()),
                )
            },
        }),
    }
}

/// The work that is left to do by flow layout.
///
/// The lifetimes 'a and 'b are used across flow layout:
/// - 'a is that of the content coming out of realization
/// - 'b is that of the collected/prepared children
#[derive(Clone)]
struct Work<'a, 'b> {
    /// Children that we haven't processed yet. This slice shrinks over time.
    children: &'b [Child<'a>],
    /// Leftovers from a breakable block.
    spill: Option<MultiSpill<'a, 'b>>,
    /// Leftovers from a lazily laid-out paragraph under float exclusions.
    par_spill: Option<ParSpill>,
    /// Queued floats that didn't fit in previous regions.
    floats: EcoVec<&'b PlacedChild<'a>>,
    /// Queued footnotes that didn't fit in previous regions.
    footnotes: EcoVec<Packed<FootnoteElem>>,
    /// Spilled frames of a footnote that didn't fully fit. Similar to `spill`.
    footnote_spill: Option<std::vec::IntoIter<Frame>>,
    /// Queued tags that will be attached to the next frame.
    tags: EcoVec<&'a Tag>,
    /// Deferred `TopBottom` float exclusions and their paired placed frames
    /// that did not fit on the anchor paragraph's page and move to the top of
    /// the following page.
    deferred_tb: DeferredTopBottom<'a, 'b>,
    /// Continuation frames of a side-wrapped floating table (`dc-tbl-excl:`)
    /// that split across a page boundary.
    deferred_tbl_spill: Option<DeferredTableSpill<'a, 'b>>,
    /// Identifies floats and footnotes that can be skipped if visited because
    /// they were already handled and incorporated as column or page level
    /// insertions.
    skips: Rc<FxHashSet<Location>>,
}

/// Deferred `TopBottom` exclusion specs and paired `#place(...)` children
/// waiting for the next region.
#[derive(Clone, Default)]
pub(super) struct DeferredTopBottom<'a, 'b> {
    pub(super) specs: EcoVec<exclusions::ExclusionSpec>,
    pub(super) placed: EcoVec<&'b PlacedChild<'a>>,
}

/// Continuation frames of a side-wrapped floating table that split across a
/// region boundary, carried onto the top of the next region.
#[derive(Clone)]
pub(super) struct DeferredTableSpill<'a, 'b> {
    pub(super) frames: Vec<Frame>,
    pub(super) placed: &'b PlacedChild<'a>,
    pub(super) excl: exclusions::AutoTableExclusion,
}

/// Remaining lines of a lazily laid-out paragraph after a page break.
#[derive(Clone)]
pub(super) struct ParSpill {
    pub(super) lines: Vec<LineChild>,
    pub(super) leading: Abs,
    pub(super) trailing_spacing: Abs,
}

impl<'a, 'b> Work<'a, 'b> {
    /// Create the initial work state from a list of children.
    fn new(children: &'b [Child<'a>]) -> Self {
        Self {
            children,
            spill: None,
            par_spill: None,
            floats: EcoVec::new(),
            footnotes: EcoVec::new(),
            footnote_spill: None,
            tags: EcoVec::new(),
            deferred_tb: DeferredTopBottom::default(),
            deferred_tbl_spill: None,
            skips: Rc::new(FxHashSet::default()),
        }
    }

    /// Get the first unprocessed child, from the start of the slice.
    fn head(&self) -> Option<&'b Child<'a>> {
        self.children.first()
    }

    /// Mark the `head()` child as processed, advancing the slice by one.
    fn advance(&mut self) {
        self.children = &self.children[1..];
    }

    /// Whether all work is done. This means we can terminate flow layout.
    fn done(&self) -> bool {
        self.children.is_empty()
            && self.spill.is_none()
            && self.par_spill.is_none()
            && self.floats.is_empty()
            && self.footnote_spill.is_none()
            && self.footnotes.is_empty()
            && self.deferred_tb.specs.is_empty()
            && self.deferred_tb.placed.is_empty()
            && self.deferred_tbl_spill.is_none()
    }

    /// Add skipped floats and footnotes from the insertion areas to the skip
    /// set.
    fn extend_skips(&mut self, skips: &[Location]) {
        if !skips.is_empty() {
            Rc::make_mut(&mut self.skips).extend(skips.iter().copied());
        }
    }
}

/// Shared configuration for the whole flow.
struct Config<'x> {
    /// Whether this is the root flow, which can host footnotes and line
    /// numbers.
    mode: FlowMode,
    /// The styles shared by the whole flow. This is used for footnotes and line
    /// numbers.
    shared: StyleChain<'x>,
    /// Settings for columns.
    columns: ColumnConfig<'x>,
    /// Settings for footnotes.
    footnote: FootnoteConfig<'x>,
    /// Settings for line numbers.
    line_numbers: Option<LineNumberConfig>,
}

/// Independent column geometry for the footnotes of a nested-column page run.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FootnoteColumns {
    count: NonZeroUsize,
    gutter: Abs,
    separator: bool,
}

impl FootnoteColumns {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let mut fields = value.strip_prefix("dc-footnote-columns:")?.split(':');
        let count: NonZeroUsize = fields.next()?.parse().ok()?;
        let gutter: f64 = fields.next()?.parse().ok()?;
        let separator = fields.next()?.parse().ok()?;
        (fields.next().is_none() && (2..=45).contains(&count.get()) && gutter.is_finite() && gutter >= 0.0)
            .then_some(Self { count, gutter: Abs::pt(gutter), separator })
    }

    fn width(self, band_width: Abs) -> Abs {
        (band_width - self.gutter * (self.count.get() - 1) as f64) / self.count.get() as f64
    }
}

/// Configuration of footnotes.
struct FootnoteConfig<'a> {
    /// The separator between flow content and footnotes. Typically a line.
    separator: Content,
    /// Optional explicit override for spilled footnote continuation separators
    /// (`Some(false)` suppresses it, `Some(true)` / `None` expands a horizontal
    /// rule to full column width).
    continuation_separator: Option<bool>,
    /// The amount of space left above the separator.
    clearance: Abs,
    /// The gap between footnote entries.
    gap: Abs,
    /// Whether horizontal expansion is enabled for footnotes.
    expand: bool,
    columns: Option<FootnoteColumns>,
    reject_partition: Option<&'a Cell<bool>>,
}

/// Configuration of columns.
struct ColumnConfig<'a> {
    /// The number of columns.
    count: usize,
    /// The width of each column.
    width: Abs,
    /// The amount of space between columns.
    gutter: Abs,
    /// Explicit widths and gaps when the source defines unequal columns.
    definitions: Option<&'a [(Abs, Abs)]>,
    /// The horizontal direction in which columns progress. Defined by
    /// `text.dir`.
    dir: Dir,
}

/// Configuration of line numbers.
struct LineNumberConfig {
    /// Where line numbers are reset.
    scope: LineNumberingScope,
    /// The default clearance for `auto`.
    ///
    /// This value should be relative to the page's width, such that the
    /// clearance between line numbers and text is small when the page is,
    /// itself, small. However, that could cause the clearance to be too small
    /// or too large when considering the current text size; in particular, a
    /// larger text size would require more clearance to be able to tell line
    /// numbers apart from text, whereas a smaller text size requires less
    /// clearance so they aren't way too far apart. Therefore, the default
    /// value is a percentage of the page width clamped between `0.75em` and
    /// `2.5em`.
    default_clearance: Abs,
}

/// The result type for flow layout.
///
/// The `Err(_)` variant incorporate control flow events for finishing and
/// relayouting regions.
type FlowResult<T> = Result<T, Stop>;

/// A control flow event during flow layout.
enum Stop {
    /// Indicates that the current subregion should be finished. Can be caused
    /// by a lack of space (`false`) or an explicit column break (`true`).
    Finish(bool),
    /// Indicates that a breakable block containing a footnote whose entry did
    /// not fit should be relaid out capped at the given vertical height so the
    /// line hosting the footnote reference migrates together with its entry.
    MigrateFootnote(Abs),
    /// Indicates that the given scope should be relayouted.
    Relayout(PlacementScope),
    /// A fatal error.
    Error(EcoVec<SourceDiagnostic>),
}

impl From<EcoVec<SourceDiagnostic>> for Stop {
    fn from(error: EcoVec<SourceDiagnostic>) -> Self {
        Stop::Error(error)
    }
}
