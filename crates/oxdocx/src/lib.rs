//! OxDocx library API: pure Rust headless DOCX (OOXML) to PDF & PDF/A-2b direct layout engine.
//!
//! Designed for embedding into CLI tools, batch servers, containers, desktop hosts, and WebAssembly
//! with zero Microsoft Office, zero LibreOffice, and zero GUI dependencies.
#![allow(dead_code, unused_imports)]

mod bidi;
#[cfg(feature = "bundled-fonts")]
mod bundled_fonts;
mod charts;
mod embedded_fonts;
mod fields;
mod metrics;
mod numbering;
mod revisions;
mod smartart;
mod strict_ooxml;
mod styles;
mod wmf;
pub(crate) mod wordart;
pub mod word_layout;
mod xml_util;

use std::path::PathBuf;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct StageTimer(std::time::Instant);

#[cfg(not(target_arch = "wasm32"))]
impl StageTimer {
    pub(crate) fn start() -> Self {
        Self(std::time::Instant::now())
    }
    pub(crate) fn elapsed_secs(&self) -> f64 {
        self.0.elapsed().as_secs_f64()
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) struct StageTimer;

#[cfg(target_arch = "wasm32")]
impl StageTimer {
    pub(crate) fn start() -> Self {
        Self
    }
    pub(crate) fn elapsed_secs(&self) -> f64 {
        0.0
    }
}

pub use embedded_fonts::{
    EmbeddedFont, deobfuscate_odttf, extract_embedded_fonts, parse_font_key_guid,
};
pub use metrics::{
    configure_fonts, configure_memory_fonts, font_supports_cyrillic, has_exact_font,
    is_open_math_fallback, math_open_font_scale, normalize_font_name,
};
pub use revisions::{CommentsMode, RevisionsMode};
pub use word_layout::{DirectLayoutEngine, WordDocIR};

/// Primary public alias for the reusable OxDocx v2 direct layout engine.
pub type OxDocxEngine = DirectLayoutEngine;

/// Font environment options for [`OxDocxEngine`] / [`DirectLayoutEngine`].
#[derive(Debug, Clone, Default)]
pub struct EnvOptions {
    pub font_dirs: Vec<PathBuf>,
    pub pure_rust: bool,
    pub gdi_mode: Option<String>,
}

/// Output PDF standard mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PdfStandardMode {
    /// Standard PDF 1.7.
    #[default]
    Standard,
    /// Archival PDF/A-2b (ISO 19005-2).
    PdfA2b,
}

/// Per-document rendering options.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompileOptions {
    pub pdf_standard: PdfStandardMode,
    pub revisions: RevisionsMode,
    pub comments: CommentsMode,
    /// Refresh supported dynamic fields even when a cached result exists.
    pub eval_fields: bool,
}

impl CompileOptions {
    pub fn pdf_a2b() -> Self {
        Self {
            pdf_standard: PdfStandardMode::PdfA2b,
            ..Self::default()
        }
    }

    pub fn is_pdf_a(&self) -> bool {
        matches!(self.pdf_standard, PdfStandardMode::PdfA2b)
    }
}

/// Rendered PDF result and stage timings.
#[derive(Debug)]
pub struct RenderOutput {
    pub pdf: Vec<u8>,
    pub pages: usize,
    pub warnings: Vec<String>,
    pub parse_s: f64,
    pub layout_s: f64,
}

#[cfg(test)]
mod lib_tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn make_minimal_docx(body_xml: &str) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default();
            z.start_file("word/document.xml", opts).unwrap();
            let doc_xml = format!(
                r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:body>{body_xml}<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1134" w:right="850" w:bottom="1134" w:left="1701"/></w:sectPr></w:body>
</w:document>"#
            );
            z.write_all(doc_xml.as_bytes()).unwrap();
            z.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn compile_options_pdf_a2b_flag_behaves_correctly() {
        assert!(!CompileOptions::default().is_pdf_a());
        assert!(CompileOptions::pdf_a2b().is_pdf_a());
        assert_eq!(CompileOptions::pdf_a2b().pdf_standard, PdfStandardMode::PdfA2b);
    }

    #[test]
    fn lib_api_compiles_docx_bytes_to_pdf_and_pdf_a2b() {
        let docx = make_minimal_docx(
            r#"<w:p><w:pPr><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>Report Title</w:t></w:r></w:p>
               <w:p><w:r><w:t>Direct Rust layout check with equation </w:t></w:r><m:oMath><m:r><m:t>x+y=z</m:t></m:r></m:oMath></w:p>"#,
        );
        let engine = OxDocxEngine::new(EnvOptions::default());

        let std_out = engine
            .compile_docx_bytes_to_pdf(&docx, &CompileOptions::default())
            .expect("Standard PDF export must succeed");
        assert_eq!(std_out.pages, 1);
        assert!(std_out.pdf.starts_with(b"%PDF-1."));

        let pdfa_out = engine
            .compile_docx_bytes_to_pdf(&docx, &CompileOptions::pdf_a2b())
            .expect("PDF/A-2b export must succeed");
        assert_eq!(pdfa_out.pages, 1);
        assert!(pdfa_out.pdf.starts_with(b"%PDF-1."));
        let pdfa_lossy = String::from_utf8_lossy(&pdfa_out.pdf);
        assert!(
            pdfa_lossy.contains("pdfaid:part") && pdfa_lossy.contains("pdfaid:conformance"),
            "PDF/A-2b output must embed PDF/A XMP identification metadata"
        );
    }

    #[test]
    fn compile_docx_bytes_embeds_core_xml_metadata_and_pdf_a2b_xmp() {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut z = zip::ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default();
            z.start_file("word/document.xml", opts).unwrap();
            z.write_all(
                br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>In-memory DOCX metadata verification.</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1134" w:right="850" w:bottom="1134" w:left="1701"/></w:sectPr>
  </w:body>
</w:document>"#,
            )
            .unwrap();
            z.start_file("docProps/core.xml", opts).unwrap();
            z.write_all(
                br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
  xmlns:dc="http://purl.org/dc/elements/1.1/"
  xmlns:dcterms="http://purl.org/dc/terms/"
  xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dc:title>In-Memory Spec 2026</dc:title>
  <dc:subject>Metadata Pipeline</dc:subject>
  <dc:creator>Ivan Sokolov</dc:creator>
  <cp:keywords>oxdocx, pdfa, metadata</cp:keywords>
  <dcterms:created xsi:type="dcterms:W3CDTF">2025-02-01T10:00:00Z</dcterms:created>
  <dcterms:modified xsi:type="dcterms:W3CDTF">2025-08-20T12:45:30Z</dcterms:modified>
</cp:coreProperties>"#,
            )
            .unwrap();
            z.finish().unwrap();
        }
        let docx = buf.into_inner();
        let engine = OxDocxEngine::new(EnvOptions::default());

        for opts in [CompileOptions::default(), CompileOptions::pdf_a2b()] {
            let out = engine
                .compile_docx_bytes_to_pdf(&docx, &opts)
                .expect("compile_docx_bytes_to_pdf must succeed");
            assert_eq!(out.pages, 1);
            let lossy = String::from_utf8_lossy(&out.pdf);
            assert!(lossy.contains("In-Memory Spec 2026"), "missing Title");
            assert!(lossy.contains("Ivan Sokolov"), "missing Author");
            assert!(lossy.contains("Metadata Pipeline"), "missing Subject");
            assert!(lossy.contains("oxdocx, pdfa, metadata"), "missing Keywords");
            assert!(
                lossy.contains(&format!("OxDocx {}", env!("CARGO_PKG_VERSION"))),
                "missing OxDocx Creator metadata"
            );
            if opts.is_pdf_a() {
                assert!(
                    lossy.contains("pdfaid:part") && lossy.contains("pdfaid:conformance"),
                    "PDF/A-2b XMP identification missing"
                );
            }
        }
    }
}
