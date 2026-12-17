//! Typst's layout engine.

mod document;
mod flow;
mod grid;
mod image;
mod inline;
mod introspect;
mod lists;
mod math;
mod modifiers;
mod pad;
mod pages;
mod repeat;
mod rules;
mod shapes;
mod stack;
mod transforms;

pub use self::document::{Page, PagedDocument};
pub use self::flow::{layout_fragment, layout_frame};
pub use self::inline::{ProfileVertMetrics, WORD_CFG_VPATH, WordGdiGuard, lookup_vertical_metrics, simple_text_advance, simple_word_advance};
pub use self::introspect::PagedIntrospector;
pub use self::pages::{find_pane_marker, layout_document, layout_document_for_bundle};
pub use self::rules::register;
