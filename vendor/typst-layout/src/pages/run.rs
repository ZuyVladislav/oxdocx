use std::cell::Cell;

use comemo::{Track, Tracked, TrackedMut};
use typst_library::diag::SourceResult;
use typst_library::engine::{Engine, Route, Sink, Traced};
use typst_library::foundations::{
    Content, NativeElement, Resolve, Smart, StyleChain, Styles, Value,
};
use typst_library::introspection::{
    Counter, CounterDisplayElem, CounterKey, Introspector, Locator, LocatorLink,
    MetadataElem, Tag, TagElem,
};
use typst_library::layout::{
    Abs, AlignElem, Alignment, Axes, Binding, ColumnsElem, Dir, Frame, HAlignment,
    Length, OuterVAlignment, PageElem, Paper, Region, Regions, Rel, Sides, Size,
    VAlignment,
};
use typst_library::model::Numbering;
use typst_library::pdf::ArtifactKind;
use typst_library::routines::Pair;
use typst_library::text::{LocalName, TextElem};
use typst_library::visualize::Paint;
use typst_library::{Library, World};
use typst_utils::{LazyHash, Numeric, Protected};

use crate::flow::FootnoteColumns;
use crate::flow::{FlowMode, layout_flow};

/// A mostly finished layout for one page. Needs only knowledge of its exact
/// page number to be finalized into a `Page`. (Because the margins can depend
/// on the page number.)
#[derive(Clone)]
pub struct LayoutedPage {
    pub inner: Frame,
    pub margin: Sides<Abs>,
    pub margin_two_sided: bool,
    pub bleed: Sides<Abs>,
    pub bleed_two_sided: bool,
    pub binding: Binding,
    pub header: Option<Frame>,
    pub footer: Option<Frame>,
    pub background: Option<Frame>,
    pub foreground: Option<Frame>,
    pub fill: Smart<Option<Paint>>,
    pub numbering: Option<Numbering>,
    pub supplement: Content,
}

/// Layout a single page suitable  for parity adjustment.
pub fn layout_blank_page(
    engine: &mut Engine,
    locator: Locator,
    initial: StyleChain,
) -> SourceResult<LayoutedPage> {
    let layouted = layout_page_run(engine, &[], locator, initial, None, None, None)?;
    Ok(layouted.into_iter().next().unwrap())
}

/// Layout a page run with uniform properties.
#[typst_macros::time(name = "page run")]
pub fn layout_page_run(
    engine: &mut Engine,
    children: &[Pair],
    locator: Locator,
    initial: StyleChain,
    running_tops: Option<[Abs; 2]>,
    column_defs: Option<&[(Abs, Abs)]>,
    footnote_columns: Option<FootnoteColumns>,
) -> SourceResult<Vec<LayoutedPage>> {
    layout_page_run_impl(
        engine.world,
        engine.library,
        engine.introspector.into_raw(),
        engine.traced,
        TrackedMut::reborrow_mut(&mut engine.sink),
        engine.route.track(),
        children,
        locator.track(),
        initial,
        running_tops,
        column_defs,
        footnote_columns,
    )
}

/// The internal implementation of `layout_page_run`.
/// DirectCore-RS: не мемоизируем готовый Vec<LayoutedPage> в глобальный кэш comemo
/// (абзацы и фрагменты внутри уже кэшируются в layout_par/flow).
#[allow(clippy::too_many_arguments)]
fn layout_page_run_impl(
    world: Tracked<dyn World + '_>,
    library: &LazyHash<Library>,
    introspector: Tracked<dyn Introspector + '_>,
    traced: Tracked<Traced>,
    sink: TrackedMut<Sink>,
    route: Tracked<Route>,
    children: &[Pair],
    locator: Tracked<Locator>,
    initial: StyleChain,
    running_tops: Option<[Abs; 2]>,
    column_defs: Option<&[(Abs, Abs)]>,
    footnote_columns: Option<FootnoteColumns>,
) -> SourceResult<Vec<LayoutedPage>> {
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

    // Determine the page-wide styles.
    let styles = Styles::root(children, initial);
    let styles = StyleChain::new(&styles);

    // When one of the lengths is infinite the page fits its content along
    // that axis.
    let width = styles.resolve(PageElem::width).unwrap_or(Abs::inf());
    let height = styles.resolve(PageElem::height).unwrap_or(Abs::inf());
    let mut size = Size::new(width, height);
    if styles.get(PageElem::flipped) {
        std::mem::swap(&mut size.x, &mut size.y);
    }

    let mut min = width.min(height);
    if !min.is_finite() {
        min = Paper::A4.width();
    }

    // Determine the margins.
    let default = Rel::<Length>::from((2.5 / 21.0) * min);
    let margin = styles.get(PageElem::margin).unwrap_or_default();
    let margin_two_sided = margin.two_sided.unwrap_or(false);
    let margin = margin
        .sides
        .map(|side| side.and_then(Smart::custom).unwrap_or(default))
        .resolve(styles)
        .relative_to(size);

    let bleed = styles.get(PageElem::bleed);
    let bleed_two_sided = bleed.two_sided.unwrap_or(false);
    let bleed = bleed
        .sides
        .map(|side| side.unwrap_or(Rel::zero()))
        .resolve(styles)
        .relative_to(size);

    let fill = styles.get_cloned(PageElem::fill);
    let foreground = styles.get_ref(PageElem::foreground);
    let background = styles.get_ref(PageElem::background);
    let header_ascent = styles.resolve(PageElem::header_ascent).relative_to(margin.top);
    let footer_descent =
        styles.resolve(PageElem::footer_descent).relative_to(margin.bottom);
    let numbering = styles.get_ref(PageElem::numbering);
    let supplement = match styles.get_cloned(PageElem::supplement) {
        Smart::Auto => TextElem::packed(PageElem::local_name_in(styles)),
        Smart::Custom(content) => content.unwrap_or_default(),
    };
    let number_align = styles.get(PageElem::number_align);
    let binding = styles.get(PageElem::binding).unwrap_or_else(|| {
        match styles.resolve(TextElem::dir) {
            Dir::LTR => Binding::Left,
            _ => Binding::Right,
        }
    });

    // Construct the numbering (for header or footer).
    let numbering_marginal = numbering.as_ref().map(|numbering| {
        let both = match numbering {
            Numbering::Pattern(pattern) => pattern.pieces() >= 2,
            Numbering::Func(_) => true,
        };

        let mut counter = CounterDisplayElem::new(
            Counter::new(CounterKey::Page),
            Smart::Custom(numbering.clone()),
            both,
        )
        .pack();

        // We interpret the Y alignment as selecting header or footer
        // and then ignore it for aligning the actual number.
        if let Some(x) = number_align.x() {
            counter = counter.aligned(x.into());
        }

        counter
    });

    let header = styles.get_ref(PageElem::header);
    let footer = styles.get_ref(PageElem::footer);
    let (header, footer) = if matches!(number_align.y(), Some(OuterVAlignment::Top)) {
        (header.as_ref().unwrap_or(&numbering_marginal), footer.as_ref().unwrap_or(&None))
    } else {
        (header.as_ref().unwrap_or(&None), footer.as_ref().unwrap_or(&numbering_marginal))
    };

    // Поддержка нативного MS Word titlePg (разные верхние/нижние поля 1-й страницы секции).
    let mut first_margin_override: Option<(Abs, Abs)> = None;
    for (child, _) in children.iter().take(12) {
        let meta_opt = child.to_packed::<MetadataElem>().or_else(|| {
            child.to_packed::<TagElem>().and_then(|te| match &te.tag {
                Tag::Start(c, _) => c.to_packed::<MetadataElem>(),
                _ => None,
            })
        });
        if let Some(meta) = meta_opt {
            if let Value::Str(s) = &meta.value {
                if let Some(rest) = s.as_str().strip_prefix("dc-first-mar:") {
                    let mut it = rest.split(':');
                    if let (Some(a), Some(b)) = (it.next(), it.next()) {
                        if let (Ok(mt_pt), Ok(mb_pt)) = (a.parse::<f64>(), b.parse::<f64>()) {
                            first_margin_override = Some((Abs::pt(mt_pt), Abs::pt(mb_pt)));
                            break;
                        }
                    }
                }
            }
        }
    }

    // Layout the children.
    let area = size - margin.sum_by_axis();
    let margin_for = |index: usize| Sides {
        top: running_tops.map_or(margin.top, |tops| tops[index % 2]),
        ..margin
    };
    let first_margin = if let Some((f_mt, f_mb)) = first_margin_override {
        Sides {
            top: f_mt,
            bottom: f_mb,
            left: margin.left,
            right: margin.right,
        }
    } else {
        margin_for(0)
    };
    let regions = if first_margin_override.is_some() || running_tops.is_some() {
        let first_area = size - first_margin.sum_by_axis();
        Regions {
            size: first_area,
            full: first_area.y,
            backlog: &[],
            last: Some(area.y),
            expand: area.map(Abs::is_finite),
        }
    } else {
        Regions::repeat(area, area.map(Abs::is_finite))
    };
    macro_rules! layout_body {
        ($engine:expr, $locator:expr, $notes:expr) => {
        layout_flow(
            $engine,
            children,
            $locator,
            styles,
            regions,
            styles.get(PageElem::columns),
            styles.get(ColumnsElem::gutter).resolve(styles),
            FlowMode::Root,
            column_defs.filter(|defs| defs.len() == styles.get(PageElem::columns).get()),
            $notes,
            running_tops.map(|_| [1, 0].map(|i| size.y - margin_for(i).sum_by_axis().y)),
            Some([first_margin.top, margin_for(1).top, margin_for(2).top]),
            false,
        )
        };
    }
    let fragment = if let Some(columns) = footnote_columns.filter(|_| styles.get(PageElem::columns).get() == 1) {
        // A competing continuation still needs the native queue. Discard the
        // tentative run, including its diagnostics and location allocations,
        // before laying it out with the original single-stack semantics.
        let reject = Cell::new(false);
        let mut tentative_sink = Sink::default();
        {
            let mut trial = Engine {
                world: engine.world,
                library: engine.library,
                introspector: engine.introspector,
                traced: engine.traced,
                sink: tentative_sink.track_mut(),
                route: Route::extend(engine.route.track()),
            };
            let mut trial_locator = Locator::link(&link).split();
            layout_body!(&mut trial, &mut trial_locator, Some((columns, &reject)))?;
        }
        let retry = Cell::new(false);
        layout_body!(&mut engine, &mut locator, (!reject.get()).then_some((columns, &retry)))?
    } else {
        layout_body!(&mut engine, &mut locator, None)?
    };

    // Layouts a single marginal.
    let mut layout_marginal = |content: &Option<Content>, area, align| {
        let Some(content) = content else { return Ok(None) };
        let aligned = content.clone().set(AlignElem::alignment, align);
        crate::layout_frame(
            &mut engine,
            &aligned,
            locator.next(&content.span()),
            styles,
            Region::new(area, Axes::splat(true)),
        )
        .map(Some)
    };

    // Layout marginals.
    let mut layouted = Vec::with_capacity(fragment.len());

    let header = header.clone().map(|h| h.artifact(ArtifactKind::Header));
    let footer = footer.clone().map(|f| f.artifact(ArtifactKind::Footer));
    let background = background.clone().map(|b| b.artifact(ArtifactKind::Background));

    for (page_idx, inner) in fragment.into_iter().enumerate() {
        let page_margin = if page_idx == 0 { first_margin } else { margin_for(page_idx) };
        let header_size = Size::new(inner.width(), page_margin.top - header_ascent);
        let footer_size = Size::new(inner.width(), page_margin.bottom - footer_descent);
        let full_size = inner.size() + page_margin.sum_by_axis() + bleed.sum_by_axis();
        let mid = HAlignment::Center + VAlignment::Horizon;
        layouted.push(LayoutedPage {
            inner,
            fill: fill.clone(),
            numbering: numbering.clone(),
            supplement: supplement.clone(),
            header: layout_marginal(&header, header_size, Alignment::BOTTOM)?,
            footer: layout_marginal(&footer, footer_size, Alignment::TOP)?,
            background: layout_marginal(&background, full_size, mid)?,
            foreground: layout_marginal(foreground, full_size, mid)?,
            margin: page_margin,
            margin_two_sided,
            bleed,
            bleed_two_sided,
            binding,
        });
    }

    Ok(layouted)
}
