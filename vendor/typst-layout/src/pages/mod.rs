//! Layout of content into a [`PagedDocument`].

mod collect;
mod finalize;
mod run;

use comemo::{Track, Tracked, TrackedMut};
use ecow::EcoVec;
use typst_library::diag::SourceResult;
use typst_library::engine::{Engine, Route, Sink, Traced};
use typst_library::foundations::{Content, StyleChain};
use typst_library::introspection::{
    Introspector, Locator, LocatorLink, ManualPageCounter, SplitLocator, TagElem,
};
use typst_library::layout::{Abs, FrameItem, Point};
use typst_library::model::DocumentInfo;
use typst_library::routines::{Arenas, Pair, RealizationKind};
use typst_library::{Library, World};
use typst_utils::{LazyHash, Protected};

use self::collect::{Item, collect};
use self::finalize::finalize;
pub use self::finalize::find_pane_marker;
use self::run::{LayoutedPage, layout_blank_page, layout_page_run};
use crate::{Page, PagedDocument};
use crate::flow::FootnoteColumns;

/// Layout content into a document.
///
/// This first performs root-level realization and then lays out the resulting
/// elements. In contrast to [`layout_fragment`](crate::layout_fragment),
/// this does not take regions since the regions are defined by the page
/// configuration in the content and style chain.
#[typst_macros::time(name = "layout document")]
pub fn layout_document(
    engine: &mut Engine,
    content: &Content,
    styles: StyleChain,
) -> SourceResult<PagedDocument> {
    layout_document_impl(
        engine.world,
        engine.library,
        engine.introspector.into_raw(),
        engine.traced,
        TrackedMut::reborrow_mut(&mut engine.sink),
        engine.route.track(),
        content,
        styles,
    )
}

/// The internal implementation of `layout_document`.
/// DirectCore-RS: не мемоизируем готовый PagedDocument целиком в глобальный кэш comemo,
/// чтобы в одноразовом пакетном режиме не удерживать сотни мегабайт страниц между документами.
#[allow(clippy::too_many_arguments)]
fn layout_document_impl(
    world: Tracked<dyn World + '_>,
    library: &LazyHash<Library>,
    introspector: Tracked<dyn Introspector + '_>,
    traced: Tracked<Traced>,
    sink: TrackedMut<Sink>,
    route: Tracked<Route>,
    content: &Content,
    styles: StyleChain,
) -> SourceResult<PagedDocument> {
    layout_document_common(
        library,
        world,
        introspector,
        traced,
        sink,
        route,
        content,
        Locator::root(),
        styles,
    )
}

/// Layout content into a document, as part of a bundle compilation process.
#[typst_macros::time(name = "layout document")]
pub fn layout_document_for_bundle(
    engine: &mut Engine,
    content: &Content,
    locator: Locator,
    styles: StyleChain,
) -> SourceResult<PagedDocument> {
    layout_document_for_bundle_impl(
        engine.world,
        engine.library,
        engine.introspector.into_raw(),
        engine.traced,
        TrackedMut::reborrow_mut(&mut engine.sink),
        engine.route.track(),
        content,
        locator.track(),
        styles,
    )
}

/// The internal implementation of `layout_document_for_bundle`.
#[allow(clippy::too_many_arguments)]
fn layout_document_for_bundle_impl(
    world: Tracked<dyn World + '_>,
    library: &LazyHash<Library>,
    introspector: Tracked<dyn Introspector + '_>,
    traced: Tracked<Traced>,
    sink: TrackedMut<Sink>,
    route: Tracked<Route>,
    content: &Content,
    locator: Tracked<Locator>,
    styles: StyleChain,
) -> SourceResult<PagedDocument> {
    let link = LocatorLink::new(locator);
    layout_document_common(
        library,
        world,
        introspector,
        traced,
        sink,
        route,
        content,
        Locator::link(&link),
        styles,
    )
}

/// The shared, unmemoized implementation of `layout_document` and
/// `layout_document_for_bundle`.
#[allow(clippy::too_many_arguments)]
fn layout_document_common(
    library: &LazyHash<Library>,
    world: Tracked<dyn World + '_>,
    introspector: Tracked<dyn Introspector + '_>,
    traced: Tracked<Traced>,
    sink: TrackedMut<Sink>,
    route: Tracked<Route>,
    content: &Content,
    locator: Locator,
    styles: StyleChain,
) -> SourceResult<PagedDocument> {
    let introspector = Protected::from_raw(introspector);
    let mut locator = locator.split();
    let mut engine = Engine {
        library,
        world,
        introspector,
        traced,
        sink,
        route: Route::extend(route).unnested(),
    };

    // Mark the external styles as "outside" so that they are valid at the page
    // level.
    let styles = styles.to_map().outside();
    let styles = StyleChain::new(&styles);
    let arenas = Arenas::default();

    let mut info = DocumentInfo::default();
    info.populate(styles);
    info.populate_locale(styles);

    let mut children = (engine.library.routines.realize)(
        RealizationKind::Document { info: &mut info },
        &mut engine,
        &mut locator,
        &arenas,
        content,
        styles,
    )?;

    let pages = layout_pages(&mut engine, &mut children, &mut locator, styles)?;

    Ok(PagedDocument::new(pages, info))
}

/// Section header heights survive explicit page breaks within the same section.
/// A page-number restart applies only to the first run of the section.
#[derive(Clone, Copy)]
struct HeaderTops {
    odd: Abs,
    even: Abs,
    restart: Option<u64>,
}

fn section_properties(
    children: &[Pair],
    headers: &mut Option<HeaderTops>,
    columns: &mut Option<Vec<(Abs, Abs)>>,
    footnotes: &mut Option<FootnoteColumns>,
) {
    for (elem, _) in children.iter().take(12) {
        let Some(value) = crate::flow::metadata_string(elem) else { continue };
        if value.starts_with("sec-start-") {
            *headers = None;
            *columns = None;
            *footnotes = None;
        } else if let Some(grid) = FootnoteColumns::parse(value) {
            *footnotes = Some(grid);
        } else if value.starts_with("dc-column-defs:") {
            if let Some(defs) = crate::flow::parse_column_definitions(value) {
                *columns = Some(defs);
            }
        } else if let Some(body) = value.strip_prefix("dc-header-tops:") {
            let mut fields = body.split(':');
            let parse = |s: Option<&str>| s?.parse::<f64>().ok().filter(|v| v.is_finite());
            if let (Some(odd), Some(even)) = (parse(fields.next()), parse(fields.next())) {
                *headers = Some(HeaderTops {
                    odd: Abs::pt(odd),
                    even: Abs::pt(even),
                    restart: fields.next().and_then(|n| n.parse().ok()),
                });
            }
        }
    }
}

/// Layouts the document's pages.
fn layout_pages<'a>(
    engine: &mut Engine,
    children: &'a mut [Pair<'a>],
    locator: &mut SplitLocator<'a>,
    styles: StyleChain<'a>,
) -> SourceResult<EcoVec<Page>> {
    // Slice up the children into logical parts.
    let items = collect(children, locator, styles);

    let mut active = None;
    let mut active_columns = None;
    let mut active_footnotes = None;
    let section_properties_by_item: Vec<_> = items.iter().map(|item| match item {
        Item::Run(children, ..) => {
            section_properties(children, &mut active, &mut active_columns, &mut active_footnotes);
            let current = active;
            if let Some(spec) = &mut active {
                spec.restart = None;
            }
            (current, active_columns.clone(), active_footnotes)
        }
        Item::Tags(children) => {
            section_properties(children, &mut active, &mut active_columns, &mut active_footnotes);
            (None, None, None)
        }
        _ => (None, None, None),
    }).collect();

    // Uniform runs still lay out in parallel. A run with alternating headers
    // needs the page counter after all preceding content has been finalized.
    let mut runs = engine.parallelize(
        items.iter().zip(&section_properties_by_item).filter_map(|(item, (header, columns, footnotes))| match item {
            Item::Run(children, initial, locator) if header.is_none() => {
                Some((children, initial, locator.relayout(), columns.as_deref(), *footnotes))
            }
            _ => None,
        }),
        |engine, (children, initial, locator, columns, footnotes)| {
            layout_page_run(engine, children, locator, *initial, None, columns, footnotes)
        },
    );

    let mut pages = EcoVec::new();
    let mut tags = vec![];
    let mut counter = ManualPageCounter::new();

    // Collect and finalize the runs, handling things like page parity and tags
    // between pages.
    for (item, (header, columns, footnotes)) in items.iter().zip(&section_properties_by_item) {
        match item {
            Item::Run(children, initial, locator) => {
                let layouted = if let Some(header) = header {
                    let number = header.restart.unwrap_or_else(|| counter.logical());
                    let tops = if number % 2 == 1 {
                        [header.odd, header.even]
                    } else {
                        [header.even, header.odd]
                    };
                    layout_page_run(engine, children, locator.relayout(), *initial, Some(tops), columns.as_deref(), *footnotes)?
                } else {
                    runs.next().unwrap()?
                };
                for layouted in layouted {
                    let page = finalize(engine, &mut counter, &mut tags, layouted)?;
                    pages.push(page);
                }
            }
            Item::Parity(parity, initial, locator) => {
                if !parity.matches(pages.len()) {
                    continue;
                }

                let layouted = layout_blank_page(engine, locator.relayout(), *initial)?;
                let page = finalize(engine, &mut counter, &mut tags, layouted)?;
                pages.push(page);
            }
            Item::Tags(items) => {
                tags.extend(
                    items
                        .iter()
                        .filter_map(|(c, _)| c.to_packed::<TagElem>())
                        .map(|elem| elem.tag.clone()),
                );
            }
        }
    }

    // Add the remaining tags to the very end of the last page.
    if !tags.is_empty() {
        let last = pages.make_mut().last_mut().unwrap();
        let pos = Point::with_y(last.frame.height());
        last.frame
            .push_multiple(tags.into_iter().map(|tag| (pos, FrameItem::Tag(tag))));
    }

    Ok(pages)
}
