//! Direct native Word layout pipeline (`OxDocx v2`):
//! `DOCX OOXML -> WordDocIR -> rustybuzz + ttf-parser + unicode-bidi + OpenType MATH + Word Paginator -> vendor/krilla -> PDF`.
//!
//! Runs 100% natively in pure Rust with zero Typst dependency.

pub mod extract;
pub mod font_pool;
pub mod ir;
pub mod linebreak;
pub mod math_fallback;
pub mod math_layout;
pub mod paginator;
pub mod render_krilla;
pub mod review_margin;
mod rtl_metrics;
pub mod shaper;
pub mod table_layout;
#[cfg(test)]
mod tests;

use std::path::Path;

use crate::{CompileOptions, EnvOptions, RenderOutput, StageTimer};

pub use extract::{extract_docx_bytes_to_ir, extract_docx_path_to_ir};
pub use ir::WordDocIR;

/// Reusable direct Word layout engine that prewarms only the lightweight OpenType `FontIndex`.
pub struct DirectLayoutEngine {
    _env_opts: EnvOptions,
}

impl DirectLayoutEngine {
    pub fn new(opts: EnvOptions) -> Self {
        crate::metrics::configure_fonts(opts.pure_rust, opts.font_dirs.clone());
        crate::metrics::prewarm_file_index();
        Self { _env_opts: opts }
    }

    /// Creates an engine using fonts already registered via [`crate::configure_memory_fonts`].
    pub fn new_in_memory() -> Self {
        Self {
            _env_opts: EnvOptions {
                pure_rust: true,
                ..EnvOptions::default()
            },
        }
    }

    pub fn typst_fallback_initialized(&self) -> bool {
        false
    }

    pub fn compile_docx_to_pdf(
        &self,
        docx_path: &Path,
        opts: &CompileOptions,
    ) -> Result<RenderOutput, String> {
        let t0 = StageTimer::start();
        let ir = extract_docx_path_to_ir(docx_path, opts)?;
        let parse_s = t0.elapsed_secs();
        render_word_ir_to_pdf(ir, opts, parse_s)
    }

    pub fn compile_docx_bytes_to_pdf(
        &self,
        bytes: &[u8],
        opts: &CompileOptions,
    ) -> Result<RenderOutput, String> {
        let t0 = StageTimer::start();
        let ir = extract_docx_bytes_to_ir(bytes, opts)?;
        let parse_s = t0.elapsed_secs();
        render_word_ir_to_pdf(ir, opts, parse_s)
    }
}

/// Returns `true` if any paragraph or table cell in `ir` contains an `<m:oMath>` fallback node.
pub fn ir_contains_math(ir: &WordDocIR) -> bool {
    fn blocks_have_math(blocks: &[ir::BlockIR]) -> bool {
        blocks.iter().any(|b| match b {
            ir::BlockIR::Paragraph(p) => p
                .inlines
                .iter()
                .any(|inl| matches!(inl, ir::InlineIR::MathFallback(_))),
            ir::BlockIR::Table(t) => t
                .rows
                .iter()
                .any(|r| r.cells.iter().any(|c| blocks_have_math(&c.blocks))),
        })
    }

    ir.sections.iter().any(|sec| {
        blocks_have_math(&sec.blocks)
            || sec
                .headers_footers
                .default_header
                .as_ref()
                .is_some_and(|s| blocks_have_math(&s.blocks))
            || sec
                .headers_footers
                .first_header
                .as_ref()
                .is_some_and(|s| blocks_have_math(&s.blocks))
            || sec
                .headers_footers
                .even_header
                .as_ref()
                .is_some_and(|s| blocks_have_math(&s.blocks))
            || sec
                .headers_footers
                .default_footer
                .as_ref()
                .is_some_and(|s| blocks_have_math(&s.blocks))
            || sec
                .headers_footers
                .first_footer
                .as_ref()
                .is_some_and(|s| blocks_have_math(&s.blocks))
            || sec
                .headers_footers
                .even_footer
                .as_ref()
                .is_some_and(|s| blocks_have_math(&s.blocks))
    })
}

/// Compiles a `.docx` file on disk directly to PDF via `WordDocIR` + native Word paginator + `krilla`.
pub fn compile_docx_path_direct(
    docx_path: &Path,
    opts: &CompileOptions,
) -> Result<RenderOutput, String> {
    let t0 = StageTimer::start();
    let ir = extract_docx_path_to_ir(docx_path, opts)?;
    let parse_s = t0.elapsed_secs();
    render_word_ir_to_pdf(ir, opts, parse_s)
}

/// Compiles in-memory `.docx` bytes directly to PDF via `WordDocIR` + native Word paginator + `krilla`.
pub fn compile_docx_bytes_direct(
    bytes: &[u8],
    opts: &CompileOptions,
) -> Result<RenderOutput, String> {
    let t0 = StageTimer::start();
    let ir = extract_docx_bytes_to_ir(bytes, opts)?;
    let parse_s = t0.elapsed_secs();
    render_word_ir_to_pdf(ir, opts, parse_s)
}

/// Layouts an extracted [`WordDocIR`] natively and serializes it to PDF via `vendor/krilla`.
pub fn render_word_ir_to_pdf(
    ir: WordDocIR,
    opts: &CompileOptions,
    parse_s: f64,
) -> Result<RenderOutput, String> {
    let math_bank = math_fallback::MathFallbackBank::new_native(ir.settings.compatibility_mode);
    render_word_ir_with_math_bank(ir, opts, math_bank, parse_s)
}

/// Returns `true` if `ir` contains any visible text, field result, list marker, or math expression
/// that requires at least one usable font face to render.
pub fn ir_has_visible_text(ir: &WordDocIR) -> bool {
    fn blocks_have_text(blocks: &[ir::BlockIR]) -> bool {
        blocks.iter().any(|b| match b {
            ir::BlockIR::Paragraph(p) => {
                p.list_marker.is_some()
                    || p.inlines.iter().any(|inl| match inl {
                        ir::InlineIR::Text(tr) | ir::InlineIR::BorderedText { run: tr, .. } => {
                            !tr.text.trim().is_empty()
                        }
                        ir::InlineIR::Field { fallback_text, .. } => {
                            !fallback_text.trim().is_empty()
                        }
                        ir::InlineIR::FootnoteRef { mark_text, .. } => {
                            !mark_text.trim().is_empty()
                        }
                        ir::InlineIR::Ruby(_)
                        | ir::InlineIR::Math(_)
                        | ir::InlineIR::MathFallback(_) => true,
                        _ => false,
                    })
                    || p.anchored_textboxes
                        .iter()
                        .any(|tb| blocks_have_text(&tb.blocks))
            }
            ir::BlockIR::Table(t) => t
                .rows
                .iter()
                .any(|r| r.cells.iter().any(|c| blocks_have_text(&c.blocks))),
        })
    }

    ir.sections.iter().any(|sec| {
        blocks_have_text(&sec.blocks)
            || sec
                .headers_footers
                .default_header
                .as_ref()
                .is_some_and(|s| blocks_have_text(&s.blocks))
            || sec
                .headers_footers
                .first_header
                .as_ref()
                .is_some_and(|s| blocks_have_text(&s.blocks))
            || sec
                .headers_footers
                .even_header
                .as_ref()
                .is_some_and(|s| blocks_have_text(&s.blocks))
            || sec
                .headers_footers
                .default_footer
                .as_ref()
                .is_some_and(|s| blocks_have_text(&s.blocks))
            || sec
                .headers_footers
                .first_footer
                .as_ref()
                .is_some_and(|s| blocks_have_text(&s.blocks))
            || sec
                .headers_footers
                .even_footer
                .as_ref()
                .is_some_and(|s| blocks_have_text(&s.blocks))
    }) || ir.footnotes.values().any(|f| blocks_have_text(f))
}

pub(crate) fn validate_font_availability(
    has_text: bool,
    loaded_count: usize,
    has_indexed: bool,
) -> Result<(), String> {
    if has_text && loaded_count == 0 && !has_indexed {
        return Err(
            "no_fonts_available: no usable fonts found to render document text; install open-source fonts (e.g. fonts-liberation) or pass --font-dir <PATH>".to_string(),
        );
    }
    Ok(())
}

fn render_word_ir_with_math_bank(
    ir: WordDocIR,
    opts: &CompileOptions,
    mut math_bank: math_fallback::MathFallbackBank<'_>,
    parse_s: f64,
) -> Result<RenderOutput, String> {
    let t1 = StageTimer::start();
    let _emb_guard = crate::metrics::EmbeddedFontMetricsGuard::enter_with_snapshot(
        &ir.embedded_fonts,
        &ir.doc_font_snapshot,
    );
    let mut pool = font_pool::FontPool::new(&ir.embedded_fonts);
    pool.set_font_table_fallbacks(&ir.font_table_fallbacks);
    let has_text = ir_has_visible_text(&ir);
    validate_font_availability(
        has_text,
        pool.loaded_count(),
        crate::metrics::has_any_indexed_fonts(),
    )?;
    let paginated = paginator::paginate_document(&ir, &mut pool, &mut math_bank);
    validate_font_availability(has_text, pool.loaded_count(), false)?;
    let pages = paginated.pages.len();
    let pdf = render_krilla::render_paginated_to_pdf(&ir, &paginated, &pool, &math_bank, opts)?;
    let layout_s = t1.elapsed_secs();

    Ok(RenderOutput {
        pdf,
        pages,
        warnings: ir.warnings,
        parse_s,
        layout_s,
    })
}
