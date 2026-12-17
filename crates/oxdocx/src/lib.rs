//! OxDocx library API: native headless DOCX (OOXML) -> Typst / `PagedDocument` / PDF engine.
//!
//! Designed for embedding into CLI tools, batch servers, desktop hosts, and WebAssembly with zero GUI dependencies.
mod bidi;
mod charts;
mod clean_typ;
mod compiler;
mod embedded_fonts;
mod fields;
mod metrics;
mod numbering;
mod omml;
pub(crate) mod pdf_outline;
mod revisions;
mod smartart;
mod strict_ooxml;
mod styles;
mod tables;
mod wmf;
mod world;
mod xml_util;

use std::collections::HashMap;
use std::path::Path;

#[cfg(not(target_arch = "wasm32"))]
struct StageTimer(std::time::Instant);

#[cfg(not(target_arch = "wasm32"))]
impl StageTimer {
    fn start() -> Self {
        Self(std::time::Instant::now())
    }
    fn elapsed_secs(&self) -> f64 {
        self.0.elapsed().as_secs_f64()
    }
}

#[cfg(target_arch = "wasm32")]
struct StageTimer;

#[cfg(target_arch = "wasm32")]
impl StageTimer {
    fn start() -> Self {
        Self
    }
    fn elapsed_secs(&self) -> f64 {
        0.0
    }
}

pub use clean_typ::escape_clean_markup;
pub use compiler::{CompiledDocx, DocxToTypstCompiler};
pub use embedded_fonts::{
    deobfuscate_odttf, extract_embedded_fonts, parse_font_key_guid, EmbeddedFont,
};
pub use metrics::{
    configure_fonts, font_supports_cyrillic, has_exact_font, is_open_math_fallback,
    math_open_font_scale, normalize_font_name,
};
pub use revisions::{CommentsMode, RevisionsMode};
pub use typst_layout::PagedDocument;
pub use world::{EnvOptions, SharedTypstEnv};

/// Выбранный стандарт экспорта PDF.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PdfStandardMode {
    /// Обычный PDF 1.7.
    #[default]
    Standard,
    /// Архивный PDF/A-2b (ISO 19005-2).
    PdfA2b,
}

/// Опции компиляции одного документа.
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

/// Результат компиляции DOCX -> PDF.
#[derive(Debug)]
pub struct RenderOutput {
    pub pdf: Vec<u8>,
    pub pages: usize,
    pub warnings: Vec<String>,
    pub parse_s: f64,
    pub typst_s: f64,
}

/// Компилирует `.docx` с диска в точное промежуточное представление Typst + медиа-ресурсы + `.odttf`.
pub fn compile_docx_to_typst(docx_path: &Path) -> Result<CompiledDocx, String> {
    compile_docx_to_typst_with_options(docx_path, &CompileOptions::default())
}

/// Compiles a DOCX on disk with the requested conversion modes.
pub fn compile_docx_to_typst_with_options(
    docx_path: &Path,
    opts: &CompileOptions,
) -> Result<CompiledDocx, String> {
    DocxToTypstCompiler::from_docx_path(docx_path)?.compile_with_options(opts)
}

/// Компилирует `.docx` из памяти в точное промежуточное представление Typst + медиа-ресурсы + `.odttf`.
pub fn compile_docx_bytes_to_typst(bytes: &[u8]) -> Result<CompiledDocx, String> {
    DocxToTypstCompiler::from_docx_bytes(bytes)?.compile()
}

/// Компилирует `.docx` с диска в чистый редактируемый Typst (`--emit-typ-clean`) + медиа-ресурсы.
pub fn compile_docx_to_clean_typst(docx_path: &Path) -> Result<CompiledDocx, String> {
    compile_docx_to_clean_typst_with_options(docx_path, &CompileOptions::default())
}

/// Compiles a DOCX into editable Typst with the requested conversion modes.
pub fn compile_docx_to_clean_typst_with_options(
    docx_path: &Path,
    opts: &CompileOptions,
) -> Result<CompiledDocx, String> {
    DocxToTypstCompiler::from_docx_path(docx_path)?.compile_clean_with_options(opts)
}

/// Компилирует `.docx` из памяти в чистый редактируемый Typst (`--emit-typ-clean`) + медиа-ресурсы.
pub fn compile_docx_bytes_to_clean_typst(bytes: &[u8]) -> Result<CompiledDocx, String> {
    DocxToTypstCompiler::from_docx_bytes(bytes)?.compile_clean()
}

/// Записывает `.typ`-файл и извлекает все связанные медиа-ресурсы (`compiled.virtual_files`, напр. `media/*`)
/// в родительский каталог рядом с `typ_path`, чтобы `typst compile <typ_path>` работал напрямую.
/// Возвращает количество записанных медиа-файлов.
pub fn write_typst_bundle(typ_path: &Path, compiled: &CompiledDocx) -> Result<usize, String> {
    let base_dir = typ_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(base_dir).map_err(|e| format!("create_typ_dir_failed:{e}"))?;
    std::fs::write(typ_path, &compiled.typst_source)
        .map_err(|e| format!("write_typ_failed:{e}"))?;

    let mut written_media = 0usize;
    for (rel, data) in &compiled.virtual_files {
        let rel_clean = rel.trim_start_matches('/').replace('\\', "/");
        if rel_clean.contains("..") {
            continue;
        }
        let target = base_dir.join(&rel_clean);
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("create_media_dir_failed:{e}"))?;
            }
        }
        std::fs::write(&target, data).map_err(|e| format!("write_media_failed:{e}"))?;
        written_media += 1;
    }
    Ok(written_media)
}

/// Reusable OxDocx engine with a warmed `FontStore`.
pub struct DirectCoreEngine {
    env: SharedTypstEnv,
}

/// Primary public alias for the reusable OxDocx rendering engine.
pub type OxDocxEngine = DirectCoreEngine;

impl DirectCoreEngine {
    pub fn new(opts: EnvOptions) -> Self {
        Self {
            env: SharedTypstEnv::init_with_options(opts),
        }
    }

    pub fn env(&self) -> &SharedTypstEnv {
        &self.env
    }

    /// Освобождает кэш мемоизации `comemo` между документами.
    pub fn evict_cache(max_age: usize) {
        SharedTypstEnv::evict_cache(max_age);
    }

    /// Compiles a `.docx` file on disk directly into a `PagedDocument` (for page renderers and embedded viewers).
    pub fn compile_docx_to_document(
        &self,
        docx_path: &Path,
    ) -> Result<(PagedDocument, Vec<String>), String> {
        let compiled = compile_docx_to_typst(docx_path)?;
        let warnings = compiled.warnings;
        let mut doc = self.env.compile_to_document(
            compiled.typst_source,
            compiled.virtual_files,
            &compiled.embedded_fonts,
            compiled.compat_mode,
            compiled.hyph_zone_pt,
        )?;
        SharedTypstEnv::apply_docx_core_metadata_from_path(&mut doc, docx_path);
        Ok((doc, warnings))
    }

    /// Компилирует `.docx` из памяти напрямую в `PagedDocument`.
    pub fn compile_docx_bytes_to_document(
        &self,
        bytes: &[u8],
    ) -> Result<(PagedDocument, Vec<String>), String> {
        let compiled = compile_docx_bytes_to_typst(bytes)?;
        let warnings = compiled.warnings;
        let mut doc = self.env.compile_to_document(
            compiled.typst_source,
            compiled.virtual_files,
            &compiled.embedded_fonts,
            compiled.compat_mode,
            compiled.hyph_zone_pt,
        )?;
        SharedTypstEnv::apply_docx_core_metadata_from_bytes(&mut doc, bytes);
        Ok((doc, warnings))
    }

    /// Экспортирует уже скомпилированный `PagedDocument` в PDF (обычный или PDF/A-2b).
    pub fn export_document_to_pdf(
        doc: &PagedDocument,
        opts: &CompileOptions,
    ) -> Result<Vec<u8>, String> {
        SharedTypstEnv::export_pdf(doc, opts.is_pdf_a())
    }

    /// Полный цикл: `.docx` с диска -> PDF (обычный или PDF/A-2b).
    pub fn compile_docx_to_pdf(
        &self,
        docx_path: &Path,
        opts: &CompileOptions,
    ) -> Result<RenderOutput, String> {
        let t0 = StageTimer::start();
        let compiled = compile_docx_to_typst_with_options(docx_path, opts)?;
        let parse_s = t0.elapsed_secs();
        let warnings = compiled.warnings;
        let t1 = StageTimer::start();
        let (pdf, pages) = self.env.compile_to_pdf_for_docx(
            docx_path,
            compiled.typst_source,
            compiled.virtual_files,
            &compiled.embedded_fonts,
            compiled.compat_mode,
            compiled.hyph_zone_pt,
            opts.is_pdf_a(),
        )?;
        let typst_s = t1.elapsed_secs();
        Ok(RenderOutput {
            pdf,
            pages,
            warnings,
            parse_s,
            typst_s,
        })
    }

    /// Полный цикл: `.docx` из памяти -> PDF (обычный или PDF/A-2b).
    pub fn compile_docx_bytes_to_pdf(
        &self,
        bytes: &[u8],
        opts: &CompileOptions,
    ) -> Result<RenderOutput, String> {
        let t0 = StageTimer::start();
        let compiled = DocxToTypstCompiler::from_docx_bytes(bytes)?.compile_with_options(opts)?;
        let parse_s = t0.elapsed_secs();
        let warnings = compiled.warnings;
        let t1 = StageTimer::start();
        let (pdf, pages) = self.env.compile_to_pdf_for_docx_bytes(
            bytes,
            compiled.typst_source,
            compiled.virtual_files,
            &compiled.embedded_fonts,
            compiled.compat_mode,
            compiled.hyph_zone_pt,
            opts.is_pdf_a(),
        )?;
        let typst_s = t1.elapsed_secs();
        Ok(RenderOutput {
            pdf,
            pages,
            warnings,
            parse_s,
            typst_s,
        })
    }

    /// Рендерит заранее распарсенный `CompiledDocx` в PDF (удобно для пакетного конвейера).
    pub fn render_compiled_to_pdf(
        &self,
        compiled: CompiledDocx,
        opts: &CompileOptions,
        parse_s: f64,
    ) -> Result<RenderOutput, String> {
        let warnings = compiled.warnings;
        let t1 = StageTimer::start();
        let (pdf, pages) = self.env.compile_to_pdf_full(
            compiled.typst_source,
            compiled.virtual_files,
            &compiled.embedded_fonts,
            compiled.compat_mode,
            compiled.hyph_zone_pt,
            opts.is_pdf_a(),
        )?;
        let typst_s = t1.elapsed_secs();
        Ok(RenderOutput {
            pdf,
            pages,
            warnings,
            parse_s,
            typst_s,
        })
    }

    /// Компилирует сохранённый на диске `.typ`-файл (вместе с соседним каталогом `media/`) обратно в PDF.
    /// Полезно для проверки автономной компилируемости бандлов `--emit-typ` и `--emit-typ-clean`.
    pub fn compile_typst_file_to_pdf(
        &self,
        typ_path: &Path,
        opts: &CompileOptions,
    ) -> Result<(Vec<u8>, usize), String> {
        let source = std::fs::read_to_string(typ_path)
            .map_err(|e| format!("read_typ_failed:{e}"))?;
        let base_dir = typ_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let mut virtual_files = HashMap::new();
        let media_dir = base_dir.join("media");
        if media_dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&media_dir) {
                for ent in entries.flatten() {
                    let p = ent.path();
                    if p.is_file() {
                        if let (Some(fname), Ok(bytes)) =
                            (p.file_name().and_then(|s| s.to_str()), std::fs::read(&p))
                        {
                            virtual_files.insert(format!("media/{fname}"), bytes);
                        }
                    }
                }
            }
        }
        self.env.compile_to_pdf_full(
            source,
            virtual_files,
            &[],
            15,
            17.85,
            opts.is_pdf_a(),
        )
    }
}

#[cfg(test)]
mod lib_tests {
    use super::*;
    use std::io::Write;
    use typst::model::Document;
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
    fn lib_api_compiles_docx_bytes_to_document_pdf_and_pdf_a2b() {
        let docx = make_minimal_docx(
            r#"<w:p><w:pPr><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>Заголовок отчета</w:t></w:r></w:p>
               <w:p><w:r><w:t>Абзац с текстом и проверкой PDF/A-2b.</w:t></w:r></w:p>"#,
        );
        let engine = DirectCoreEngine::new(EnvOptions::default());

        let (doc, _warns) = engine
            .compile_docx_bytes_to_document(&docx)
            .expect("PagedDocument compilation must succeed");
        assert_eq!(doc.pages().len(), 1);

        let std_pdf = DirectCoreEngine::export_document_to_pdf(&doc, &CompileOptions::default())
            .expect("Standard PDF export must succeed");
        assert!(std_pdf.starts_with(b"%PDF-1."));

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
    fn lib_api_clean_typst_compiles_back_to_valid_pdf() {
        let docx = make_minimal_docx(
            r#"<w:p><w:pPr><w:outlineLvl w:val="0"/></w:pPr><w:r><w:t>Раздел 1</w:t></w:r></w:p>
               <w:p><w:r><w:t>Проверка формулы </w:t></w:r><m:oMath><m:r><m:t>x+y=z</m:t></m:r></m:oMath></w:p>
               <w:tbl><w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
                 <w:tr><w:tc><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc></w:tr>
               </w:tbl>"#,
        );
        let clean = compile_docx_bytes_to_clean_typst(&docx).expect("clean typst ok");
        assert!(clean.typst_source.contains("= Раздел 1"));
        assert!(clean.typst_source.contains("#table("));
        assert!(!clean.typst_source.contains("#metadata("));

        let engine = DirectCoreEngine::new(EnvOptions::default());
        let (pdf, pages) = engine
            .env()
            .compile_to_pdf_full(
                clean.typst_source,
                clean.virtual_files,
                &[],
                15,
                17.85,
                false,
            )
            .expect("clean typst must compile directly in Typst");
        assert!(pdf.starts_with(b"%PDF-1.") && pages == 1);
    }

    #[test]
    fn write_typst_bundle_extracts_media_and_compiles_back_to_pdf() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "directcore_bundle_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let typ_path = tmp_dir.join("out.typ");

        // Минимальный валидный 1x1 PNG
        let png_1x1: Vec<u8> = vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let mut vfiles = HashMap::new();
        vfiles.insert("media/img_1.png".to_string(), png_1x1);
        vfiles.insert("../escape.png".to_string(), vec![1, 2, 3]);
        let compiled = CompiledDocx {
            typst_source: "= Бандл\n#image(\"media/img_1.png\", width: 20pt)\n".to_string(),
            virtual_files: vfiles,
            embedded_fonts: Vec::new(),
            compat_mode: 15,
            hyph_zone_pt: 17.85,
            warnings: Vec::new(),
        };

        let n = write_typst_bundle(&typ_path, &compiled).expect("bundle write ok");
        assert_eq!(n, 1, "path traversal entry must be skipped");
        assert!(tmp_dir.join("media").join("img_1.png").is_file());
        assert!(!tmp_dir.join("..").join("escape.png").exists());

        let engine = DirectCoreEngine::new(EnvOptions::default());
        let (pdf, pages) = engine
            .compile_typst_file_to_pdf(&typ_path, &CompileOptions::default())
            .expect("emitted bundle must compile back to PDF");
        assert!(pdf.starts_with(b"%PDF-1.") && pages == 1);

        let _ = std::fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn compile_options_pdf_a2b_flag_behaves_correctly() {
        assert!(!CompileOptions::default().is_pdf_a());
        assert!(CompileOptions::pdf_a2b().is_pdf_a());
        assert_eq!(CompileOptions::pdf_a2b().pdf_standard, PdfStandardMode::PdfA2b);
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
        let engine = DirectCoreEngine::new(EnvOptions::default());

        let (doc, _) = engine
            .compile_docx_bytes_to_document(&docx)
            .expect("compile_docx_bytes_to_document must succeed");
        assert_eq!(doc.info().title.as_deref(), Some("In-Memory Spec 2026"));
        assert_eq!(doc.info().description.as_deref(), Some("Metadata Pipeline"));
        assert_eq!(
            doc.info().author.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
            vec!["Ivan Sokolov"]
        );
        assert_eq!(
            doc.info().keywords.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
            vec!["oxdocx", "pdfa", "metadata"]
        );

        for opts in [CompileOptions::default(), CompileOptions::pdf_a2b()] {
            let out = engine
                .compile_docx_bytes_to_pdf(&docx, &opts)
                .expect("compile_docx_bytes_to_pdf must succeed");
            assert_eq!(out.pages, 1);
            let lossy = String::from_utf8_lossy(&out.pdf);
            assert!(lossy.contains("In-Memory Spec 2026"), "missing Title (pdf_a={})", opts.is_pdf_a());
            assert!(lossy.contains("Ivan Sokolov"), "missing Author (pdf_a={})", opts.is_pdf_a());
            assert!(lossy.contains("Metadata Pipeline"), "missing Subject (pdf_a={})", opts.is_pdf_a());
            assert!(lossy.contains("oxdocx, pdfa, metadata"), "missing Keywords (pdf_a={})", opts.is_pdf_a());
            assert!(
                lossy.contains("D:20250820124530Z") || lossy.contains("2025-08-20T12:45:30Z"),
                "missing core.xml timestamp (pdf_a={})",
                opts.is_pdf_a()
            );
            assert!(
                lossy.contains(&format!("OxDocx {}", env!("CARGO_PKG_VERSION"))),
                "missing OxDocx Creator metadata (pdf_a={})",
                opts.is_pdf_a()
            );
            if opts.is_pdf_a() {
                assert!(
                    lossy.contains("pdfaid:part") && lossy.contains("pdfaid:conformance"),
                    "PDF/A-2b XMP identification missing"
                );
                assert!(
                    !lossy.contains("Typst 0.15"),
                    "default Typst creator string leaked into PDF/A-2b XMP"
                );
            }
        }
    }
}
