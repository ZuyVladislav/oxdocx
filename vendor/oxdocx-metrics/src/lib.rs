//! Zero-dependency numeric OpenType DCMM and RTL font metric tables.
//!
//! Contains strictly numeric glyph advance, kerning, vertical-metric, and math-metric
//! tables (zero glyph outlines or proprietary font binaries, Apache-2.0) shared by both
//! the native direct layout engine and the legacy layout backend.

pub mod east_asian_font;
pub mod metric_match;
pub mod rtl_face;
pub mod rtl_simplified_kern;
pub mod rtl_width_data;

pub use self::metric_match::{
    BottomEdgeKind, CambriaMathGlyphEm, MathKernCorner, ProfileVertMetrics, TopEdgeKind,
    is_cambria_math_substituted, is_dejavu_fallback_symbol, is_text_advance_matched,
    lookup_cambria_horiz_vmetrics_em, lookup_cambria_math_glyph_em,
    lookup_cambria_math_glyph_ssty_em, lookup_cambria_math_kern_em,
    lookup_cambria_ssty_advance_em, lookup_cambria_vert_variant_em, lookup_text_advance_em,
    lookup_text_edges_em, lookup_text_kern_em, lookup_vertical_metrics, simple_text_advance,
    simple_word_advance, symbol_pua_to_unicode,
};
