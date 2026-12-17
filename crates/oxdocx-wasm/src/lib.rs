//! Browser WebAssembly entrypoint for OxDocx.
//! Converts `.docx` bytes directly into PDF bytes inside a Web Worker with
//! zero network uploads and zero proprietary fonts.

use std::cell::RefCell;

use js_sys::{Array, Uint8Array};
use oxdocx::{CommentsMode, CompileOptions, PdfStandardMode, RevisionsMode, SharedTypstEnv};
use wasm_bindgen::prelude::*;

thread_local! {
    static ENGINE: RefCell<Option<SharedTypstEnv>> = const { RefCell::new(None) };
    static PENDING_FONTS: RefCell<Vec<(String, Vec<u8>)>> = const { RefCell::new(Vec::new()) };
}

/// Registers an open-source `.ttf`/`.otf` font buffer before calling `init_engine()`.
#[wasm_bindgen]
pub fn register_font(filename: &str, bytes: &[u8]) {
    PENDING_FONTS.with(|cell| {
        cell.borrow_mut().push((filename.to_string(), bytes.to_vec()));
    });
}

/// Initializes the in-memory OxDocx engine from all registered font buffers.
/// Returns the number of indexed font faces.
#[wasm_bindgen]
pub fn init_engine() -> Result<usize, JsValue> {
    let fonts = PENDING_FONTS.with(|cell| std::mem::take(&mut *cell.borrow_mut()));
    let (env, face_count) = SharedTypstEnv::init_from_memory_fonts(fonts);
    ENGINE.with(|cell| {
        *cell.borrow_mut() = Some(env);
    });
    Ok(face_count)
}

/// Converts a `.docx` byte buffer into PDF bytes.
///
/// Arguments:
/// - `docx_bytes`: raw `.docx` archive bytes
/// - `revisions`: `"accept"` | `"reject"` | `"markup"` | `"markup-format"`
/// - `comments`: `"hide"` | `"inline"` | `"endnotes"` | `"margin"`
/// - `pdf_a`: `true` for PDF/A-2b archival output
/// - `eval_fields`: `true` to evaluate supported dynamic fields
///
/// Returns a JS array `[Uint8Array(pdf_bytes), number(pages)]`.
#[wasm_bindgen]
pub fn convert_docx_to_pdf(
    docx_bytes: &[u8],
    revisions: &str,
    comments: &str,
    pdf_a: bool,
    eval_fields: bool,
) -> Result<Array, JsValue> {
    let rev_mode = match revisions {
        "reject" => RevisionsMode::Reject,
        "markup" => RevisionsMode::Markup,
        "markup-format" => RevisionsMode::MarkupWithFormatting,
        _ => RevisionsMode::Accept,
    };
    let comm_mode = match comments {
        "inline" => CommentsMode::Inline,
        "endnotes" => CommentsMode::Endnotes,
        "margin" => CommentsMode::Margin,
        _ => CommentsMode::Hide,
    };
    let opts = CompileOptions {
        pdf_standard: if pdf_a {
            PdfStandardMode::PdfA2b
        } else {
            PdfStandardMode::Standard
        },
        revisions: rev_mode,
        comments: comm_mode,
        eval_fields,
    };

    let compiled = oxdocx::DocxToTypstCompiler::from_docx_bytes(docx_bytes)
        .and_then(|c| c.compile_with_options(&opts))
        .map_err(|e| JsValue::from_str(&e))?;

    let (pdf, pages) = ENGINE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let env = borrow.get_or_insert_with(|| SharedTypstEnv::init_from_memory_fonts(Vec::new()).0);
        env.compile_to_pdf_for_docx_bytes(
            docx_bytes,
            compiled.typst_source,
            compiled.virtual_files,
            &compiled.embedded_fonts,
            compiled.compat_mode,
            compiled.hyph_zone_pt,
            opts.is_pdf_a(),
        )
    })
    .map_err(|e| JsValue::from_str(&e))?;

    let result = Array::new();
    result.push(&Uint8Array::from(pdf.as_slice()));
    result.push(&JsValue::from_f64(pages as f64));
    Ok(result)
}

/// Returns OxDocx engine version string.
#[wasm_bindgen]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}
