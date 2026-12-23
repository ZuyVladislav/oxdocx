//! Unit tests for the native OxDocx v2 pipeline (`WordDocIR` + `rustybuzz` + Word Paginator + `krilla`).

use std::io::Write;
use zip::write::SimpleFileOptions;

use crate::{CompileOptions, DirectLayoutEngine, EnvOptions};

use super::extract::extract_docx_bytes_to_ir;
use super::font_pool::FontPool;
use super::ir::*;
use super::math_fallback::MathFallbackBank;
use super::paginator::{DrawCmd, paginate_document};
use super::{ir_contains_math, render_word_ir_to_pdf};

fn build_test_docx_raw(parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default();
        for &(name, data) in parts {
            zip.start_file(name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }
    cursor.into_inner()
}

fn build_test_docx(parts: &[(&str, &str)]) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default();
        for &(name, xml) in parts {
            zip.start_file(name, opts).unwrap();
            zip.write_all(xml.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }
    cursor.into_inner()
}

fn minimal_docx(body_inner: &str) -> Vec<u8> {
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:body>
    {body_inner}
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1134" w:right="850" w:bottom="1134" w:left="1701" w:header="708" w:footer="708"/>
    </w:sectPr>
  </w:body>
</w:document>"#
    );
    build_test_docx(&[("word/document.xml", &doc_xml)])
}

#[test]
fn direct_ir_extracts_sections_paragraphs_tables_and_skips_typst_when_no_math() {
    let docx = minimal_docx(
        r#"<w:p><w:pPr><w:outlineLvl w:val="0"/><w:jc w:val="center"/></w:pPr>
             <w:r><w:rPr><w:b/><w:sz w:val="32"/></w:rPr><w:t>Глава 1. Прямой конвейер</w:t></w:r>
           </w:p>
           <w:p><w:pPr><w:ind w:firstLine="709"/><w:jc w:val="both"/><w:spacing w:line="360" w:lineRule="auto"/></w:pPr>
             <w:r><w:t>Проверка нативного шейпинга кириллицы и латиницы через rustybuzz без генерации промежуточного файла Typst.</w:t></w:r>
           </w:p>
           <w:tbl>
             <w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="5000"/></w:tblGrid>
             <w:tr><w:trPr><w:tblHeader/></w:trPr>
               <w:tc><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Модуль</w:t></w:r></w:p></w:tc>
               <w:tc><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Назначение</w:t></w:r></w:p></w:tc>
             </w:tr>
             <w:tr>
               <w:tc><w:p><w:r><w:t>WordDocIR</w:t></w:r></w:p></w:tc>
               <w:tc><w:p><w:r><w:t>Строго типизированное представление OOXML</w:t></w:r></w:p></w:tc>
             </w:tr>
           </w:tbl>"#,
    );

    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).expect("extract IR ok");
    assert!(!ir_contains_math(&ir), "document without OMML must not flag math fallback");
    assert_eq!(ir.sections.len(), 1);
    assert_eq!(ir.sections[0].blocks.len(), 3);

    match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => {
            assert_eq!(p.align, ParaAlign::Center);
            assert_eq!(p.outline_level, Some(1));
        }
        _ => panic!("expected heading paragraph"),
    }
    match &ir.sections[0].blocks[2] {
        BlockIR::Table(t) => {
            assert_eq!(t.col_widths_pt, vec![200.0, 250.0]);
            assert_eq!(t.rows.len(), 2);
            assert!(t.rows[0].is_header);
        }
        _ => panic!("expected table block"),
    }

    // Render directly via native pipeline to prove 100% zero Typst execution.
    let out = render_word_ir_to_pdf(ir, &CompileOptions::default(), 0.0)
        .expect("direct PDF render without Typst env must succeed");
    assert_eq!(out.pages, 1);
    assert!(out.pdf.starts_with(b"%PDF-1."));
    let lossy = String::from_utf8_lossy(&out.pdf);
    assert!(lossy.contains("/Outlines"), "heading outlineLvl must emit PDF /Outlines");
}

#[test]
fn direct_paginator_repeats_table_headers_and_evaluates_live_page_fields() {
    let mut rows_xml = String::from(
        r#"<w:tr><w:trPr><w:tblHeader/><w:trHeight w:val="480"/></w:trPr>
             <w:tc><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Колонка А</w:t></w:r></w:p></w:tc>
             <w:tc><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Колонка Б</w:t></w:r></w:p></w:tc>
           </w:tr>"#,
    );
    for idx in 1..=45 {
        rows_xml.push_str(&format!(
            r#"<w:tr><w:trPr><w:trHeight w:val="440"/></w:trPr>
                 <w:tc><w:p><w:r><w:t>Строка {idx}</w:t></w:r></w:p></w:tc>
                 <w:tc><w:p><w:r><w:t>Значение показателя {idx}</w:t></w:r></w:p></w:tc>
               </w:tr>"#
        ));
    }

    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:tbl>
      <w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4500"/></w:tblGrid>
      {rows_xml}
    </w:tbl>
    <w:sectPr>
      <w:footerReference w:type="default" r:id="rIdFtr1"/>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1134" w:right="850" w:bottom="1134" w:left="1701" w:header="708" w:footer="708"/>
    </w:sectPr>
  </w:body>
</w:document>"#
    );
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdFtr1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer" Target="footer1.xml"/>
</Relationships>"#;
    let ftr_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:pPr><w:jc w:val="center"/></w:pPr>
    <w:r><w:t xml:space="preserve">Стр. </w:t></w:r>
    <w:fldSimple w:instr="PAGE"><w:r><w:t>1</w:t></w:r></w:fldSimple>
    <w:r><w:t xml:space="preserve"> из </w:t></w:r>
    <w:fldSimple w:instr="NUMPAGES"><w:r><w:t>1</w:t></w:r></w:fldSimple>
  </w:p>
</w:ftr>"#;

    let bytes = build_test_docx(&[
        ("word/document.xml", &doc_xml),
        ("word/_rels/document.xml.rels", rels_xml),
        ("word/footer1.xml", ftr_xml),
    ]);

    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).unwrap();
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paginated = paginate_document(&ir, &mut pool, &mut math_bank);

    assert!(paginated.pages.len() >= 2, "45 rows must span at least 2 pages");

    // Both page 1 and page 2 must carry the repeated `Колонка А` header row and live page numbers.
    for (p_idx, page) in paginated.pages.iter().enumerate() {
        let joined: String = page
            .ops
            .iter()
            .filter_map(|cmd| match cmd {
                super::paginator::DrawCmd::TextSegment { seg, .. } => Some(seg.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("|");
        assert!(
            joined.contains("Колонка") || joined.contains("А"),
            "page {} missing repeated tblHeader: {joined}",
            p_idx + 1
        );
        let expected_num = (p_idx + 1).to_string();
        assert!(
            joined.contains(&expected_num),
            "page {} missing live PAGE counter: {joined}",
            p_idx + 1
        );
    }
}

#[test]
fn direct_layout_supports_pdf_a2b_core_metadata_and_omml_vector_fallback() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:body>
    <w:p><w:r><w:t xml:space="preserve">Формула Эйнштейна: </w:t></w:r>
      <m:oMath><m:r><m:t>E=mc</m:t></m:r></m:oMath>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>
  </w:body>
</w:document>"#;
    let core_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
  xmlns:dc="http://purl.org/dc/elements/1.1/"
  xmlns:dcterms="http://purl.org/dc/terms/"
  xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <dc:title>OxDocx v2 Direct Spec</dc:title>
  <dc:creator>Vladislav Zyuzin</dc:creator>
  <dcterms:modified xsi:type="dcterms:W3CDTF">2026-12-17T12:00:00Z</dcterms:modified>
</cp:coreProperties>"#;

    let docx = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("docProps/core.xml", core_xml),
    ]);

    let d_engine = DirectLayoutEngine::new(EnvOptions::default());
    let out = d_engine
        .compile_docx_bytes_to_pdf(&docx, &CompileOptions::pdf_a2b())
        .expect("direct PDF/A-2b with native OMML must succeed");

    assert!(
        !d_engine.typst_fallback_initialized(),
        "native OMML path must keep SharedTypstEnv completely cold"
    );
    assert_eq!(out.pages, 1);
    assert!(out.pdf.starts_with(b"%PDF-1."));
    let lossy = String::from_utf8_lossy(&out.pdf);
    assert!(lossy.contains("pdfaid:part") && lossy.contains("pdfaid:conformance"));
    assert!(lossy.contains("OxDocx v2 Direct Spec"));
    assert!(lossy.contains("Vladislav Zyuzin"));
}

#[test]
fn direct_paginator_respects_keep_next_and_widow_control() {
    // Printable height = 841.9 - 2 * 56.7 = 728.5 pt.
    // 35 exact-20pt paragraphs consume 700.0 pt, leaving 28.5 pt at the bottom of page 1:
    // enough for a 20pt heading alone, NOT enough for the heading + 2 lines (40pt) of the following paragraph.
    let make_doc = |with_keep_next: bool| -> Vec<u8> {
        let mut body = String::new();
        for i in 1..=35 {
            body.push_str(&format!(
                r#"<w:p><w:pPr><w:spacing w:after="0" w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>Строка заполнения {i}</w:t></w:r></w:p>"#
            ));
        }
        let kn_tag = if with_keep_next { "<w:keepNext/>" } else { "" };
        body.push_str(&format!(
            r#"<w:p><w:pPr>{kn_tag}<w:outlineLvl w:val="1"/><w:spacing w:after="0" w:line="400" w:lineRule="exact"/></w:pPr>
                 <w:r><w:rPr><w:b/></w:rPr><w:t>Связанный заголовок</w:t></w:r>
               </w:p>
               <w:p><w:pPr><w:widowControl/><w:spacing w:after="0" w:line="400" w:lineRule="exact"/></w:pPr>
                 <w:r><w:t>Первая строка абзаца.<w:br/>Вторая строка абзаца.<w:br/>Третья строка абзаца.</w:t></w:r>
               </w:p>"#
        ));
        minimal_docx(&body)
    };

    // Without `keepNext`: heading fits in the remaining 28.5 pt on page 1 (`page_index == 0`).
    let ir_no_kn = extract_docx_bytes_to_ir(&make_doc(false), &CompileOptions::default()).unwrap();
    let mut pool1 = FontPool::new(&ir_no_kn.embedded_fonts);
    let mut mb1 = MathFallbackBank::new_native(ir_no_kn.settings.compatibility_mode);
    let pag_no_kn = paginate_document(&ir_no_kn, &mut pool1, &mut mb1);
    assert_eq!(pag_no_kn.pages.len(), 2);
    assert_eq!(pag_no_kn.outlines[0].page_index, 0);

    // With `keepNext`: heading moves to page 2 (`page_index == 1`) together with the following paragraph.
    let ir_kn = extract_docx_bytes_to_ir(&make_doc(true), &CompileOptions::default()).unwrap();
    let mut pool2 = FontPool::new(&ir_kn.embedded_fonts);
    let mut mb2 = MathFallbackBank::new_native(ir_kn.settings.compatibility_mode);
    let pag_kn = paginate_document(&ir_kn, &mut pool2, &mut mb2);
    assert_eq!(pag_kn.pages.len(), 2);
    assert_eq!(
        pag_kn.outlines[0].page_index, 1,
        "keepNext heading near bottom of page 1 must move to page 2 with its following paragraph"
    );
}

#[test]
fn direct_paginator_places_footnotes_and_positional_tabs() {
    let mut body = String::from(
        r#"<w:p>
             <w:r><w:t>Раздел 1</w:t></w:r>
             <w:r><w:ptab w:alignment="right" w:relativeTo="margin" w:leader="dot"/></w:r>
             <w:r><w:t>14</w:t></w:r>
           </w:p>"#,
    );
    // Add 34 exact-20pt lines (680pt + ~15pt first line = ~695pt of 728.5pt printable height).
    for i in 1..=34 {
        body.push_str(&format!(
            r#"<w:p><w:pPr><w:spacing w:after="0" w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>Текст страницы {i}</w:t></w:r></w:p>"#
        ));
    }
    // Line 35 carries a footnote reference whose 2-line footnote body (~40pt + 12pt separator)
    // does not fit in the remaining ~13pt on page 1, pushing both the reference line and footnote to page 2.
    body.push_str(
        r#"<w:p><w:pPr><w:spacing w:after="0" w:line="400" w:lineRule="exact"/></w:pPr>
             <w:r><w:t>Тезис со сноской</w:t></w:r>
             <w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:footnoteReference w:id="1"/></w:r>
           </w:p>"#,
    );

    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    {body}
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1134" w:right="850" w:bottom="1134" w:left="1701" w:header="708" w:footer="708"/>
    </w:sectPr>
  </w:body>
</w:document>"#
    );
    let fn_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:id="1">
    <w:p><w:pPr><w:spacing w:after="0" w:line="360" w:lineRule="exact"/></w:pPr>
      <w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:footnoteRef/></w:r>
      <w:r><w:t xml:space="preserve"> Текст подстрочной сноски на второй странице.<w:br/>Вторая строка сноски.</w:t></w:r>
    </w:p>
  </w:footnote>
</w:footnotes>"#;

    let bytes = build_test_docx(&[
        ("word/document.xml", &doc_xml),
        ("word/footnotes.xml", fn_xml),
    ]);

    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).unwrap();
    assert!(ir.footnotes.contains_key(&1));
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paginated = paginate_document(&ir, &mut pool, &mut mb);

    assert_eq!(paginated.pages.len(), 2, "footnote reservation must push bottom line + footnote to page 2");

    // Verify `Раздел 1` and `14` stayed on the exact same baseline on page 1 via `<w:ptab>`
    // and `14` is aligned to the right margin (`x > 400 pt`).
    let mut y_left = None;
    let mut right_hit: Option<(f64, f64)> = None;
    for cmd in &paginated.pages[0].ops {
        if let super::paginator::DrawCmd::TextSegment { x, baseline_y, seg } = cmd {
            if seg.text.contains("Раздел") && y_left.is_none() {
                y_left = Some(*baseline_y);
            }
            if seg.text == "14" && right_hit.is_none() {
                right_hit = Some((*x, *baseline_y));
            }
        }
    }
    assert!(
        y_left.is_some()
            && right_hit.is_some()
            && (y_left.unwrap() - right_hit.unwrap().1).abs() < 0.01
            && right_hit.unwrap().0 > 400.0,
        "right positional tab must keep '14' right-aligned on the same baseline as 'Раздел 1': {:?} vs {:?}",
        y_left,
        right_hit
    );

    // Verify page 2 contains both the reference line and the rendered footnote text.
    let p2_text: String = paginated.pages[1]
        .ops
        .iter()
        .filter_map(|cmd| match cmd {
            super::paginator::DrawCmd::TextSegment { seg, .. } => Some(seg.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ");
    assert!(p2_text.contains("Тезис") && p2_text.contains("подстрочной"), "page 2 text: {p2_text}");
}

#[test]
fn direct_autofit_resolves_pct_auto_dxa_and_grid_span() {
    let body = r#"
      <w:tbl>
        <w:tblPr>
          <w:tblW w:w="0" w:type="auto"/>
          <w:tblLayout w:type="autofit"/>
          <w:tblBorders>
            <w:top w:val="single" w:sz="4" w:color="000000"/>
            <w:bottom w:val="single" w:sz="4" w:color="000000"/>
            <w:left w:val="single" w:sz="4" w:color="000000"/>
            <w:right w:val="single" w:sz="4" w:color="000000"/>
            <w:insideH w:val="single" w:sz="4" w:color="000000"/>
            <w:insideV w:val="single" w:sz="4" w:color="000000"/>
          </w:tblBorders>
        </w:tblPr>
        <w:tr>
          <w:tc><w:p><w:r><w:t>ID</w:t></w:r></w:p></w:tc>
          <w:tc><w:p><w:r><w:t>Подробное описание технологического процесса с несколькими словами для пропорционального распределения ширины</w:t></w:r></w:p></w:tc>
          <w:tc><w:p><w:r><w:t>UnbreakableLongIdentifierTokenValue</w:t></w:r></w:p></w:tc>
        </w:tr>
      </w:tbl>
      <w:p/>
      <w:tbl>
        <w:tblPr>
          <w:tblW w:w="5000" w:type="pct"/>
          <w:tblLayout w:type="autofit"/>
        </w:tblPr>
        <w:tr>
          <w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Объединенный заголовок на две колонки</w:t></w:r></w:p></w:tc>
        </w:tr>
        <w:tr>
          <w:tc><w:tcPr><w:tcW w:w="1500" w:type="pct"/></w:tcPr><w:p><w:r><w:t>Левая 30%</w:t></w:r></w:p></w:tc>
          <w:tc><w:tcPr><w:tcW w:w="3500" w:type="pct"/></w:tcPr><w:p><w:r><w:t>Правая 70%</w:t></w:r></w:p></w:tc>
        </w:tr>
      </w:tbl>
      <w:p/>
      <w:tbl>
        <w:tblPr>
          <w:tblW w:w="6000" w:type="dxa"/>
          <w:tblLayout w:type="autofit"/>
        </w:tblPr>
        <w:tr>
          <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Col A</w:t></w:r></w:p></w:tc>
          <w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Col B</w:t></w:r></w:p></w:tc>
        </w:tr>
      </w:tbl>
    "#;

    let docx = minimal_docx(body);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).unwrap();
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let avail_w = ir.sections[0].page_width_pt - ir.sections[0].margins.left_pt - ir.sections[0].margins.right_pt;

    // 1. Pure AutoFit (`tblW=auto`)
    let BlockIR::Table(ref t_auto) = ir.sections[0].blocks[0] else {
        panic!("expected auto table");
    };
    let g_auto = super::table_layout::resolve_table_grid(t_auto, avail_w, false, &ir.settings, &mut pool, &mut mb, None);
    assert_eq!(g_auto.col_widths_pt.len(), 3);
    // Legacy compatibilityMode <= 14 overhangs outer cell margins (`5.4pt * 2 = 10.8pt`)
    // so the text edges align with the page margins.
    assert!(
        g_auto.total_width_pt <= avail_w + 11.5,
        "auto table must fit avail_w (+ legacy cell margin overhang): {} vs {}",
        g_auto.total_width_pt,
        avail_w
    );
    assert!(
        g_auto.col_widths_pt[1] > g_auto.col_widths_pt[0] * 2.0,
        "wider prose column must receive significantly more width than short ID column: {:?}",
        g_auto.col_widths_pt
    );
    let unbreakable_intr = super::table_layout::measure_cell_intrinsic_widths(
        &t_auto.rows[0].cells[2],
        0.0,
        &ir.settings,
        &mut pool,
        &mut mb,
        None,
    );
    assert!(
        g_auto.col_widths_pt[2] + 0.5 >= unbreakable_intr.min_word_pt,
        "unbreakable token column must respect min_word_pt: col={} vs min={}",
        g_auto.col_widths_pt[2],
        unbreakable_intr.min_word_pt
    );

    // 2. Percentage AutoFit (`tblW=100%`, `tcW=30%/70%`, plus `gridSpan=2`):
    // legacy compat (<= 14) overhangs outer cell margins (`+10.8pt`), while modern compat (15) spans exact `avail_w`.
    let BlockIR::Table(ref t_pct) = ir.sections[0].blocks[2] else {
        panic!("expected pct table");
    };
    let g_pct = super::table_layout::resolve_table_grid(t_pct, avail_w, false, &ir.settings, &mut pool, &mut mb, None);
    assert_eq!(g_pct.col_widths_pt.len(), 2);
    assert!(
        (g_pct.total_width_pt - (avail_w + 10.8)).abs() < 1.0,
        "100% pct legacy-compat table must span avail_w + outer cell margins: got {} vs {}",
        g_pct.total_width_pt,
        avail_w + 10.8
    );
    let mut modern_settings = ir.settings.clone();
    modern_settings.compatibility_mode = 15;
    let g_pct_modern = super::table_layout::resolve_table_grid(t_pct, avail_w, false, &modern_settings, &mut pool, &mut mb, None);
    assert!(
        (g_pct_modern.total_width_pt - avail_w).abs() < 1.0,
        "100% pct modern-compat table must span avail_w: got {} vs {}",
        g_pct_modern.total_width_pt,
        avail_w
    );
    let ratio = g_pct.col_widths_pt[0] / g_pct.total_width_pt;
    assert!((ratio - 0.30).abs() < 0.03, "expected ~30% first column, got {ratio:.3}");

    // 3. Explicit DXA AutoFit (`tblW=6000 dxa = 300 pt`)
    let BlockIR::Table(ref t_dxa) = ir.sections[0].blocks[4] else {
        panic!("expected dxa table");
    };
    let g_dxa = super::table_layout::resolve_table_grid(t_dxa, avail_w, false, &ir.settings, &mut pool, &mut mb, None);
    assert_eq!(g_dxa.col_widths_pt.len(), 2);
    assert!(
        (g_dxa.total_width_pt - 300.0).abs() < 1.0,
        "dxa table must resolve to 300pt, got {}",
        g_dxa.total_width_pt
    );
    assert!((g_dxa.col_widths_pt[0] - 100.0).abs() < 1.5);
    assert!((g_dxa.col_widths_pt[1] - 200.0).abs() < 1.5);
}

#[test]
fn direct_table_handles_grid_before_after_indent_spacing_and_alignment() {
    let body = r#"
      <w:tbl>
        <w:tblPr>
          <w:tblW w:w="6000" w:type="dxa"/>
          <w:tblInd w:w="400" w:type="dxa"/>
          <w:tblCellSpacing w:w="40" w:type="dxa"/>
          <w:tblLayout w:type="fixed"/>
        </w:tblPr>
        <w:tblGrid>
          <w:gridCol w:w="1000"/>
          <w:gridCol w:w="2000"/>
          <w:gridCol w:w="2000"/>
          <w:gridCol w:w="1000"/>
        </w:tblGrid>
        <w:tr>
          <w:trPr>
            <w:gridBefore w:val="1"/>
            <w:wBefore w:w="1000" w:type="dxa"/>
            <w:gridAfter w:val="1"/>
            <w:wAfter w:w="1000" w:type="dxa"/>
          </w:trPr>
          <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Середина 1</w:t></w:r></w:p></w:tc>
          <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Середина 2</w:t></w:r></w:p></w:tc>
        </w:tr>
        <w:tr>
          <w:tc><w:tcPr><w:tcW w:w="1000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>К1</w:t></w:r></w:p></w:tc>
          <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>К2</w:t></w:r></w:p></w:tc>
          <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>К3</w:t></w:r></w:p></w:tc>
          <w:tc><w:tcPr><w:tcW w:w="1000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>К4</w:t></w:r></w:p></w:tc>
        </w:tr>
      </w:tbl>
      <w:p/>
      <w:tbl>
        <w:tblPr>
          <w:tblW w:w="4000" w:type="dxa"/>
          <w:jc w:val="center"/>
          <w:tblLayout w:type="fixed"/>
        </w:tblPr>
        <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
        <w:tr><w:tc><w:p><w:r><w:t>По центру</w:t></w:r></w:p></w:tc></w:tr>
      </w:tbl>
    "#;

    let docx = minimal_docx(body);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).unwrap();
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let avail_w = ir.sections[0].page_width_pt - ir.sections[0].margins.left_pt - ir.sections[0].margins.right_pt;

    let BlockIR::Table(ref t1) = ir.sections[0].blocks[0] else {
        panic!("expected first table");
    };
    assert_eq!(t1.rows[0].grid_before, 1);
    assert_eq!(t1.rows[0].grid_after, 1);
    assert_eq!(t1.rows[0].cells[0].grid_col, 1);
    assert_eq!(t1.rows[0].cells[1].grid_col, 2);
    assert!((t1.cell_spacing_pt - 2.0).abs() < 0.01);
    assert!((t1.indent_pt - 20.0).abs() < 0.01);

    let g1 = super::table_layout::resolve_table_grid(t1, avail_w, false, &ir.settings, &mut pool, &mut mb, None);
    assert_eq!(g1.col_widths_pt.len(), 4);
    assert!((g1.col_x_offsets_pt[1] - 50.0).abs() < 0.5, "gridBefore column width must be 50pt: {:?}", g1.col_x_offsets_pt);
    assert!((g1.table_x_offset_pt - 20.0).abs() < 6.0, "tblInd must offset left table edge: {}", g1.table_x_offset_pt);

    let BlockIR::Table(ref t2) = ir.sections[0].blocks[2] else {
        panic!("expected centered table");
    };
    let g2 = super::table_layout::resolve_table_grid(t2, avail_w, false, &ir.settings, &mut pool, &mut mb, None);
    let expected_center = (avail_w - 200.0) * 0.5;
    assert!(
        (g2.table_x_offset_pt - expected_center).abs() < 1.0,
        "centered table x_offset must be ~{expected_center:.1}, got {:.1}",
        g2.table_x_offset_pt
    );

    let out = render_word_ir_to_pdf(ir, &CompileOptions::default(), 0.0).expect("PDF render ok");
    assert_eq!(out.pages, 1);
    assert!(out.pdf.starts_with(b"%PDF-1."));
}

fn table_note_line(text: &str) -> String {
    format!(
        r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>"#
    )
}

fn table_note_pages(lead: usize, rows: &str, mode: u8) -> Vec<String> {
    let padding = table_note_line("Lead").repeat(lead);
    let doc = format!(
        r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
          <w:body>{padding}<w:tbl>
            <w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>
            {rows}
          </w:tbl><w:sectPr><w:pgSz w:w="11906" w:h="7440"/>
            <w:pgMar w:top="720" w:bottom="720" w:left="720" w:right="720"/>
          </w:sectPr></w:body></w:document>"#
    );
    let notes = format!(
        r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
          <w:footnote w:id="1">{}{}</w:footnote></w:footnotes>"#,
        table_note_line("NoteStart"),
        table_note_line("NoteEnd")
    );
    let settings = format!(
        r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
          <w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="{mode}"/></w:compat>
        </w:settings>"#
    );
    let bytes = build_test_docx(&[
        ("word/document.xml", &doc),
        ("word/footnotes.xml", &notes),
        ("word/settings.xml", &settings),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).unwrap();
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    paginate_document(&ir, &mut pool, &mut mb)
        .pages
        .iter()
        .map(|page| {
            page.ops
                .iter()
                .filter_map(|op| match op {
                    DrawCmd::TextSegment { seg, .. } => Some(seg.text.as_str()),
                    _ => None,
                })
                .collect::<String>()
        })
        .collect()
}

fn table_note_reference() -> String {
    table_note_line("Reference").replace("</w:r>", r#"<w:footnoteReference w:id="1"/></w:r>"#)
}

#[test]
fn table_note_split_reserves_space_across_both_cell_orders() {
    let tall = table_note_line("Detail").repeat(17);
    let note = table_note_reference();
    for mode in [12, 14, 15] {
        let mut counts = Vec::new();
        for (left, right) in [(&tall, &note), (&note, &tall)] {
            let rows = format!("<w:tr><w:tc>{left}</w:tc><w:tc>{right}</w:tc></w:tr>");
            let pages = table_note_pages(0, &rows, mode);
            assert_eq!(pages.len(), 2);
            assert!(pages[0].contains("Reference") && pages[0].contains("NoteEnd"));
            assert!(!pages[1].contains("NoteStart"));
            assert_eq!(pages.concat().matches("Detail").count(), 17);
            counts.push(pages[0].matches("Detail").count());
        }
        assert_eq!(counts[0], counts[1], "column order changed the split");
        assert!((10..=12).contains(&counts[0]), "note area must stay clear");
    }
}

#[test]
fn table_note_header_stays_with_indivisible_first_data_row() {
    let rows = format!(
        r#"<w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc>{}</w:tc><w:tc>{}</w:tc></w:tr>
           <w:tr><w:trPr><w:cantSplit/></w:trPr><w:tc>{}</w:tc><w:tc>{}</w:tc></w:tr>"#,
        table_note_line("Heading"),
        table_note_line("Key"),
        table_note_line("Detail").repeat(2),
        table_note_reference()
    );
    for mode in [11, 14, 15] {
        let pages = table_note_pages(11, &rows, mode);
        assert_eq!(pages.len(), 2);
        assert!(!pages[0].contains("Heading"), "orphan header in mode {mode}");
        assert!(pages[1].contains("Heading") && pages[1].contains("NoteEnd"));
        assert_eq!(pages[1].matches("Detail").count(), 2);
        let roomy = table_note_pages(6, &rows, mode);
        assert_eq!(roomy.len(), 1);
    }
}

#[test]
fn table_note_keep_next_rollback_releases_space_to_neighbor() {
    let kept = table_note_reference().replace("<w:pPr>", "<w:pPr><w:keepNext/>");
    let rows = format!(
        "<w:tr><w:tc>{}{}{}{}</w:tc><w:tc>{}</w:tc></w:tr>",
        table_note_line("Start").repeat(10),
        kept,
        table_note_line("Together").replace("<w:pPr>", "<w:pPr><w:keepNext/>"),
        table_note_line("EndChain"),
        table_note_line("Detail").repeat(17),
    );
    let pages = table_note_pages(0, &rows, 15);
    assert_eq!(pages.len(), 2);
    assert!(!pages[0].contains("NoteStart") && !pages[0].contains("Reference"));
    assert!(pages[1].contains("NoteEnd") && pages[1].contains("EndChain"));
    assert_eq!(pages[0].matches("Detail").count(), 15);
}

#[test]
fn table_note_header_accounts_for_first_slice_floor() {
    // The header and one text line would fit in the last 60 pt. The first
    // data row needs at least 60 pt of its own before it may be split.
    let rows = format!(
        r#"<w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc>{}</w:tc><w:tc>{}</w:tc></w:tr>
           <w:tr><w:trPr><w:trHeight w:val="1200" w:hRule="atLeast"/></w:trPr>
             <w:tc>{}</w:tc><w:tc>{}</w:tc></w:tr>"#,
        table_note_line("Heading"),
        table_note_line("Key"),
        table_note_line("Detail").repeat(4),
        table_note_line("Value")
    );
    for mode in [12, 15] {
        let pages = table_note_pages(12, &rows, mode);
        assert_eq!(pages.len(), 2);
        assert!(!pages[0].contains("Heading"));
        assert_eq!(pages[1].matches("Heading").count(), 1);
        assert_eq!(pages[1].matches("Detail").count(), 4);
        assert_eq!(table_note_pages(8, &rows, mode).len(), 1);
    }
}

#[test]
fn direct_table_splits_tall_row_across_pages_and_respects_cant_split() {
    // Part A: Tall row without `cantSplit` must split its lines across pages and repeat `tblHeader`.
    let mut cell_paras = String::new();
    for idx in 1..=48 {
        cell_paras.push_str(&format!(
            r#"<w:p><w:pPr><w:spacing w:after="0" w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>Абзац высокой строки {idx}</w:t></w:r></w:p>"#
        ));
    }
    let split_doc = minimal_docx(&format!(
        r#"<w:tbl>
             <w:tblPr>
               <w:tblW w:w="8000" w:type="dxa"/>
               <w:tblBorders>
                 <w:top w:val="single" w:sz="6" w:color="000000"/>
                 <w:bottom w:val="single" w:sz="6" w:color="000000"/>
                 <w:left w:val="single" w:sz="6" w:color="000000"/>
                 <w:right w:val="single" w:sz="6" w:color="000000"/>
                 <w:insideH w:val="single" w:sz="4" w:color="000000"/>
                 <w:insideV w:val="single" w:sz="4" w:color="000000"/>
               </w:tblBorders>
             </w:tblPr>
             <w:tblGrid><w:gridCol w:w="2500"/><w:gridCol w:w="5500"/></w:tblGrid>
             <w:tr><w:trPr><w:tblHeader/></w:trPr>
               <w:tc><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Поле</w:t></w:r></w:p></w:tc>
               <w:tc><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Содержимое</w:t></w:r></w:p></w:tc>
             </w:tr>
             <w:tr>
               <w:tc><w:p><w:r><w:t>Длинная запись</w:t></w:r></w:p></w:tc>
               <w:tc>{cell_paras}</w:tc>
             </w:tr>
           </w:tbl>"#
    ));

    let ir = extract_docx_bytes_to_ir(&split_doc, &CompileOptions::default()).unwrap();
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert!(pag.pages.len() >= 2, "48-line tall row (~960pt) must split across at least 2 pages");

    let page_text = |page: &super::paginator::LaidOutPage| -> String {
        let raw: String = page
            .ops
            .iter()
            .filter_map(|cmd| match cmd {
                super::paginator::DrawCmd::TextSegment { seg, .. } => Some(seg.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");
        raw.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let p1_txt = page_text(&pag.pages[0]);
    let p2_txt = page_text(&pag.pages[1]);
    assert!(p1_txt.contains("Поле") && p1_txt.contains("Абзац высокой строки 1"), "p1: {p1_txt}");
    assert!(p2_txt.contains("Поле") && p2_txt.contains("Абзац высокой строки 48"), "p2 must repeat header and hold tail: {p2_txt}");

    // Verify closing/opening horizontal border lines exist on both pages.
    let has_horiz_stroke = |page: &super::paginator::LaidOutPage| -> bool {
        page.ops.iter().any(|cmd| matches!(
            cmd,
            super::paginator::DrawCmd::StrokeLine { x1, y1, x2, y2, .. }
                if (y1 - y2).abs() < 0.01 && (x2 - x1).abs() > 50.0
        ))
    };
    assert!(has_horiz_stroke(&pag.pages[0]) && has_horiz_stroke(&pag.pages[1]));

    // Part B: With `<w:cantSplit/>`, a 6-line row (~120pt) at the bottom of page 1 must move intact to page 2.
    let mut filler = String::new();
    for i in 1..=32 {
        filler.push_str(&format!(
            r#"<w:p><w:pPr><w:spacing w:after="0" w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>Заполнение {i}</w:t></w:r></w:p>"#
        ));
    }
    let cant_split_doc = minimal_docx(&format!(
        r#"{filler}
           <w:tbl>
             <w:tblGrid><w:gridCol w:w="7000"/></w:tblGrid>
             <w:tr><w:trPr><w:tblHeader/></w:trPr>
               <w:tc><w:p><w:r><w:t>Шапка</w:t></w:r></w:p></w:tc>
             </w:tr>
             <w:tr><w:trPr><w:cantSplit/></w:trPr>
               <w:tc>
                 <w:p><w:pPr><w:spacing w:after="0" w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>Неразрывная 1</w:t></w:r></w:p>
                 <w:p><w:pPr><w:spacing w:after="0" w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>Неразрывная 2</w:t></w:r></w:p>
                 <w:p><w:pPr><w:spacing w:after="0" w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>Неразрывная 3</w:t></w:r></w:p>
                 <w:p><w:pPr><w:spacing w:after="0" w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>Неразрывная 4</w:t></w:r></w:p>
                 <w:p><w:pPr><w:spacing w:after="0" w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>Неразрывная 5</w:t></w:r></w:p>
                 <w:p><w:pPr><w:spacing w:after="0" w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>Неразрывная 6</w:t></w:r></w:p>
               </w:tc>
             </w:tr>
           </w:tbl>"#
    ));
    let ir_cs = extract_docx_bytes_to_ir(&cant_split_doc, &CompileOptions::default()).unwrap();
    let mut pool_cs = FontPool::new(&ir_cs.embedded_fonts);
    let mut mb_cs = MathFallbackBank::new_native(ir_cs.settings.compatibility_mode);
    let pag_cs = paginate_document(&ir_cs, &mut pool_cs, &mut mb_cs);
    assert_eq!(pag_cs.pages.len(), 2);
    let cs_p1 = page_text(&pag_cs.pages[0]);
    let cs_p2 = page_text(&pag_cs.pages[1]);
    assert!(!cs_p1.contains("Неразрывная 1"), "cantSplit row must not start on page 1: {cs_p1}");
    assert!(cs_p2.contains("Неразрывная 1") && cs_p2.contains("Неразрывная 6"), "cantSplit row must stay intact on page 2: {cs_p2}");
}

#[test]
fn direct_table_splits_vmerge_across_pages_with_repeated_header() {
    let mut vm_paras = String::new();
    for i in 1..=45 {
        vm_paras.push_str(&format!(
            r#"<w:p><w:pPr><w:spacing w:after="0" w:line="380" w:lineRule="exact"/></w:pPr><w:r><w:t>Сводная ячейка строка {i}</w:t></w:r></w:p>"#
        ));
    }

    let mut rows_xml = String::from(
        r#"<w:tr><w:trPr><w:tblHeader/><w:trHeight w:val="440"/></w:trPr>
             <w:tc><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Группа</w:t></w:r></w:p></w:tc>
             <w:tc><w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Позиция</w:t></w:r></w:p></w:tc>
           </w:tr>"#,
    );
    for r in 1..=20 {
        let left_tc = if r == 1 {
            format!(
                r#"<w:tc><w:tcPr><w:vMerge w:val="restart"/><w:shd w:val="clear" w:fill="E8EEF5"/></w:tcPr>{vm_paras}</w:tc>"#
            )
        } else {
            r#"<w:tc><w:tcPr><w:vMerge/><w:shd w:val="clear" w:fill="E8EEF5"/></w:tcPr><w:p/></w:tc>"#.to_string()
        };
        rows_xml.push_str(&format!(
            r#"<w:tr><w:trPr><w:trHeight w:val="900"/></w:trPr>
                 {left_tc}
                 <w:tc><w:p><w:r><w:t>Детальная строка {r}</w:t></w:r></w:p></w:tc>
               </w:tr>"#
        ));
    }

    let doc = minimal_docx(&format!(
        r#"<w:tbl>
             <w:tblPr>
               <w:tblW w:w="8000" w:type="dxa"/>
               <w:tblBorders>
                 <w:top w:val="single" w:sz="4" w:color="000000"/>
                 <w:bottom w:val="single" w:sz="4" w:color="000000"/>
                 <w:left w:val="single" w:sz="4" w:color="000000"/>
                 <w:right w:val="single" w:sz="4" w:color="000000"/>
                 <w:insideH w:val="single" w:sz="4" w:color="000000"/>
                 <w:insideV w:val="single" w:sz="4" w:color="000000"/>
               </w:tblBorders>
             </w:tblPr>
             <w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>
             {rows_xml}
           </w:tbl>"#
    ));

    let ir = extract_docx_bytes_to_ir(&doc, &CompileOptions::default()).unwrap();
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert!(pag.pages.len() >= 2, "20-row vMerge table (~900pt) must span at least 2 pages");

    let page_text = |page: &super::paginator::LaidOutPage| -> String {
        let raw: String = page
            .ops
            .iter()
            .filter_map(|cmd| match cmd {
                super::paginator::DrawCmd::TextSegment { seg, .. } => Some(seg.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");
        raw.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let has_vmerge_fill = |page: &super::paginator::LaidOutPage| -> bool {
        page.ops.iter().any(|cmd| matches!(
            cmd,
            super::paginator::DrawCmd::FillRect { color, .. }
                if color.r == 0xE8 && color.g == 0xEE && color.b == 0xF5
        ))
    };

    let p1 = page_text(&pag.pages[0]);
    let p2 = page_text(&pag.pages[1]);
    assert!(p1.contains("Группа") && p1.contains("Сводная ячейка строка 1") && p1.contains("Детальная строка 1"), "p1: {p1}");
    assert!(p2.contains("Группа") && p2.contains("Сводная ячейка строка 45") && p2.contains("Детальная строка 20"), "p2: {p2}");
    assert!(has_vmerge_fill(&pag.pages[0]) && has_vmerge_fill(&pag.pages[1]), "vMerge cell fill must render on both split pages");
}

const TINY_1X1_PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x30, 0x4E, 0x9B, 0x09,
    0x00, 0x02, 0x02, 0x01, 0x33, 0x56, 0x87, 0xE2, 0x54, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn build_test_docx_bytes(parts: &[(&str, &[u8])]) -> Vec<u8> {
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default();
        for &(name, data) in parts {
            zip.start_file(name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }
    cursor.into_inner()
}

fn floating_picture(h_ref: &str, x: i64, v_ref: &str, pos: &str, width: i64) -> String {
    let left = x * 12700;
    let cx = width * 12700;
    format!(
        r#"<w:r><w:drawing><wp:anchor layoutInCell="1" behindDoc="0">
          <wp:positionH relativeFrom="{h_ref}"><wp:posOffset>{left}</wp:posOffset></wp:positionH>
          <wp:positionV relativeFrom="{v_ref}">{pos}</wp:positionV>
          <wp:extent cx="{cx}" cy="152400"/><wp:wrapNone/>
          <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
            <pic:pic><pic:blipFill><a:blip r:embed="img"/></pic:blipFill></pic:pic>
          </a:graphicData></a:graphic>
        </wp:anchor></w:drawing></w:r>"#
    )
}

fn floating_picture_positions(body: &str, header: &str) -> Vec<(i64, f64, f64)> {
    let ns = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
        xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
        xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
        xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"
        xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
    let doc = format!(
        r#"<w:document {ns}><w:body>{body}<w:sectPr>
        <w:headerReference w:type="default" r:id="hdr"/>
        <w:pgSz w:w="12000" w:h="16000"/>
        <w:pgMar w:top="1600" w:right="1440" w:bottom="1200" w:left="1440" w:header="600" w:footer="600"/>
        </w:sectPr></w:body></w:document>"#
    );
    let hdr = format!(r#"<w:hdr {ns}><w:p>{header}</w:p></w:hdr>"#);
    let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
      <Relationship Id="hdr" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
      <Relationship Id="img" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/sample.png"/>
    </Relationships>"#;
    let docx = build_test_docx_bytes(&[
        ("word/document.xml", doc.as_bytes()),
        ("word/header1.xml", hdr.as_bytes()),
        ("word/_rels/document.xml.rels", rels.as_bytes()),
        ("word/_rels/header1.xml.rels", rels.as_bytes()),
        ("word/media/sample.png", TINY_1X1_PNG),
    ]);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).unwrap();
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 1);
    let page = &pag.pages[0];
    let mut positions: Vec<_> = page
        .ops
        .iter()
        .chain(&page.fg_ops)
        .chain(&page.bg_ops)
        .filter_map(|op| match op {
            super::paginator::DrawCmd::Image { x, y, w, .. } => Some((w.round() as i64, *x, *y)),
            _ => None,
        })
        .collect();
    positions.sort_by_key(|pos| pos.0);
    positions
}

#[test]
fn floating_picture_signed_cell_offsets_and_column_origin() {
    let edge = floating_picture("page", -8, "page", "<wp:posOffset>-254000</wp:posOffset>", 20);
    let text = floating_picture("column", 0, "page", "<wp:posOffset>0</wp:posOffset>", 30);
    let body = format!(
        r#"<w:tbl><w:tblPr><w:tblW w:w="4000" w:type="dxa"/></w:tblPr>
        <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid><w:tr><w:tc>
        <w:tcPr><w:tcMar><w:left w:w="180" w:type="dxa"/></w:tcMar></w:tcPr>
        <w:p>{edge}{text}<w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#
    );
    let positions = floating_picture_positions(&body, "");
    assert_eq!(positions.len(), 2);
    assert!((positions[1].1 - positions[0].1 - 17.0).abs() < 0.01, "{positions:?}");
    assert!((positions[1].2 - positions[0].2 - 20.0).abs() < 0.01, "{positions:?}");
}

#[test]
fn floating_picture_aligns_to_each_margin_band_in_running_story() {
    let header = floating_picture("page", 10, "topMargin", "<wp:align>bottom</wp:align>", 20)
        + &floating_picture("page", 25, "bottomMargin", "<wp:align>center</wp:align>", 30)
        + &floating_picture("page", 40, "page", "<wp:align>bottom</wp:align>", 40);
    let positions = floating_picture_positions("<w:p/>", &header);
    assert_eq!(positions.len(), 3);
    for ((_, _, y), want) in positions.iter().zip([68.0, 764.0, 788.0]) {
        assert!((y - want).abs() < 0.01, "{positions:?}");
    }
}

#[test]
fn direct_floats_wrap_square_top_and_bottom_zorder_and_floating_table() {
    // Part A: behindDoc background image + foreground wrapSquare left image + wrapTopAndBottom textbox.
    // Page width = 11906 twips (~595.3pt), left margin = 1440 twips (72pt), right margin = 1440 twips (72pt).
    // Printable body width = 451.3pt.
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"
            xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
  <w:body>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="280" w:lineRule="exact"/></w:pPr>
      <w:r>
        <w:drawing>
          <wp:anchor behindDoc="1" relativeHeight="100" distT="0" distB="0" distL="0" distR="0">
            <wp:positionH relativeFrom="page"><wp:posOffset>0</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="page"><wp:posOffset>0</wp:posOffset></wp:positionV>
            <wp:extent cx="914400" cy="914400"/>
            <wp:wrapNone/>
            <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <pic:pic><pic:blipFill><a:blip r:embed="rIdImg1"/></pic:blipFill></pic:pic>
            </a:graphicData></a:graphic>
          </wp:anchor>
        </w:drawing>
      </w:r>
      <w:r>
        <w:drawing>
          <wp:anchor behindDoc="0" relativeHeight="200" distT="0" distB="0" distL="0" distR="152400">
            <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
            <wp:extent cx="1905000" cy="508000"/>
            <wp:wrapSquare wrapText="right"/>
            <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <pic:pic><pic:blipFill><a:blip r:embed="rIdImg1"/></pic:blipFill></pic:pic>
            </a:graphicData></a:graphic>
          </wp:anchor>
        </w:drawing>
      </w:r>
      <w:r><w:t>Обтекаемый абзац начинается справа от плавающего рисунка и содержит достаточно слов чтобы занять несколько строк рядом с изображением а затем после прохождения нижней границы плавающего объекта уверенно вернуться к полному левому полю страницы на последующих строках этого длинного контрольного абзаца без лишнего отступа слева.</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="120" w:after="0" w:line="280" w:lineRule="exact"/></w:pPr>
      <w:r>
        <w:drawing>
          <wp:anchor behindDoc="0" relativeHeight="300" distT="0" distB="76200" distL="0" distR="0">
            <wp:positionH relativeFrom="column"><wp:align>center</wp:align></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
            <wp:extent cx="2540000" cy="635000"/>
            <wp:wrapTopAndBottom/>
            <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
              <wps:wsp>
                <wps:spPr><a:solidFill><a:srgbClr val="F2F2F2"/></a:solidFill></wps:spPr>
                <wps:txbx><w:txbxContent><w:p><w:r><w:t>Врезка сверху и снизу</w:t></w:r></w:p></w:txbxContent></wps:txbx>
                <wps:bodyPr lIns="91440" rIns="91440" tIns="45720" bIns="45720"/>
              </wps:wsp>
            </a:graphicData></a:graphic>
          </wp:anchor>
        </w:drawing>
      </w:r>
      <w:r><w:t>МаркерТекстаПодВрезкой должен быть вытолкнут строго ниже нижней границы врезки.</w:t></w:r>
    </w:p>
    <w:tbl>
      <w:tblPr>
        <w:tblpPr w:horzAnchor="margin" w:vertAnchor="text" w:tblpX="0" w:tblpY="0" w:rightFromText="240"/>
        <w:tblW w:w="3000" w:type="dxa"/>
        <w:tblLayout w:type="fixed"/>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="3000"/></w:tblGrid>
      <w:tr><w:trPr><w:trHeight w:val="900" w:hRule="exact"/></w:trPr>
        <w:tc><w:p><w:r><w:t>Плавающая таблица</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="280" w:lineRule="exact"/></w:pPr>
      <w:r><w:t>МаркерСправаОтТаблицы должен располагаться правее плавающей таблицы с учетом отступа rightFromText.</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdImg1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/img1.png"/>
</Relationships>"#;

    let docx = build_test_docx_bytes(&[
        ("word/document.xml", doc_xml.as_bytes()),
        ("word/_rels/document.xml.rels", rels_xml.as_bytes()),
        ("word/media/img1.png", TINY_1X1_PNG),
    ]);

    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).unwrap();
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 1);
    let page = &pag.pages[0];

    // 1. Z-order: behindDoc image is in `bg_ops`, foreground wrapSquare image is in `fg_ops`.
    assert!(
        page.bg_ops.iter().any(|c| matches!(c, super::paginator::DrawCmd::Image { .. })),
        "behindDoc image must be placed in bg_ops (behind flow text)"
    );
    assert!(
        page.fg_ops.iter().any(|c| matches!(c, super::paginator::DrawCmd::Image { .. })),
        "foreground wrapSquare image must be placed in fg_ops (above flow text)"
    );

    // 2. wrapSquare exclusion: first line of wrapped paragraph starts right of `72 + 150 + 12 = 234 pt`,
    //    while later lines below `y = 72 + 40 = 112 pt` return to the left margin `x ≈ 72 pt`.
    let mut shifted_right_lines = 0usize;
    let mut returned_left_lines = 0usize;
    let mut under_tb_y = None;
    let mut beside_tbl_x = None;
    for cmd in &page.ops {
        if let super::paginator::DrawCmd::TextSegment { x, baseline_y, seg } = cmd {
            if seg.text.contains("Обтекаемый") {
                assert!(
                    *x >= 230.0,
                    "first wrapped line must be pushed right of 150pt image + 12pt distR: got x={x:.1}"
                );
                shifted_right_lines += 1;
            }
            if *baseline_y > 116.0
                && *baseline_y < 180.0
                && *x < 80.0
                && !seg.text.trim().is_empty()
            {
                returned_left_lines += 1;
            }
            if seg.text.contains("МаркерТекстаПодВрезкой") {
                under_tb_y = Some(*baseline_y);
            }
            if seg.text.contains("МаркерСправаОтТаблицы") {
                beside_tbl_x = Some(*x);
            }
        }
    }
    assert!(shifted_right_lines >= 1, "expected wrapped lines shifted right of float");
    assert!(
        returned_left_lines >= 1,
        "expected lines below float to return to full column left edge"
    );

    // 3. wrapTopAndBottom textbox (50pt tall + 6pt distB) pushes text strictly below its bottom edge.
    let tb_fill_bottom = page
        .fg_ops
        .iter()
        .find_map(|c| match c {
            super::paginator::DrawCmd::FillRect { y, h, color, .. }
                if color.r == 0xF2 && color.g == 0xF2 && color.b == 0xF2 =>
            {
                Some(*y + *h)
            }
            _ => None,
        })
        .expect("textbox background fill must exist in fg_ops");
    let pushed_y = under_tb_y.expect("marker under wrapTopAndBottom textbox must be present");
    assert!(
        pushed_y >= tb_fill_bottom + 5.0,
        "text under wrapTopAndBottom textbox must clear bottom edge ({tb_fill_bottom:.1}), got baseline={pushed_y:.1}"
    );

    // 4. Floating table (`150pt` wide + `12pt` rightFromText) shifts following text right of `72 + 162 = 234pt`.
    let tbl_text_x = beside_tbl_x.expect("marker beside floating table must be present");
    assert!(
        tbl_text_x >= 228.0,
        "text beside floating table must wrap right of 150pt table + 12pt gap, got x={tbl_text_x:.1}"
    );

    // 5. Full PDF export with zero Typst env succeeds cleanly.
    let out = render_word_ir_to_pdf(ir, &CompileOptions::default(), 0.0)
        .expect("PDF render with floats must succeed without Typst");
    assert_eq!(out.pages, 1);
    assert!(out.pdf.starts_with(b"%PDF-1."));
}

#[test]
fn direct_multicol_continuous_balancing_unequal_sep_and_mirror_margins() {
    // Part A: Continuous two-column section balancing vs `noColumnBalance`.
    let make_balanced_doc = |no_balance: bool| -> Vec<u8> {
        let mut col_paras = String::new();
        for i in 1..=12 {
            col_paras.push_str(&format!(
                r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="320" w:lineRule="exact"/></w:pPr><w:r><w:t>КолонСтрока_{i}</w:t></w:r></w:p>"#
            ));
        }
        let doc_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    {col_paras}
    <w:p>
      <w:pPr>
        <w:sectPr>
          <w:pgSz w:w="11906" w:h="16838"/>
          <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
          <w:cols w:num="2" w:space="480"/>
        </w:sectPr>
      </w:pPr>
    </w:p>
    <w:p><w:r><w:t>ПослеБалансировки</w:t></w:r></w:p>
    <w:sectPr>
      <w:type w:val="continuous"/>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
      <w:cols w:num="1"/>
    </w:sectPr>
  </w:body>
</w:document>"#
        );
        if no_balance {
            let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat><w:noColumnBalance/></w:compat>
</w:settings>"#;
            build_test_docx(&[
                ("word/document.xml", &doc_xml),
                ("word/settings.xml", settings_xml),
            ])
        } else {
            build_test_docx(&[("word/document.xml", &doc_xml)])
        }
    };

    // Balanced: 12 lines split ~6+6 across both columns on page 1, followed on same page by `ПослеБалансировки`.
    let ir_bal = extract_docx_bytes_to_ir(&make_balanced_doc(false), &CompileOptions::default()).unwrap();
    let mut pool1 = FontPool::new(&ir_bal.embedded_fonts);
    let mut mb1 = MathFallbackBank::new_native(ir_bal.settings.compatibility_mode);
    let pag_bal = paginate_document(&ir_bal, &mut pool1, &mut mb1);
    assert_eq!(pag_bal.pages.len(), 1, "balanced Continuous section must stay on 1 page");
    let mut left_ys = Vec::new();
    let mut right_ys = Vec::new();
    let mut after_y = None;
    for cmd in &pag_bal.pages[0].ops {
        if let super::paginator::DrawCmd::TextSegment { x, baseline_y, seg } = cmd {
            if seg.text.contains("КолонСтрока") {
                if *x < 250.0 {
                    left_ys.push(*baseline_y);
                } else {
                    right_ys.push(*baseline_y);
                }
            } else if seg.text.contains("ПослеБалансировки") {
                after_y = Some(*baseline_y);
            }
        }
    }
    assert!(
        !left_ys.is_empty() && !right_ys.is_empty(),
        "balanced 2-column section must populate both columns: left={} right={}",
        left_ys.len(),
        right_ys.len()
    );
    let max_left = left_ys.iter().copied().fold(0.0_f64, f64::max);
    let max_right = right_ys.iter().copied().fold(0.0_f64, f64::max);
    assert!(
        (max_left - max_right).abs() <= 24.0,
        "balanced columns must have near-equal bottom heights: left={max_left:.1} right={max_right:.1}"
    );
    let after_val = after_y.expect("following Continuous section must remain on page 1");
    assert!(
        after_val > max_left.max(max_right) + 4.0,
        "following Continuous section must start below balanced columns: after={after_val:.1} vs cols={:.1}",
        max_left.max(max_right)
    );

    // Unbalanced (`<w:noColumnBalance/>`): all 12 short lines stay in column 0.
    let ir_unbal = extract_docx_bytes_to_ir(&make_balanced_doc(true), &CompileOptions::default()).unwrap();
    assert!(ir_unbal.settings.no_column_balance);
    let mut pool2 = FontPool::new(&ir_unbal.embedded_fonts);
    let mut mb2 = MathFallbackBank::new_native(ir_unbal.settings.compatibility_mode);
    let pag_unbal = paginate_document(&ir_unbal, &mut pool2, &mut mb2);
    assert_eq!(pag_unbal.pages.len(), 1);
    let right_col_hits = pag_unbal.pages[0]
        .ops
        .iter()
        .filter(|cmd| {
            matches!(
                cmd,
                super::paginator::DrawCmd::TextSegment { x, seg, .. }
                    if seg.text.contains("КолонСтрока") && *x > 250.0
            )
        })
        .count();
    assert_eq!(
        right_col_hits, 0,
        "noColumnBalance must keep short lines in column 0 without balancing into column 1"
    );

    // Part B: Unequal columns (`equalWidth="0"`, `sep="1"`) + explicit `<w:br w:type="column"/>`.
    let unequal_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r><w:t>УзкаяЛеваяКолонка</w:t><w:br w:type="column"/><w:t>ШирокаяПраваяКолонка после явного разрыва колонки</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
      <w:cols w:num="2" w:equalWidth="0" w:sep="1">
        <w:col w:w="2800" w:space="600"/>
        <w:col w:w="5626"/>
      </w:cols>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let ir_uneq = extract_docx_bytes_to_ir(
        &build_test_docx(&[("word/document.xml", unequal_xml)]),
        &CompileOptions::default(),
    )
    .unwrap();
    assert!(ir_uneq.sections[0].cols_sep);
    assert!(!ir_uneq.sections[0].cols_equal_width);
    let mut pool3 = FontPool::new(&ir_uneq.embedded_fonts);
    let mut mb3 = MathFallbackBank::new_native(ir_uneq.settings.compatibility_mode);
    let pag_uneq = paginate_document(&ir_uneq, &mut pool3, &mut mb3);
    assert_eq!(pag_uneq.pages.len(), 1);
    let mut left_x = None;
    let mut right_x = None;
    let mut has_sep_line = false;
    for cmd in &pag_uneq.pages[0].ops {
        match cmd {
            super::paginator::DrawCmd::TextSegment { x, seg, .. } => {
                if seg.text.contains("УзкаяЛеваяКолонка") {
                    left_x = Some(*x);
                }
                if seg.text.contains("ШирокаяПраваяКолонка") {
                    right_x = Some(*x);
                }
            }
            super::paginator::DrawCmd::StrokeLine { x1, y1, x2, y2, .. } => {
                // Expected separator at `72 + 140 + 15 = 227 pt` (center of 30pt gap after 140pt col 0).
                if (x1 - x2).abs() < 0.1 && (*x1 - 227.0).abs() < 3.0 && (y2 - y1).abs() > 5.0 {
                    has_sep_line = true;
                }
            }
            _ => {}
        }
    }
    assert!(left_x.is_some_and(|x| (x - 72.0).abs() < 1.0), "left col x={left_x:?}");
    assert!(
        right_x.is_some_and(|x| (x - 242.0).abs() < 1.5),
        "right unequal col must start at 72+140+30=242pt, got {right_x:?}"
    );
    assert!(has_sep_line, "sep=1 must draw vertical column separator in the gap");

    // Part C: `mirrorMargins` swaps left (90pt) and right (36pt) margins on even pages.
    let mirror_doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>НечетнаяСтраница</w:t></w:r></w:p>
    <w:p><w:pPr><w:pageBreakBefore/></w:pPr><w:r><w:t>ЧетнаяСтраница</w:t></w:r></w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="720" w:bottom="1440" w:left="1800" w:header="720" w:footer="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let mirror_settings = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:mirrorMargins/>
</w:settings>"#;
    let ir_mir = extract_docx_bytes_to_ir(
        &build_test_docx(&[
            ("word/document.xml", mirror_doc_xml),
            ("word/settings.xml", mirror_settings),
        ]),
        &CompileOptions::default(),
    )
    .unwrap();
    assert!(ir_mir.settings.mirror_margins);
    let mut pool4 = FontPool::new(&ir_mir.embedded_fonts);
    let mut mb4 = MathFallbackBank::new_native(ir_mir.settings.compatibility_mode);
    let pag_mir = paginate_document(&ir_mir, &mut pool4, &mut mb4);
    assert_eq!(pag_mir.pages.len(), 2);
    let p1_x = pag_mir.pages[0]
        .ops
        .iter()
        .find_map(|c| match c {
            super::paginator::DrawCmd::TextSegment { x, seg, .. } if seg.text.contains("Нечетная") => Some(*x),
            _ => None,
        })
        .unwrap();
    let p2_x = pag_mir.pages[1]
        .ops
        .iter()
        .find_map(|c| match c {
            super::paginator::DrawCmd::TextSegment { x, seg, .. } if seg.text.contains("Четная") => Some(*x),
            _ => None,
        })
        .unwrap();
    assert!((p1_x - 90.0).abs() < 1.0, "odd page left margin must be 90pt, got {p1_x:.1}");
    assert!((p2_x - 36.0).abs() < 1.0, "even page mirrored left margin must be 36pt, got {p2_x:.1}");
}

#[test]
fn direct_native_omml_typesets_all_constructs_with_zero_typst_init() {
    let body = r#"
      <w:p>
        <w:r><w:t xml:space="preserve">Inline styles &amp; fractions: </w:t></w:r>
        <m:oMath>
          <m:r><m:rPr><m:sty m:val="b"/></m:rPr><m:t>A</m:t></m:r>
          <m:r><m:rPr><m:scr m:val="double-struck"/><m:sty m:val="p"/></m:rPr><m:t>R</m:t></m:r>
          <m:r><m:rPr><m:scr m:val="script"/></m:rPr><m:t>L</m:t></m:r>
          <m:r><m:rPr><m:scr m:val="fraktur"/></m:rPr><m:t>g</m:t></m:r>
          <m:r><m:rPr><m:scr m:val="sans-serif"/><m:sty m:val="p"/></m:rPr><m:t>T</m:t></m:r>
          <m:r><m:rPr><m:nor/></m:rPr><m:t> text </m:t></m:r>
          <m:f><m:fPr><m:type m:val="bar"/></m:fPr><m:num><m:r><m:t>a</m:t></m:r></m:num><m:den><m:r><m:t>b</m:t></m:r></m:den></m:f>
          <m:r><m:t>+</m:t></m:r>
          <m:f><m:fPr><m:type m:val="skw"/></m:fPr><m:num><m:r><m:t>1</m:t></m:r></m:num><m:den><m:r><m:t>2</m:t></m:r></m:den></m:f>
          <m:r><m:t>+</m:t></m:r>
          <m:f><m:fPr><m:type m:val="lin"/></m:fPr><m:num><m:r><m:t>x</m:t></m:r></m:num><m:den><m:r><m:t>y</m:t></m:r></m:den></m:f>
          <m:r><m:t>+</m:t></m:r>
          <m:d><m:e><m:f><m:fPr><m:type m:val="noBar"/></m:fPr><m:num><m:r><m:t>n</m:t></m:r></m:num><m:den><m:r><m:t>k</m:t></m:r></m:den></m:f></m:e></m:d>
        </m:oMath>
      </w:p>
      <w:p>
        <m:oMathPara>
          <m:oMath>
            <m:rad><m:deg><m:r><m:t>3</m:t></m:r></m:deg><m:e><m:sSubSup><m:e><m:r><m:t>x</m:t></m:r></m:e><m:sub><m:r><m:t>i</m:t></m:r></m:sub><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSubSup></m:e></m:rad>
            <m:r><m:t>+</m:t></m:r>
            <m:sPre><m:sub><m:r><m:t>1</m:t></m:r></m:sub><m:sup><m:r><m:t>2</m:t></m:r></m:sup><m:e><m:r><m:t>F</m:t></m:r></m:e></m:sPre>
            <m:r><m:t>=</m:t></m:r>
            <m:nary><m:naryPr><m:chr m:val="∫"/><m:limLoc m:val="subSup"/></m:naryPr><m:sub><m:r><m:t>0</m:t></m:r></m:sub><m:sup><m:r><m:t>∞</m:t></m:r></m:sup><m:e><m:func><m:fName><m:r><m:t>sin</m:t></m:r></m:fName><m:e><m:d><m:e><m:r><m:t>t</m:t></m:r></m:e></m:d></m:e></m:func></m:e></m:nary>
            <m:r><m:t>+</m:t></m:r>
            <m:nary><m:naryPr><m:chr m:val="∑"/><m:limLoc m:val="undOvr"/></m:naryPr><m:sub><m:r><m:t>k=1</m:t></m:r></m:sub><m:sup><m:r><m:t>n</m:t></m:r></m:sup><m:e><m:acc><m:accPr><m:chr m:val="̂"/></m:accPr><m:e><m:r><m:t>y</m:t></m:r></m:e></m:acc></m:e></m:nary>
          </m:oMath>
        </m:oMathPara>
      </w:p>
      <w:p>
        <m:oMathPara>
          <m:oMath>
            <m:limLow><m:e><m:r><m:rPr><m:nor/></m:rPr><m:t>lim</m:t></m:r></m:e><m:lim><m:r><m:t>n→∞</m:t></m:r></m:lim></m:limLow>
            <m:bar><m:barPr><m:pos m:val="top"/></m:barPr><m:e><m:r><m:t>z</m:t></m:r></m:e></m:bar>
            <m:r><m:t>=</m:t></m:r>
            <m:borderBox><m:e>
              <m:d><m:dPr><m:begChr m:val="["/><m:endChr m:val="]"/></m:dPr><m:e>
                <m:m>
                  <m:mr><m:e><m:r><m:t>1</m:t></m:r></m:e><m:e><m:r><m:t>0</m:t></m:r></m:e></m:mr>
                  <m:mr><m:e><m:r><m:t>0</m:t></m:r></m:e><m:e><m:r><m:t>1</m:t></m:r></m:e></m:mr>
                </m:m>
              </m:e></m:d>
            </m:e></m:borderBox>
          </m:oMath>
        </m:oMathPara>
      </w:p>
      <w:p>
        <m:oMathPara>
          <m:oMath>
            <m:eqArr>
              <m:e><m:r><m:t>a&amp;=b+c</m:t></m:r></m:e>
              <m:e><m:r><m:t>d&amp;=e</m:t></m:r></m:e>
            </m:eqArr>
            <m:box><m:e><m:limUpp><m:e><m:r><m:t>X</m:t></m:r></m:e><m:lim><m:r><m:t>*</m:t></m:r></m:lim></m:limUpp></m:e></m:box>
          </m:oMath>
        </m:oMathPara>
      </w:p>
    "#;
    let docx = minimal_docx(body);

    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).unwrap();
    assert!(
        !ir_contains_math(&ir),
        "native OMML extraction must not emit legacy MathFallback nodes"
    );

    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut math_bank);
    assert_eq!(pag.pages.len(), 1);
    assert!(
        math_bank.native_math_count() >= 4,
        "all 4 OMML blocks must compile natively, got {}",
        math_bank.native_math_count()
    );
    assert_eq!(
        math_bank.used_fallback_count(),
        0,
        "native OMML must not invoke Typst fallback"
    );
    for id in 0..math_bank.native_math_count() {
        let snip = math_bank.get(id).expect("compiled snippet exists");
        assert!(snip.width_pt > 2.0 && snip.height_pt > 4.0);
        assert!(!snip.prims.is_empty(), "snippet {id} must emit glyphs/vector primitives");
    }

    // End-to-end compile through `DirectLayoutEngine` confirming `SharedTypstEnv` stays completely cold.
    let engine = DirectLayoutEngine::new(EnvOptions::default());
    let out = engine
        .compile_docx_bytes_to_pdf(&docx, &CompileOptions::default())
        .expect("end-to-end native OMML PDF compilation must succeed");
    assert!(
        !engine.typst_fallback_initialized(),
        "SharedTypstEnv must remain uninitialized (0 Typst calls) on OMML documents"
    );
    assert_eq!(out.pages, 1);
    assert!(out.pdf.starts_with(b"%PDF-1."));
}

#[test]
fn direct_cjk_docgrid_fe_metrics_theme_kinsoku_and_fittext() {
    // Theme provides <a:font script="Jpan" typeface="MS Mincho"/> while <a:ea typeface=""/> is empty.
    let theme_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Office Theme">
  <a:themeElements>
    <a:fontScheme name="Office">
      <a:majorFont>
        <a:latin typeface="Calibri Light"/>
        <a:ea typeface=""/>
        <a:cs typeface=""/>
        <a:font script="Jpan" typeface="Yu Gothic Light"/>
      </a:majorFont>
      <a:minorFont>
        <a:latin typeface="Calibri"/>
        <a:ea typeface=""/>
        <a:cs typeface=""/>
        <a:font script="Jpan" typeface="MS Mincho"/>
      </a:minorFont>
    </a:fontScheme>
  </a:themeElements>
</a:theme>"#;

    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>
      <w:r>
        <w:rPr><w:rFonts w:eastAsiaTheme="minorEastAsia"/><w:lang w:eastAsia="ja-JP"/><w:sz w:val="21"/></w:rPr>
        <w:t>日本語の組版テスト一行目</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>
      <w:r>
        <w:rPr><w:rFonts w:eastAsia="MS Mincho"/><w:sz w:val="21"/></w:rPr>
        <w:t>日本語の組版テスト二行目</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="0" w:lineRule="atLeast"/></w:pPr>
      <w:r>
        <w:rPr><w:rFonts w:eastAsia="MS Mincho"/><w:sz w:val="21"/></w:rPr>
        <w:t>行グリッド無効テスト</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:pPr><w:jc w:val="distribute"/><w:spacing w:before="0" w:after="0"/></w:pPr>
      <w:r><w:rPr><w:rFonts w:eastAsia="MS Mincho"/><w:sz w:val="21"/></w:rPr><w:t>均等割付</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0"/></w:pPr>
      <w:r>
        <w:rPr><w:rFonts w:eastAsia="MS Mincho"/><w:fitText w:val="1800"/><w:sz w:val="21"/></w:rPr>
        <w:t>文字幅指定</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0"/></w:pPr>
      <w:r>
        <w:rPr><w:rFonts w:eastAsia="MS Mincho"/><w:sz w:val="21"/></w:rPr>
        <w:t>日本語の禁則処理を確認するための長い文章であり、行末に句読点や閉じ括弧が単独で先頭に送られないことを検証します。さらに「開始括弧」が行末に残らないことも確認します。</w:t>
      </w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
      <w:docGrid w:type="lines" w:linePitch="360"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

    let docx = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/theme/theme1.xml", theme_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).unwrap();
    assert_eq!(ir.sections[0].doc_grid_line_pitch_pt, Some(18.0));
    // A stored pitch alone does not opt a CJK paragraph into a line grid.
    let implicit = doc_xml.replace(r#"w:type="lines" "#, "");
    let bytes = build_test_docx(&[
        ("word/document.xml", &implicit),
        ("word/theme/theme1.xml", theme_xml),
    ]);
    let ungridded = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).unwrap();
    assert_eq!(ungridded.sections[0].doc_grid_line_pitch_pt, None);
    let BlockIR::Paragraph(first) = &ungridded.sections[0].blocks[0] else {
        panic!("expected CJK paragraph");
    };
    assert_eq!(first.doc_grid_line_pitch_pt, None);
    assert!(first.inlines.iter().any(|i| matches!(i,
        InlineIR::Text(run) if run.style.east_asia_family.as_deref() == Some("MS Mincho")
    )));
    if let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] {
        let run0 = p0.inlines.iter().find_map(|i| match i {
            InlineIR::Text(r) => Some(r),
            _ => None,
        }).expect("first CJK run");
        assert!(
            run0.style.east_asia_family.as_deref().is_some_and(|f| f.eq_ignore_ascii_case("MS Mincho")),
            "minorEastAsia must resolve script='Jpan' from theme1.xml, got {:?}",
            run0.style.east_asia_family
        );
    } else {
        panic!("expected paragraph 0");
    }

    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 1);

    // Group text segments into visual lines by baseline_y so CJK per-char segments reconstruct full lines.
    let mut lines: Vec<(f64, String)> = Vec::new();
    for cmd in &pag.pages[0].ops {
        if let super::paginator::DrawCmd::TextSegment { baseline_y, seg, .. } = cmd {
            if let Some(existing) = lines.iter_mut().find(|(y, _)| (*y - *baseline_y).abs() <= 1.5) {
                existing.1.push_str(&seg.text);
            } else {
                lines.push((*baseline_y, seg.text.clone()));
            }
        }
    }
    let y1 = lines
        .iter()
        .find(|(_, txt)| txt.contains("一行目"))
        .map(|(y, _)| *y)
        .expect("line 1 must be present");
    let y2 = lines
        .iter()
        .find(|(_, txt)| txt.contains("二行目"))
        .map(|(y, _)| *y)
        .expect("line 2 must be present");
    let dy = y2 - y1;
    assert!(
        (dy - 18.0).abs() <= 1.5,
        "CJK docGrid lines must snap to 18pt linePitch, got dy={dy:.2}"
    );
    for (_, txt) in &lines {
        let first = txt.trim_start().chars().next().unwrap_or(' ');
        assert!(
            first != '。' && first != '、' && first != '」',
            "kinsoku violation: line started with '{first}' in '{txt}'"
        );
    }

    let out = render_word_ir_to_pdf(ir, &CompileOptions::default(), 0.0).unwrap();
    assert_eq!(out.pages, 1);
    assert!(out.pdf.starts_with(b"%PDF-1."));
}

#[test]
fn bidi_visual_start_tracks_right_margin_and_legacy_padding() {
    let bytes = minimal_docx(
        r#"<w:tbl>
          <w:tblPr>
            <w:bidiVisual/><w:tblW w:type="dxa" w:w="6000"/>
            <w:tblInd w:type="dxa" w:w="400"/><w:tblLayout w:type="fixed"/>
            <w:tblCellMar><w:left w:type="dxa" w:w="40"/><w:right w:type="dxa" w:w="120"/></w:tblCellMar>
          </w:tblPr>
          <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="4000"/></w:tblGrid>
          <w:tr><w:tc><w:p/></w:tc><w:tc><w:p/></w:tc></w:tr>
        </w:tbl>"#,
    );
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).unwrap();
    let BlockIR::Table(table) = &ir.sections[0].blocks[0] else {
        panic!("expected a table");
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let mut origin = |tbl: &TableIR, mode, width, nested| {
        let mut settings = ir.settings.clone();
        settings.has_settings_xml = true;
        settings.compatibility_mode = mode;
        super::table_layout::resolve_table_grid(
            tbl, width, nested, &settings, &mut pool, &mut mb, None,
        )
        .table_x_offset_pt
    };
    // With a 300 pt grid in 450 pt, the 20 pt indent applies from the right.
    assert!((origin(table, 15, 450.0, false) - 130.0).abs() < 0.01);
    assert!((origin(table, 14, 450.0, false) - 136.0).abs() < 0.01);
    assert!((origin(table, 12, 450.0, true) - 130.0).abs() < 0.01);
    let mut other = table.clone();
    other.bidi_visual = false;
    assert!((origin(&other, 14, 450.0, false) - 18.0).abs() < 0.01);
    other.bidi_visual = true;
    other.align = TableAlign::Center;
    assert!((origin(&other, 14, 450.0, false) - 75.0).abs() < 0.01);
    other.align = TableAlign::Right;
    assert!(origin(&other, 15, 450.0, false).abs() < 0.01);
    other.align = TableAlign::Left;
    other.indent_pt = 0.0;
    assert!(origin(&other, 15, 300.25, false).abs() < 0.01);
    assert!((origin(&other, 15, 290.0, false) + 10.0).abs() < 0.01);
}

#[test]
fn bidi_visual_split_measures_note_before_opposite_label() {
    let line = |text: &str| {
        format!(
            r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="400" w:lineRule="exact"/></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>"#
        )
    };
    let label = line("Label").repeat(17);
    let body = line("Body").replace("</w:r>", r#"<w:footnoteReference w:id="1"/></w:r>"#);
    let notes = format!(
        r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
          <w:footnote w:id="1">{}{}</w:footnote></w:footnotes>"#,
        line("NoteStart"),
        line("NoteEnd"),
    );
    for (direction, left, right) in [("<w:bidiVisual/>", &label, &body), ("", &body, &label)] {
        let doc = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
              <w:body><w:tbl><w:tblPr>{direction}</w:tblPr>
                <w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>
                <w:tr><w:tc>{left}</w:tc><w:tc>{right}</w:tc></w:tr>
              </w:tbl><w:sectPr><w:pgSz w:w="11906" w:h="7440"/>
                <w:pgMar w:top="720" w:bottom="720" w:left="720" w:right="720"/>
              </w:sectPr></w:body></w:document>"#
        );
        let bytes = build_test_docx(&[("word/document.xml", &doc), ("word/footnotes.xml", &notes)]);
        let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).unwrap();
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let pag = paginate_document(&ir, &mut pool, &mut mb);
        assert_eq!(pag.pages.len(), 2);
        let pages: Vec<String> = pag.pages.iter().map(|page| {
            page.ops.iter().filter_map(|op| match op {
                DrawCmd::TextSegment { seg, .. } => Some(seg.text.as_str()),
                _ => None,
            }).collect()
        }).collect();
        assert!(pages[0].contains("Body") && pages[0].contains("NoteEnd"));
        assert_eq!(pages[0].matches("Label").count(), 12);
        assert_eq!(pages[1].matches("Label").count(), 5);
        assert_eq!(pages.concat().matches("NoteStart").count(), 1);
    }
}

#[test]
fn direct_rtl_bidi_visual_tabs_and_align() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr>
        <w:bidi/>
        <w:jc w:val="both"/>
        <w:tabs><w:tab w:val="left" w:pos="3600"/></w:tabs>
      </w:pPr>
      <w:r><w:rPr><w:rtl/></w:rPr><w:t>مرحبا بالعالم</w:t></w:r>
      <w:r><w:tab/></w:r>
      <w:r><w:rPr><w:rtl/></w:rPr><w:t>اختبار 123</w:t></w:r>
    </w:p>
    <w:tbl>
      <w:tblPr>
        <w:bidiVisual/>
        <w:tblW w:w="6000" w:type="dxa"/>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
      <w:tr>
        <w:tc><w:p><w:r><w:t>ColFirstLogical</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>ColSecondLogical</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

    let ir = extract_docx_bytes_to_ir(
        &build_test_docx(&[("word/document.xml", doc_xml)]),
        &CompileOptions::default(),
    )
    .unwrap();
    match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => assert!(p.bidi),
        _ => panic!("expected RTL paragraph"),
    }
    match &ir.sections[0].blocks[1] {
        BlockIR::Table(t) => assert!(t.bidi_visual),
        _ => panic!("expected bidiVisual table"),
    }

    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 1);

    let mut col1_x = None;
    let mut col2_x = None;
    let mut min_rtl_x = f64::INFINITY;
    for cmd in &pag.pages[0].ops {
        if let super::paginator::DrawCmd::TextSegment { x, seg, .. } = cmd {
            if seg.text.contains("ColFirstLogical") {
                col1_x = Some(*x);
            } else if seg.text.contains("ColSecondLogical") {
                col2_x = Some(*x);
            } else if !seg.text.trim().is_empty() {
                min_rtl_x = min_rtl_x.min(*x);
            }
        }
    }
    // bidiVisual places logical column 0 to the right of logical column 1.
    assert!(
        col1_x.unwrap() > col2_x.unwrap() + 100.0,
        "bidiVisual table must render logical col 0 to the right of col 1: col0={col1_x:?} col1={col2_x:?}"
    );
    // RTL justified line must stay strictly inside left page margin (72pt).
    assert!(
        min_rtl_x >= 70.0,
        "RTL text must not overflow left margin (72pt), got min_x={min_rtl_x:.1}"
    );
}

#[test]
fn direct_vectors_vml_watermark_behind_doc_wrap_and_sdt_checkbox() {
    let hdr_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
       xmlns:v="urn:schemas-microsoft-com:vml">
  <w:p>
    <w:r>
      <w:pict>
        <v:shape id="PowerPlusWaterMarkObject1"
                 style="position:absolute;width:468pt;height:117pt;z-index:-251658240;mso-position-horizontal:center;mso-position-horizontal-relative:margin;mso-position-vertical:center;mso-position-vertical-relative:margin"
                 fillcolor="silver" stroked="f">
          <v:fill opacity=".5"/>
          <v:textpath style="font-family:&quot;Calibri&quot;;font-size:1pt" string="DRAFT"/>
        </v:shape>
      </w:pict>
    </w:r>
  </w:p>
</w:hdr>"#;

    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdHdr1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
</Relationships>"#;

    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"
            xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">
  <w:body>
    <w:p>
      <w:r>
        <w:drawing>
          <wp:anchor behindDoc="1" simplePos="0" relativeHeight="10" locked="0" layoutInCell="1" allowOverlap="1"
                     distT="0" distB="76200" distL="0" distR="0">
            <wp:simplePos x="0" y="0"/>
            <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
            <wp:extent cx="2286000" cy="635000"/>
            <wp:wrapTopAndBottom/>
            <wp:docPr id="1" name="BehindWrappedBox"/>
            <a:graphic>
              <a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
                <wps:wsp>
                  <wps:spPr>
                    <a:prstGeom prst="rect"><a:avLst/></a:prstGeom>
                    <a:solidFill>
                      <a:srgbClr val="4472C4"><a:lumMod val="60000"/><a:lumOff val="40000"/></a:srgbClr>
                    </a:solidFill>
                  </wps:spPr>
                  <wps:txbx>
                    <w:txbxContent>
                      <w:p><w:r><w:t>BehindWrapBox</w:t></w:r></w:p>
                    </w:txbxContent>
                  </wps:txbx>
                </wps:wsp>
              </a:graphicData>
            </a:graphic>
          </wp:anchor>
        </w:drawing>
      </w:r>
      <w:r><w:t>ТекстПодBehindWrap</w:t></w:r>
    </w:p>
    <w:p>
      <w:sdt>
        <w:sdtPr>
          <w14:checkbox><w14:checked w14:val="0"/></w14:checkbox>
        </w:sdtPr>
        <w:sdtContent>
          <w:r><w:rPr><w:rFonts w:ascii="MS Gothic" w:eastAsia="MS Gothic" w:hAnsi="MS Gothic"/></w:rPr><w:t>☐</w:t></w:r>
        </w:sdtContent>
      </w:sdt>
      <w:r><w:t xml:space="preserve"> Согласен с условиями</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:headerReference w:type="default" r:id="rIdHdr1"/>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

    let docx = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/header1.xml", hdr_xml),
        ("word/_rels/document.xml.rels", rels_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).unwrap();

    // Header must contain the synthesized VML textpath watermark as an anchored SVG behind document.
    let hdr = ir.sections[0].headers_footers.default_header.as_ref().expect("default header");
    let has_vml_watermark = hdr.blocks.iter().any(|b| match b {
        BlockIR::Paragraph(p) => p.anchored_images.iter().any(|img| {
            img.behind_doc
                && img.width_pt > 400.0
                && ir.images.get(img.image_id).is_some_and(|a| a.mime_ext.eq_ignore_ascii_case("svg"))
        }),
        _ => false,
    });
    assert!(has_vml_watermark, "VML <v:textpath> watermark must be extracted as behindDoc anchored SVG");

    // Verify behindDoc=1 with wrapTopAndBottom still pushes body text below its 50pt box + 6pt distB.
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 1);
    let pushed_y = pag.pages[0]
        .ops
        .iter()
        .find_map(|c| match c {
            super::paginator::DrawCmd::TextSegment { baseline_y, seg, .. }
                if seg.text.contains("ТекстПодBehindWrap") =>
            {
                Some(*baseline_y)
            }
            _ => None,
        })
        .expect("body text after behindDoc wrapTopAndBottom must exist");
    assert!(
        pushed_y >= 72.0 + 50.0 + 5.0,
        "behindDoc=1 wrapTopAndBottom must still exclude text below 72+50=122pt, got {pushed_y:.1}"
    );

    // Watermark must appear in bg_ops centered vertically on the page (not pinned to top margin).
    let has_centered_wm_bg = pag.pages[0].bg_ops.iter().any(|c| match c {
        super::paginator::DrawCmd::Image { y, h, .. } => *y > 250.0 && *h > 80.0,
        _ => false,
    });
    assert!(has_centered_wm_bg, "centered header VML watermark must be emitted in bg_ops");

    let out = render_word_ir_to_pdf(ir, &CompileOptions::default(), 0.0).unwrap();
    assert_eq!(out.pages, 1);
    assert!(out.pdf.starts_with(b"%PDF-1."));
}

#[test]
fn direct_linebreak_non_breaking_multirun_right_tab_clamp_list_tab_and_trailing_br() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr>
        <w:ind w:left="0" w:right="4500"/>
        <w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/>
      </w:pPr>
      <w:r><w:t xml:space="preserve">Alpha beta gamma delta epsilon (</w:t></w:r>
      <w:r><w:rPr><w:i/></w:rPr><w:t>token</w:t></w:r>
      <w:r><w:t>), next</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:tabs><w:tab w:val="right" w:pos="14000"/></w:tabs>
        <w:spacing w:before="0" w:after="0"/>
      </w:pPr>
      <w:r><w:t>LeftLabel</w:t></w:r>
      <w:r><w:tab/></w:r>
      <w:r><w:t>RightClamped</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="exact"/></w:pPr>
      <w:r><w:t>LineBeforeTrailingBreak</w:t><w:br/></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="exact"/></w:pPr>
      <w:r><w:t>ParagraphAfterTrailingBreak</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

    let ir = extract_docx_bytes_to_ir(
        &build_test_docx(&[("word/document.xml", doc_xml)]),
        &CompileOptions::default(),
    )
    .unwrap();
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 1);

    let mut open_paren_y = None;
    let mut token_y = None;
    let mut close_paren_y = None;
    let mut right_tab_end_x = None;
    let mut before_br_y = None;
    let mut after_br_y = None;
    for cmd in &pag.pages[0].ops {
        if let super::paginator::DrawCmd::TextSegment { x, baseline_y, seg } = cmd {
            if seg.text.contains('(') {
                open_paren_y = Some(*baseline_y);
            }
            if seg.text.trim() == "token" {
                token_y = Some(*baseline_y);
            }
            if seg.text.contains("),") {
                close_paren_y = Some(*baseline_y);
            }
            if seg.text.contains("RightClamped") {
                right_tab_end_x = Some(*x + seg.width_pt);
            }
            if seg.text.contains("LineBeforeTrailingBreak") {
                before_br_y = Some(*baseline_y);
            }
            if seg.text.contains("ParagraphAfterTrailingBreak") {
                after_br_y = Some(*baseline_y);
            }
        }
    }

    // 1. Multi-run `(token),` must remain glued on the exact same baseline.
    assert!(
        (open_paren_y.unwrap() - token_y.unwrap()).abs() < 0.5
            && (token_y.unwrap() - close_paren_y.unwrap()).abs() < 0.5,
        "multi-run '(token),' must not split across lines: open={open_paren_y:?} token={token_y:?} close={close_paren_y:?}"
    );
    // 2. Right tab at pos=14000dxa (700pt > content width 451.3pt) must clamp inside right margin (523.3pt).
    let end_x = right_tab_end_x.expect("RightClamped must exist");
    assert!(
        end_x <= 525.0,
        "right tab past margin must clamp to content right edge (~523.3pt), got end_x={end_x:.1}"
    );
    // 3. Trailing <w:br/> must emit an empty line so gap to next paragraph is 2 lines (~24pt), not 1 line (12pt).
    let br_dy = after_br_y.unwrap() - before_br_y.unwrap();
    assert!(
        br_dy >= 22.0,
        "trailing <w:br/> must preserve trailing empty line (~24pt advance), got dy={br_dy:.1}"
    );
}

#[test]
fn direct_table_compact_auto_row_widow_control_mirror_indents_and_font_altname() {
    // Part A: Compact 8pt Auto-height table row + fontTable altName fallback + mirrorIndents.
    let font_table_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:font w:name="NonExistentCustomFace">
    <w:altName w:val="Times New Roman"/>
  </w:font>
</w:fonts>"#;

    let mut filler_paras = String::new();
    for i in 1..=32 {
        filler_paras.push_str(&format!(
            r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="420" w:lineRule="exact"/></w:pPr><w:r><w:t>Наполнитель_{i}</w:t></w:r></w:p>"#
        ));
    }

    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
      <w:tr>
        <w:tc><w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="160" w:lineRule="exact"/></w:pPr><w:r><w:rPr><w:rFonts w:ascii="NonExistentCustomFace" w:hAnsi="NonExistentCustomFace"/><w:sz w:val="14"/></w:rPr><w:t>CompactRow1</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="160" w:lineRule="exact"/></w:pPr><w:r><w:rPr><w:sz w:val="14"/></w:rPr><w:t>Val1</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="160" w:lineRule="exact"/></w:pPr><w:r><w:rPr><w:sz w:val="14"/></w:rPr><w:t>CompactRow2</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="160" w:lineRule="exact"/></w:pPr><w:r><w:rPr><w:sz w:val="14"/></w:rPr><w:t>Val2</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    {filler_paras}
    <w:tbl>
      <w:tblGrid><w:gridCol w:w="8000"/></w:tblGrid>
      <w:tr>
        <w:tc>
          <w:p>
            <w:pPr><w:widowControl/><w:spacing w:before="0" w:after="0" w:line="320" w:lineRule="exact"/></w:pPr>
            <w:r><w:t>WidowCellLineA</w:t><w:br/><w:t>WidowCellLineB</w:t></w:r>
          </w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:p>
      <w:pPr><w:mirrorIndents/><w:ind w:left="720" w:right="0"/></w:pPr>
      <w:r><w:t>MirroredIndentEvenPage</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#
    );

    let docx = build_test_docx(&[
        ("word/document.xml", &doc_xml),
        ("word/fontTable.xml", font_table_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).unwrap();
    assert!(
        ir.font_table_fallbacks.iter().any(|(name, alt, _)| {
            name.eq_ignore_ascii_case("NonExistentCustomFace")
                && alt.as_deref() == Some("Times New Roman")
        }),
        "fontTable altName must populate font_table_fallbacks: {:?}",
        ir.font_table_fallbacks
    );

    let mut pool = FontPool::new(&ir.embedded_fonts);
    pool.set_font_table_fallbacks(&ir.font_table_fallbacks);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert!(pag.pages.len() >= 2, "expected pagination onto at least 2 pages");

    // 1. Compact Auto row height must stay below 11pt (not inflated to legacy 12pt minimum).
    let mut row1_y = None;
    let mut row2_y = None;
    for cmd in &pag.pages[0].ops {
        if let super::paginator::DrawCmd::TextSegment { baseline_y, seg, .. } = cmd {
            if seg.text.contains("CompactRow1") {
                row1_y = Some(*baseline_y);
            } else if seg.text.contains("CompactRow2") {
                row2_y = Some(*baseline_y);
            }
        }
    }
    let compact_dy = row2_y.unwrap() - row1_y.unwrap();
    assert!(
        compact_dy < 11.0,
        "Auto table row with 8pt content must not inflate to 12pt floor, got dy={compact_dy:.2}"
    );

    // 2. 2-line widowControl cell at page boundary must stay together on the same page (no 1+1 orphan split).
    let page_of = |needle: &str| -> usize {
        pag.pages
            .iter()
            .position(|p| {
                p.ops.iter().any(|c| {
                    matches!(c, super::paginator::DrawCmd::TextSegment { seg, .. } if seg.text.contains(needle))
                })
            })
            .expect("needle must be rendered")
    };
    assert_eq!(
        page_of("WidowCellLineA"),
        page_of("WidowCellLineB"),
        "widowControl 2-line table cell must not split 1+1 across a page boundary"
    );

    // 3. mirrorIndents on even page (page 2) puts ind_left (36pt) on the right side (inside margin), so x ≈ 72pt.
    let mirrored_x = pag.pages[1]
        .ops
        .iter()
        .find_map(|c| match c {
            super::paginator::DrawCmd::TextSegment { x, seg, .. }
                if seg.text.contains("MirroredIndentEvenPage") =>
            {
                Some(*x)
            }
            _ => None,
        })
        .expect("MirroredIndentEvenPage must render on even page 2");
    assert!(
        (mirrored_x - 72.0).abs() < 2.0,
        "mirrorIndents on even page must swap start/end indents so left x=72pt, got {mirrored_x:.1}"
    );

    // 4. DirectLayoutEngine compiles cleanly with zero Typst fallback initialization.
    let engine = DirectLayoutEngine::new(EnvOptions::default());
    let out = engine
        .compile_docx_bytes_to_pdf(&docx, &CompileOptions::default())
        .expect("native direct compile must succeed");
    assert!(!engine.typst_fallback_initialized());
    assert_eq!(out.pages, pag.pages.len());
    assert!(out.pdf.starts_with(b"%PDF-1."));
}

#[test]
fn direct_m5_endnotes_line_numbering_and_doc_end_break_absorption() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r><w:t>Primary body line with endnote marker</w:t></w:r>
      <w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:endnoteReference w:id="1"/></w:r>
    </w:p>
    <w:p><w:r><w:t>Second numbered line in body.</w:t></w:r></w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
      <w:lnNumType w:countBy="1" w:start="0" w:distance="360"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

    let endnotes_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:endnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:endnote>
  <w:endnote w:id="1">
    <w:p>
      <w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:endnoteRef/></w:r>
      <w:r><w:t> EndnoteExplanationTail rendered at document tail.</w:t></w:r>
    </w:p>
  </w:endnote>
</w:endnotes>"#;

    let docx = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/endnotes.xml", endnotes_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).unwrap();
    assert!(
        ir.sections[0].line_numbering.is_some(),
        "lnNumType must be extracted into section IR"
    );

    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);

    // Trailing empty page break at document end must be absorbed without creating a blank trailing page.
    assert_eq!(pag.pages.len(), 1, "doc-end trailing page break should not add a blank page");

    let has_endnote_text = pag.pages[0].ops.iter().any(|op| {
        matches!(
            op,
            super::paginator::DrawCmd::TextSegment { seg, .. }
                if seg.text.contains("EndnoteExplanationTail")
        )
    });
    assert!(has_endnote_text, "native endnote text must be placed at the end of the document");

    // Line numbers must be emitted to the left of the body left margin (72pt).
    let has_margin_line_num = pag.pages[0].ops.iter().any(|op| {
        matches!(
            op,
            super::paginator::DrawCmd::TextSegment { x, seg, .. }
                if *x < 70.0 && seg.text.trim() == "1"
        )
    });
    assert!(has_margin_line_num, "section line numbering must emit line numbers in left margin");

    let out = render_word_ir_to_pdf(ir, &CompileOptions::default(), 0.0).unwrap();
    assert_eq!(out.pages, 1);
    assert!(out.pdf.starts_with(b"%PDF-1."));

    // Separate doc-end trailing page break absorption check (without following endnotes).
    let trailing_br_docx = minimal_docx(
        r#"<w:p><w:r><w:t>Final paragraph before trailing break.</w:t></w:r></w:p>
           <w:p><w:r><w:br w:type="page"/></w:r></w:p>"#,
    );
    let br_ir = extract_docx_bytes_to_ir(&trailing_br_docx, &CompileOptions::default()).unwrap();
    let br_out = render_word_ir_to_pdf(br_ir, &CompileOptions::default(), 0.0).unwrap();
    assert_eq!(
        br_out.pages, 1,
        "empty trailing page break at document end must be absorbed"
    );
}

#[test]
fn direct_m5_rotated_images_dark_textbox_and_float_deferral() {
    let mut filler_paras = String::new();
    for i in 0..24 {
        filler_paras.push_str(&format!(
            r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="480" w:lineRule="exact"/></w:pPr><w:r><w:t>FillerLine{i} advancing cursor near page bottom.</w:t></w:r></w:p>"#
        ));
    }
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"
            xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
  <w:body>
    <w:p>
      <w:r>
        <w:drawing>
          <wp:inline>
            <wp:extent cx="1828800" cy="914400"/>
            <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <pic:pic>
                <pic:blipFill><a:blip r:embed="rIdImg1"/></pic:blipFill>
                <pic:spPr><a:xfrm rot="5400000"><a:off x="0" y="0"/><a:ext cx="1828800" cy="914400"/></a:xfrm></pic:spPr>
              </pic:pic>
            </a:graphicData></a:graphic>
          </wp:inline>
        </w:drawing>
      </w:r>
      <w:r>
        <w:drawing>
          <wp:anchor behindDoc="0" relativeHeight="100" distT="0" distB="0" distL="0" distR="0">
            <wp:positionH relativeFrom="column"><wp:posOffset>2743200</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
            <wp:extent cx="1828800" cy="914400"/>
            <wp:wrapSquare wrapText="bothSides"/>
            <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <pic:pic>
                <pic:blipFill><a:blip r:embed="rIdImg1"/></pic:blipFill>
                <pic:spPr><a:xfrm rot="5400000"><a:off x="0" y="0"/><a:ext cx="1828800" cy="914400"/></a:xfrm></pic:spPr>
              </pic:pic>
            </a:graphicData></a:graphic>
          </wp:anchor>
        </w:drawing>
      </w:r>
      <w:r>
        <w:drawing>
          <wp:anchor behindDoc="0" relativeHeight="200" distT="0" distB="0" distL="0" distR="0">
            <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
            <wp:extent cx="1828800" cy="457200"/>
            <wp:wrapNone/>
            <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
              <wps:wsp>
                <wps:spPr><a:solidFill><a:srgbClr val="1B365D"/></a:solidFill></wps:spPr>
                <wps:txbx><w:txbxContent><w:p><w:r><w:t>AutoWhiteOnDarkBox</w:t></w:r></w:p></w:txbxContent></wps:txbx>
                <wps:bodyPr lIns="45720" rIns="45720" tIns="45720" bIns="45720"/>
              </wps:wsp>
            </a:graphicData></a:graphic>
          </wp:anchor>
        </w:drawing>
      </w:r>
      <w:r><w:t>InlineCarrierText</w:t></w:r>
    </w:p>
    {filler_paras}
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="280" w:lineRule="exact"/></w:pPr>
      <w:r>
        <w:drawing>
          <wp:anchor behindDoc="0" relativeHeight="300" distT="0" distB="0" distL="0" distR="76200">
            <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
            <wp:extent cx="1828800" cy="2743200"/>
            <wp:wrapSquare wrapText="right"/>
            <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <pic:pic><pic:blipFill><a:blip r:embed="rIdImg1"/></pic:blipFill></pic:pic>
            </a:graphicData></a:graphic>
          </wp:anchor>
        </w:drawing>
      </w:r>
      <w:r><w:t>MultiLineDeferredFloatParagraph spanning several lines of prose so that a tall paragraph-anchored float near the page bottom cleanly defers to the next page alongside its carrier without clipping off the bottom edge of page one.</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#
    );
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdImg1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/img1.png"/>
</Relationships>"#;

    let docx = build_test_docx_bytes(&[
        ("word/document.xml", doc_xml.as_bytes()),
        ("word/_rels/document.xml.rels", rels_xml.as_bytes()),
        ("word/media/img1.png", TINY_1X1_PNG),
    ]);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).unwrap();

    // 1. Rotated 90deg inline image must swap effective AABB (144x72 -> 72x144) while keeping orig dims.
    let BlockIR::Paragraph(first_p) = &ir.sections[0].blocks[0] else {
        panic!("expected first paragraph");
    };
    let rot_inline = first_p
        .inlines
        .iter()
        .find_map(|inl| match inl {
            InlineIR::InlineImage(img) => Some(img),
            _ => None,
        })
        .expect("expected inline image");
    assert!((rot_inline.rotation_deg - 90.0).abs() < 0.5);
    assert!((rot_inline.orig_width_pt - 144.0).abs() < 1.0);
    assert!((rot_inline.orig_height_pt - 72.0).abs() < 1.0);
    assert!(
        (rot_inline.width_pt - 72.0).abs() < 1.0 && (rot_inline.height_pt - 144.0).abs() < 1.0,
        "90deg rotated inline image must have swapped AABB, got {:.1}x{:.1}",
        rot_inline.width_pt,
        rot_inline.height_pt
    );

    // 2. Rotated anchored image carries 90deg rotation metadata.
    let rot_anchor = first_p
        .anchored_images
        .iter()
        .find(|a| a.rotation_deg > 1.0)
        .expect("expected rotated floating anchor");
    assert!((rot_anchor.rotation_deg - 90.0).abs() < 0.5);

    // 3. Dark-filled DrawingML textbox automatically flips default text color to white.
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    let dark_box_color = pag.pages[0]
        .fg_ops
        .iter()
        .chain(pag.pages[0].ops.iter())
        .find_map(|op| match op {
            super::paginator::DrawCmd::TextSegment { seg, .. }
                if seg.text.contains("AutoWhiteOnDarkBox") =>
            {
                Some((seg.style.color.r, seg.style.color.g, seg.style.color.b))
            }
            _ => None,
        });
    assert_eq!(
        dark_box_color,
        Some((255, 255, 255)),
        "dark textbox background must auto-contrast default text to white"
    );

    // 4. Multi-line overflowing paragraph float near bottom cleanly paginates onto page 2.
    assert!(pag.pages.len() >= 2, "overflowing paragraph float must spill onto page 2");

    let out = render_word_ir_to_pdf(ir, &CompileOptions::default(), 0.0).unwrap();
    assert_eq!(out.pages, pag.pages.len());
    assert!(out.pdf.starts_with(b"%PDF-1."));
}

#[test]
fn direct_m5_table_keepnext_chain_cached_grid_and_nested_tail_collapse() {
    let mut fillers = String::new();
    for i in 0..25 {
        fillers.push_str(&format!(
            r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="480" w:lineRule="exact"/></w:pPr><w:r><w:t>BodySpacer{i}</w:t></w:r></w:p>"#
        ));
    }
    let body = format!(
        r#"
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="9000" w:type="dxa"/>
        <w:tblLayout w:type="autofit"/>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="6000"/></w:tblGrid>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>GridColA</w:t></w:r></w:p></w:tc>
        <w:tc>
          <w:tcPr><w:tcW w:w="6000" w:type="dxa"/></w:tcPr>
          <w:tbl>
            <w:tblGrid><w:gridCol w:w="5000"/></w:tblGrid>
            <w:tr><w:tc><w:p><w:r><w:t>NestedCellText</w:t></w:r></w:p></w:tc></w:tr>
          </w:tbl>
          <w:p/>
        </w:tc>
      </w:tr>
    </w:tbl>
    {fillers}
    <w:tbl>
      <w:tblGrid><w:gridCol w:w="8000"/></w:tblGrid>
      <w:tr>
        <w:tc><w:p><w:pPr><w:keepNext/></w:pPr><w:r><w:t>KeepNextTableTailRow</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:p><w:r><w:t>ParagraphFollowingKeepNextTable</w:t></w:r></w:p>
    "#
    );
    let docx = minimal_docx(&body);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).unwrap();
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);

    // 1. Cached tblGrid column split (3000 dxa = 150pt) positions NestedCellText near left_margin + 150pt.
    let col_a_x = pag.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            super::paginator::DrawCmd::TextSegment { x, seg, .. } if seg.text.contains("GridColA") => Some(*x),
            _ => None,
        })
        .expect("GridColA must render");
    let nested_x = pag.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            super::paginator::DrawCmd::TextSegment { x, seg, .. }
                if seg.text.contains("NestedCellText") =>
            {
                Some(*x)
            }
            _ => None,
        })
        .expect("NestedCellText must render");
    assert!(
        (nested_x - col_a_x - 150.0).abs() < 20.0,
        "cached tblGrid col width (~150pt) must govern AutoFit table layout: col_a={col_a_x:.1}, nested={nested_x:.1}"
    );

    // 2. Table tail keepNext must keep the table row on the same page as the following paragraph.
    let page_of = |needle: &str| -> usize {
        pag.pages
            .iter()
            .position(|p| {
                p.ops.iter().any(|op| {
                    matches!(op, super::paginator::DrawCmd::TextSegment { seg, .. } if seg.text.contains(needle))
                })
            })
            .expect("needle must be rendered")
    };
    assert_eq!(
        page_of("KeepNextTableTailRow"),
        page_of("ParagraphFollowingKeepNextTable"),
        "table tail keepNext must stay with the following paragraph"
    );

    let out = render_word_ir_to_pdf(ir, &CompileOptions::default(), 0.0).unwrap();
    assert_eq!(out.pages, pag.pages.len());
    assert!(out.pdf.starts_with(b"%PDF-1."));
}

#[test]
fn direct_m5_cjk_docgrid_autospace_and_body_frame_wrapping() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr>
        <w:framePr w:dropCap="drop" w:lines="2" w:hSpace="120"/>
        <w:spacing w:before="0" w:after="0"/>
      </w:pPr>
      <w:r><w:rPr><w:sz w:val="64"/></w:rPr><w:t>A</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="280" w:lineRule="exact"/></w:pPr>
      <w:r><w:t>DropCapFollowerText wraps to the right of the dropped capital frame.</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0"/></w:pPr>
      <w:r>
        <w:rPr><w:rFonts w:ascii="Microsoft YaHei" w:eastAsia="Microsoft YaHei" w:hAnsi="Microsoft YaHei"/><w:sz w:val="21"/></w:rPr>
        <w:t>中文AutoSpace2026测试文本</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:r>
        <w:rPr><w:rFonts w:eastAsia="MS-PGothic"/><w:sz w:val="21"/></w:rPr>
        <w:t>日本語テスト文字列</w:t>
      </w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
      <w:docGrid w:type="lines" w:linePitch="360"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

    let docx = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).unwrap();
    let BlockIR::Paragraph(p_drop) = &ir.sections[0].blocks[0] else {
        panic!("expected dropCap paragraph");
    };
    let fp = p_drop.frame_pr.as_ref().expect("framePr must be extracted");
    assert_eq!(fp.drop_cap, DropCapKind::Drop);
    assert_eq!(fp.drop_cap_lines, 2);

    let BlockIR::Paragraph(p_cjk) = &ir.sections[0].blocks[2] else {
        panic!("expected CJK paragraph");
    };
    assert!(p_cjk.auto_space_de, "autoSpaceDE defaults to true in OOXML");
    assert!(p_cjk.auto_space_dn, "autoSpaceDN defaults to true in OOXML");

    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);

    // Body text following dropCap frame must be indented right of the left margin (72pt).
    let follower_x = pag.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            super::paginator::DrawCmd::TextSegment { x, seg, .. }
                if seg.text.contains("DropCapFollowerText") =>
            {
                Some(*x)
            }
            _ => None,
        })
        .expect("DropCapFollowerText must render");
    assert!(
        follower_x > 80.0,
        "body text next to dropCap frame must wrap right of the dropCap box, got x={follower_x:.1}"
    );

    let out = render_word_ir_to_pdf(ir, &CompileOptions::default(), 0.0).unwrap();
    assert_eq!(out.pages, 1);
    assert!(out.pdf.starts_with(b"%PDF-1."));
}

#[test]
fn direct_m5_omml_staircase_kerning_eq_numbering_partial_and_oversized_wrap() {
    let mut wide_terms = String::from(r#"<m:r><m:t>x</m:t></m:r>"#);
    for i in 1..=28 {
        wide_terms.push_str(&format!(r#"<m:r><m:t> + a_{i}</m:t></m:r>"#));
    }
    let body = format!(
        r#"
    <w:p>
      <m:oMathPara>
        <m:oMath>
          <m:sSub>
            <m:e><m:r><m:t>P</m:t></m:r></m:e>
            <m:sub><m:r><m:t>i</m:t></m:r></m:sub>
          </m:sSub>
          <m:r><m:t> = </m:t></m:r>
          <m:f>
            <m:num><m:r><m:t>&#x2202;u</m:t></m:r></m:num>
            <m:den><m:r><m:t>&#x2202;t</m:t></m:r></m:den>
          </m:f>
          <m:r><m:t> + </m:t></m:r>
          <m:limLow>
            <m:e><m:r><m:t>lim</m:t></m:r></m:e>
            <m:lim><m:r><m:t>n&#x2192;&#x221E;</m:t></m:r></m:lim>
          </m:limLow>
          <m:r><m:t>#(1)</m:t></m:r>
        </m:oMath>
      </m:oMathPara>
    </w:p>
    <w:p>
      <m:oMathPara>
        <m:oMath>{wide_terms}</m:oMath>
      </m:oMathPara>
    </w:p>
    "#
    );
    let docx = minimal_docx(&body);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).unwrap();
    assert!(
        !ir_contains_math(&ir),
        "all M5 OMML equations should extract to native InlineIR::Math without MathFallback"
    );
    let native_math_inlines = ir.sections[0]
        .blocks
        .iter()
        .filter_map(|b| match b {
            BlockIR::Paragraph(p) => Some(
                p.inlines
                    .iter()
                    .filter(|inl| matches!(inl, InlineIR::Math(_)))
                    .count(),
            ),
            _ => None,
        })
        .sum::<usize>();
    assert_eq!(
        native_math_inlines, 3,
        "expected 3 native OMML nodes: numbered equation + right-aligned #(1) label + wide equation"
    );

    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(mb.used_fallback_count(), 0, "all M5 OMML constructs must render natively");
    assert!(mb.native_math_count() >= 2);
    assert_eq!(pag.pages.len(), 1);

    // Every rendered math command must stay within reasonable page width bounds (oversized OMML wraps/scales).
    let page_w = pag.pages[0].width_pt;
    for op in &pag.pages[0].ops {
        if let super::paginator::DrawCmd::MathBox { x, math_id, .. } = op {
            if let Some(snip) = mb.get(*math_id) {
                assert!(
                    *x + snip.width_pt <= page_w + 2.0,
                    "math box must not overflow page width: x={x:.1}, w={:.1}, page_w={page_w:.1}",
                    snip.width_pt
                );
            }
        }
    }

    let engine = DirectLayoutEngine::new(EnvOptions::default());
    let out = engine
        .compile_docx_bytes_to_pdf(&docx, &CompileOptions::default())
        .expect("M5 native OMML compilation must succeed");
    assert!(!engine.typst_fallback_initialized());
    assert_eq!(out.pages, 1);
    assert!(out.pdf.starts_with(b"%PDF-1."));
}

#[test]
fn ruby_phonetic_guide_extracts_and_renders_natively() {
    let body = r#"<w:p>
      <w:r><w:t>最初に</w:t></w:r>
      <w:r><w:ruby>
        <w:rubyPr><w:rubyAlign w:val="center"/><w:hps w:val="12"/><w:hpsRaise w:val="16"/><w:hpsBaseText w:val="24"/><w:lid w:val="ja-JP"/></w:rubyPr>
        <w:rt><w:r><w:t>しゅうごうばしょ</w:t></w:r></w:rt>
        <w:rubyBase><w:r><w:t>集合場所</w:t></w:r></w:rubyBase>
      </w:ruby></w:r>
      <w:r><w:t>へ移動します。</w:t></w:r>
    </w:p>"#;
    let docx = minimal_docx(body);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).expect("extract ruby");
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    let ruby_count = p.inlines.iter().filter(|i| matches!(i, InlineIR::Ruby(_))).count();
    assert_eq!(ruby_count, 1, "expected 1 inline ruby node");

    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 1);
    let seg_texts: Vec<&str> = pag.pages[0]
        .ops
        .iter()
        .filter_map(|op| match op {
            super::paginator::DrawCmd::TextSegment { seg, .. } => Some(seg.text.as_str()),
            _ => None,
        })
        .collect();
    let joined = seg_texts.concat();
    assert!(joined.contains("集合場所"), "base ruby text missing: {joined}");
    assert!(joined.contains("しゅうごうばしょ"), "guide ruby text missing: {joined}");
}

#[test]
fn docgrid_snaps_atleast_above_pitch_and_empty_bidi_uses_latin_face_with_cs_size() {
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="BidiCell">
    <w:pPr><w:bidi/></w:pPr>
    <w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial" w:cs="David"/><w:sz w:val="20"/><w:szCs w:val="26"/></w:rPr>
  </w:style>
</w:styles>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:spacing w:line="560" w:lineRule="atLeast"/></w:pPr>
      <w:r><w:rPr><w:sz w:val="32"/><w:szCs w:val="32"/></w:rPr><w:t>测试文本</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:pStyle w:val="BidiCell"/></w:pPr>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr>
  </w:body>
</w:document>"#;
    let docx = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/styles.xml", styles_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).expect("extract docgrid/bidi");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph 0");
    };
    let lines = super::linebreak::layout_paragraph_lines(p0, 450.0, &ir.settings, &mut pool, &mut mb, None);
    assert_eq!(lines.len(), 1);
    assert!(
        (lines[0].height_pt - 31.2).abs() < 0.15,
        "atLeast 28pt on 15.6pt docGrid should snap up to 31.2pt, got {:.3}",
        lines[0].height_pt
    );

    let BlockIR::Paragraph(p1) = &ir.sections[0].blocks[1] else {
        panic!("expected paragraph 1");
    };
    assert!(
        p1.p_mark_style.requested_family.eq_ignore_ascii_case("Arial"),
        "empty bidi mark without explicit w:rtl should retain Latin face, got {}",
        p1.p_mark_style.requested_family
    );
    assert!(
        (p1.p_mark_style.size_pt - 13.0).abs() < 0.05,
        "empty bidi mark should adopt w:szCs (13pt), got {}",
        p1.p_mark_style.size_pt
    );
}

#[test]
fn balanced_multicolumn_with_footnotes_keeps_single_page_and_oversized_url_splits_inline() {
    let body = r#"<w:p><w:r><w:t>1</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r></w:p>
    <w:p><w:r><w:t>2</w:t></w:r></w:p>
    <w:p><w:r><w:t>3</w:t></w:r><w:r><w:footnoteReference w:id="2"/></w:r></w:p>
    <w:p><w:r><w:t>4</w:t></w:r></w:p>
    <w:p><w:r><w:t>5</w:t></w:r></w:p>
    <w:p><w:r><w:t>6</w:t></w:r></w:p>
    <w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1134" w:right="1134" w:bottom="1134" w:left="1134"/><w:cols w:num="3" w:space="400"/></w:sectPr></w:pPr></w:p>
    <w:p><w:r><w:t>“(</w:t></w:r><w:r><w:t>https://example.org/very/long/path/without/any/spaces/at/all/that/exceeds/the/entire/column/width/completely/document_v3.pdf</w:t></w:r></w:p>"#;
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    {body}
    <w:sectPr><w:type w:val="continuous"/><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1134" w:right="1134" w:bottom="1134" w:left="1134"/></w:sectPr>
  </w:body>
</w:document>"#
    );
    let fn_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:footnote>
  <w:footnote w:id="1"><w:p><w:r><w:t>First footnote.</w:t></w:r></w:p></w:footnote>
  <w:footnote w:id="2"><w:p><w:r><w:t>Second footnote.</w:t></w:r></w:p></w:footnote>
</w:footnotes>"#;
    let docx = build_test_docx(&[
        ("word/document.xml", &doc_xml),
        ("word/footnotes.xml", fn_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).expect("extract w2");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(
        pag.pages.len(),
        1,
        "balanced multi-column section with footnotes must remain on page 1"
    );

    let BlockIR::Paragraph(url_p) = &ir.sections[1].blocks[0] else {
        panic!("expected url paragraph");
    };
    let lines = super::linebreak::layout_paragraph_lines(url_p, 260.0, &ir.settings, &mut pool, &mut mb, None);
    assert!(lines.len() >= 2, "oversized URL should wrap across lines");
    let line0_text: String = lines[0]
        .items
        .iter()
        .filter_map(|(_, it)| match it {
            super::linebreak::PlacedInline::Text(s) => Some(s.text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        line0_text.starts_with("“(https://"),
        "opening punctuation should stay attached to split URL prefix on line 0, got {line0_text:?}"
    );
}

#[test]
fn embedded_newlines_in_wt_normalize_to_spaces_and_overflowed_first_line_indent_splits_single_char() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t xml:space="preserve">alpha
beta&#13;
gamma</w:t></w:r></w:p>
    <w:p><w:pPr><w:ind w:firstLine="720"/></w:pPr><w:r><w:t>ICCPR</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let docx = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).expect("extract w3");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);

    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph 0");
    };
    let lines0 = super::linebreak::layout_paragraph_lines(p0, 400.0, &ir.settings, &mut pool, &mut mb, None);
    assert_eq!(lines0.len(), 1, "literal CR/LF inside <w:t> must normalize to spaces without breaking lines");

    let BlockIR::Paragraph(p1) = &ir.sections[0].blocks[1] else {
        panic!("expected paragraph 1");
    };
    let lines1 = super::linebreak::layout_paragraph_lines(p1, 19.0, &ir.settings, &mut pool, &mut mb, None);
    assert!(lines1.len() >= 2, "overflowed firstLine indent in narrow cell must wrap");
    let first_txt: String = lines1[0]
        .items
        .iter()
        .filter_map(|(_, it)| match it {
            super::linebreak::PlacedInline::Text(s) => Some(s.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        first_txt, "I",
        "overflowed firstLine indent must emit a single character on line 0, got {first_txt:?}"
    );
}

#[test]
fn inline_nary_uses_compact_subsup_and_tblstyle_first_row_valign_inherits() {
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="table" w:styleId="GridHdrBottom">
    <w:tblStylePr w:type="firstRow">
      <w:tcPr><w:vAlign w:val="bottom"/></w:tcPr>
    </w:tblStylePr>
  </w:style>
</w:styles>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:body>
    <w:p>
      <w:r><w:t>Value </w:t></w:r>
      <m:oMath>
        <m:nary>
          <m:naryPr><m:chr m:val="∑"/><m:limLoc m:val="undOvr"/><m:grow m:val="1"/></m:naryPr>
          <m:sub><m:r><m:t>i</m:t></m:r></m:sub>
          <m:sup><m:r><m:t>n</m:t></m:r></m:sup>
          <m:e><m:r><m:t>x</m:t></m:r></m:e>
        </m:nary>
      </m:oMath>
    </w:p>
    <w:tbl>
      <w:tblPr><w:tblStyle w:val="GridHdrBottom"/><w:tblLook w:firstRow="1"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="3000"/></w:tblGrid>
      <w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc><w:p><w:r><w:t>Header</w:t></w:r></w:p></w:tc></w:tr>
      <w:tr><w:tc><w:p><w:r><w:t>Body</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="12"/></w:compat>
</w:settings>"#;
    let fn_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:footnote>
  <w:footnote w:type="continuationNotice" w:id="1"><w:p><w:pPr><w:bidi/></w:pPr></w:p></w:footnote>
</w:footnotes>"#;
    let docx = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/styles.xml", styles_xml),
        ("word/settings.xml", settings_xml),
        ("word/footnotes.xml", fn_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).expect("extract w3 math/tbl");
    assert!(
        ir.footnote_cont_notice_reserve_pt > 6.0,
        "compat<=14 bidi empty continuationNotice must reserve one paragraph height, got {:.2}",
        ir.footnote_cont_notice_reserve_pt
    );
    let BlockIR::Table(tbl) = &ir.sections[0].blocks[1] else {
        panic!("expected table block");
    };
    assert_eq!(tbl.rows[0].cells[0].v_align, CellVAlign::Bottom);
    assert_eq!(tbl.rows[1].cells[0].v_align, CellVAlign::Top);

    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let BlockIR::Paragraph(mp) = &ir.sections[0].blocks[0] else {
        panic!("expected math paragraph");
    };
    let lines = super::linebreak::layout_paragraph_lines(mp, 400.0, &ir.settings, &mut pool, &mut mb, None);
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].height_pt < 22.0,
        "inline n-ary with undOvr XML hint must render compact subSup, got line height {:.2}pt",
        lines[0].height_pt
    );
}

#[test]
fn table_autofit_span_transfer_legacy_hyphen_compact_tail_and_multispace_line_height() {
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:characterSpacingControl w:val="compressPunctuation"/>
  <w:compat>
    <w:useFELayout/>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="14"/>
  </w:compat>
</w:settings>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t xml:space="preserve">          </w:t></w:r>
      <w:r><w:rPr><w:sz w:val="8"/></w:rPr><w:t>+ IMQ</w:t></w:r>
    </w:p>
    <w:tbl>
      <w:tblPr><w:tblW w:w="5000" w:type="dxa"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="2200"/><w:gridCol w:w="800"/><w:gridCol w:w="800"/><w:gridCol w:w="1200"/></w:tblGrid>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="2200" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>urinary 1H-NMR study</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>Span</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/></w:tcPr><w:p><w:r><w:t>VeryLongUnwrappedColumnHeader</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:p><w:pPr><w:spacing/><w:rPr><w:lang w:val="en-US"/></w:rPr></w:pPr><w:r><w:rPr><w:lang w:val="en-US"/></w:rPr></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let docx = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/settings.xml", settings_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).expect("extract w4a");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);

    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph 0");
    };
    let lines0 = super::linebreak::layout_paragraph_lines(p0, 300.0, &ir.settings, &mut pool, &mut mb, None);
    assert_eq!(lines0.len(), 1);
    assert!(
        lines0[0].height_pt < 9.0,
        "oversized multi-space run must not inflate 4pt visible line box, got {:.2}pt",
        lines0[0].height_pt
    );

    let BlockIR::Table(tbl) = &ir.sections[0].blocks[1] else {
        panic!("expected table block");
    };
    let grid = super::table_layout::resolve_table_grid(tbl, 450.0, false, &ir.settings, &mut pool, &mut mb, None);
    assert!(
        grid.col_widths_pt[3] > 65.0 && grid.col_widths_pt[1] < 39.0,
        "span-only tracks must yield spare width to overflowing auto column, got {:?}",
        grid.col_widths_pt
    );

    let BlockIR::Paragraph(tail_p) = &ir.sections[0].blocks[2] else {
        panic!("expected trailing paragraph");
    };
    assert!(
        tail_p.is_compact_table_tail_candidate,
        "empty run-only paragraph with empty <w:spacing/> must qualify as compact table tail"
    );
}

#[test]
fn numid_zero_clears_hanging_neutral_fn_sep_and_pbb_collapse() {
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults>
    <w:rPrDefault><w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial"/><w:sz w:val="24"/></w:rPr></w:rPrDefault>
    <w:pPrDefault><w:pPr><w:spacing w:after="80"/></w:pPr></w:pPrDefault>
  </w:docDefaults>
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>
  <w:style w:type="paragraph" w:styleId="NumItem">
    <w:name w:val="NumItem"/>
    <w:pPr>
      <w:numPr><w:numId w:val="1"/></w:numPr>
      <w:ind w:left="720" w:hanging="720"/>
    </w:pPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="H1Break">
    <w:name w:val="H1Break"/>
    <w:basedOn w:val="Normal"/>
    <w:pPr>
      <w:pageBreakBefore/>
      <w:pBdr><w:top w:val="single" w:sz="4" w:space="6" w:color="808080"/></w:pBdr>
      <w:spacing w:before="480" w:after="120"/>
      <w:ind w:left="432" w:hanging="432"/>
    </w:pPr>
  </w:style>
</w:styles>"#;
    let numbering_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="0">
    <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:lvlJc w:val="left"/></w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
</w:numbering>"#;
    let footnotes_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1">
    <w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:separator/></w:r></w:p>
  </w:footnote>
  <w:footnote w:id="1"><w:p><w:r><w:t>Note text.</w:t></w:r></w:p></w:footnote>
</w:footnotes>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="12"/></w:compat>
</w:settings>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="NumItem"/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="0"/></w:numPr><w:ind w:left="720"/></w:pPr><w:r><w:t>Body text</w:t></w:r></w:p>
    <w:p><w:pPr><w:pStyle w:val="H1Break"/></w:pPr><w:r><w:t>Heading after break</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let docx = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/styles.xml", styles_xml),
        ("word/numbering.xml", numbering_xml),
        ("word/footnotes.xml", footnotes_xml),
        ("word/settings.xml", settings_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).expect("extract w4b1");
    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph 0");
    };
    assert!(
        p0.ind_first_line_pt.abs() < 0.05 && (p0.ind_left_pt - 36.0).abs() < 0.1,
        "direct numId=0 must clear inherited hanging indent while keeping left=36pt, got left={} first={}",
        p0.ind_left_pt,
        p0.ind_first_line_pt
    );
    assert!(
        ir.footnote_sep_height_pt < 17.5,
        "neutral after=0 line=240 footnote separator must use compact top clearance, got {:.2}pt",
        ir.footnote_sep_height_pt
    );
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paginated = super::paginator::paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(paginated.pages.len(), 2, "pageBreakBefore must start page 2");
    let top_rule = paginated.pages[1].ops.iter().find_map(|cmd| match cmd {
        super::paginator::DrawCmd::StrokeLine { x1, y1, .. } => Some((*x1, *y1)),
        _ => None,
    });
    assert!(
        top_rule.is_some_and(|(x1, y1)| (x1 - 72.0).abs() < 0.5 && y1 < 95.0),
        "pBdr top rule must align to hanging start (72pt) and collapse prior after=4pt, got {:?}",
        top_rule
    );
}

#[test]
fn multi_para_fn_sep_fittext_grid_override_nbsp_cluster_and_continuous_row_break() {
    let footnotes_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1">
    <w:p><w:r><w:separator/></w:r></w:p>
    <w:p/>
  </w:footnote>
  <w:footnote w:id="1"><w:p><w:r><w:t>Foot.</w:t></w:r></w:p></w:footnote>
</w:footnotes>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r>
        <w:rPr>
          <w:rFonts w:ascii="MS Mincho" w:eastAsia="MS Mincho"/>
          <w:spacing w:val="20"/>
          <w:sz w:val="20"/>
          <w:fitText w:val="1200" w:id="77"/>
        </w:rPr>
        <w:t>計画期間の開始前日</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:r><w:t xml:space="preserve">Ref.&#160;https://example.org/very/long/path/segment/alpha/beta/gamma/delta/epsilon</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="6000" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
      <w:docGrid w:type="linesAndChars" w:linePitch="360" w:charSpace="4096"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let docx = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/footnotes.xml", footnotes_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).expect("extract w4b2");
    assert!(
        ir.footnote_sep_height_pt > 24.0,
        "two-paragraph footnote separator must include trailing empty paragraph height, got {:.2}pt",
        ir.footnote_sep_height_pt
    );
    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected fitText paragraph");
    };
    let InlineIR::Text(ft_run) = &p0.inlines[0] else {
        panic!("expected text run");
    };
    assert!(
        ft_run.style.skip_doc_grid_char_delta
            && ft_run.style.tracking_pt.abs() < 0.01
            && ft_run.style.text_scale_pct < 100,
        "overlong fitText run must override spacing/docGrid and scale down, got skip={} track={} scale={}",
        ft_run.style.skip_doc_grid_char_delta,
        ft_run.style.tracking_pt,
        ft_run.style.text_scale_pct
    );
    let BlockIR::Paragraph(p1) = &ir.sections[0].blocks[1] else {
        panic!("expected NBSP URL paragraph");
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let lines = super::linebreak::layout_paragraph_lines(
        p1,
        156.0,
        &ir.settings,
        &mut pool,
        &mut mb,
        None,
    );
    assert!(
        lines.len() >= 2,
        "oversized NBSP-joined URL must wrap across lines, got {} lines",
        lines.len()
    );
    let first_line_text: String = lines[0]
        .items
        .iter()
        .filter_map(|(_, it)| match it {
            super::linebreak::PlacedInline::Text(seg) => Some(seg.text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        first_line_text.contains("https://"),
        "NBSP-joined oversized URL must emergency-split inline after Ref.+NBSP, got {first_line_text:?}"
    );
    assert_eq!(
        super::linebreak::canonical_east_asian_declared_font("カスタムゴシックW5"),
        Some("MS Gothic")
    );
}

#[test]
fn rtl_kashida_vector_bars_and_frame_yalign_and_row_tcmar_and_header_borders() {
    // 1. RTL justified Arabic paragraph with lowKashida emits vector KashidaBar items
    //    and renders a valid PDF via `DrawCmd::StretchedGlyph`.
    let kashida_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr>
        <w:bidi/>
        <w:jc w:val="lowKashida"/>
        <w:rPr><w:rFonts w:cs="Traditional Arabic"/><w:szCs w:val="28"/><w:rtl/></w:rPr>
      </w:pPr>
      <w:r>
        <w:rPr><w:rFonts w:cs="Traditional Arabic"/><w:szCs w:val="28"/><w:rtl/></w:rPr>
        <w:t>بسم الله الرحمن الرحيم والصلاة والسلام على أشرف المرسلين وعلى آله وصحبه أجمعين في كل وقت وحين وبعد فإن هذا النص العربي الطويل يستخدم للتأكد من تمديد الكشيدة المتجهة عند الضبط</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:framePr w:w="2400" w:yAlign="bottom"/>
      </w:pPr>
      <w:r><w:t>Bottom aligned frame</w:t></w:r>
    </w:p>
    <w:tbl>
      <w:tblPr>
        <w:tblLayout w:type="fixed"/>
        <w:tblCellMar>
          <w:top w:w="57" w:type="dxa"/>
          <w:bottom w:w="57" w:type="dxa"/>
        </w:tblCellMar>
      </w:tblPr>
      <w:tblGrid>
        <w:gridCol w:w="6"/>
        <w:gridCol w:w="2000"/>
        <w:gridCol w:w="4000"/>
      </w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr>
            <w:tcW w:w="6" w:type="dxa"/>
            <w:tcMar><w:top w:w="91" w:type="dxa"/><w:bottom w:w="91" w:type="dxa"/></w:tcMar>
          </w:tcPr>
          <w:p/>
        </w:tc>
        <w:tc>
          <w:tcPr>
            <w:tcW w:w="2000" w:type="dxa"/>
            <w:tcMar><w:top w:w="91" w:type="dxa"/><w:bottom w:w="91" w:type="dxa"/></w:tcMar>
          </w:tcPr>
          <w:p><w:r><w:t>Row label</w:t></w:r></w:p>
        </w:tc>
        <w:tc>
          <w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr>
          <w:p><w:r><w:t>Sibling cell inheriting row vertical tcMar</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let fn_ascii_sep = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1">
    <w:p>
      <w:pPr><w:bidi/><w:spacing w:after="80"/><w:rPr><w:sz w:val="16"/></w:rPr></w:pPr>
      <w:r><w:rPr><w:sz w:val="16"/></w:rPr><w:t>_________________</w:t></w:r>
    </w:p>
  </w:footnote>
</w:footnotes>"#;
    let fn_rtl_sep = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1">
    <w:p>
      <w:pPr><w:bidi/><w:spacing w:after="80"/><w:rPr><w:sz w:val="16"/></w:rPr></w:pPr>
      <w:r><w:rPr><w:sz w:val="16"/><w:rtl/></w:rPr><w:t>__________</w:t></w:r>
    </w:p>
  </w:footnote>
</w:footnotes>"#;

    let docx_ascii = build_test_docx(&[
        ("word/document.xml", kashida_xml),
        ("word/footnotes.xml", fn_ascii_sep),
    ]);
    let docx_rtl = build_test_docx(&[
        ("word/document.xml", kashida_xml),
        ("word/footnotes.xml", fn_rtl_sep),
    ]);
    let ir_ascii = extract_docx_bytes_to_ir(&docx_ascii, &CompileOptions::default()).expect("extract ascii");
    let ir_rtl = extract_docx_bytes_to_ir(&docx_rtl, &CompileOptions::default()).expect("extract rtl");
    assert!(
        ir_ascii.footnote_sep_height_pt > ir_rtl.footnote_sep_height_pt + 4.0,
        "ASCII underscore separator must add top clearance over RTL CS separator: ascii={:.2}pt rtl={:.2}pt",
        ir_ascii.footnote_sep_height_pt,
        ir_rtl.footnote_sep_height_pt
    );

    // Frame yAlign="bottom" with omitted vAnchor must default to AnchorRelV::Margin.
    let BlockIR::Paragraph(frame_p) = &ir_ascii.sections[0].blocks[1] else {
        panic!("expected framePr paragraph");
    };
    let fp = frame_p.frame_pr.expect("expected frame_pr");
    assert_eq!(fp.y_align, Some(CellVAlign::Bottom));
    assert_eq!(fp.v_anchor, AnchorRelV::Margin);

    // Narrow 6-twip (0.30pt) fixed column must not be inflated to a fallback width.
    let BlockIR::Table(tbl) = &ir_ascii.sections[0].blocks[2] else {
        panic!("expected table");
    };
    let mut pool = FontPool::new(&ir_ascii.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir_ascii.settings.compatibility_mode);
    let grid = super::table_layout::resolve_table_grid(
        tbl,
        450.0,
        false,
        &ir_ascii.settings,
        &mut pool,
        &mut mb,
        None,
    );
    assert!(
        grid.col_widths_pt[0] < 1.0,
        "valid 6-twip fixed gridCol must remain narrow, got {:.2}pt",
        grid.col_widths_pt[0]
    );

    // Verify yAlign="bottom" frame sits near the bottom margin and row-shared vertical tcMar applies.
    let paginated = paginate_document(&ir_ascii, &mut pool, &mut mb);
    let page_ops = paginated.pages[0]
        .bg_ops
        .iter()
        .chain(paginated.pages[0].ops.iter())
        .chain(paginated.pages[0].fg_ops.iter());
    let mut frame_y = None;
    let mut sibling_y = None;
    let mut label_y = None;
    for cmd in page_ops {
        if let super::paginator::DrawCmd::TextSegment { baseline_y, seg, .. } = cmd {
            if seg.text.contains("Bottom") && frame_y.is_none() {
                frame_y = Some(*baseline_y);
            }
            if seg.text.contains("Sibling") && sibling_y.is_none() {
                sibling_y = Some(*baseline_y);
            }
            if seg.text.contains("Row") && label_y.is_none() {
                label_y = Some(*baseline_y);
            }
        }
    }
    let frame_y = frame_y.expect("bottom-aligned frame text must be drawn");
    assert!(
        frame_y > 600.0,
        "yAlign=bottom frame must be positioned near the bottom margin, got y={frame_y:.2}pt"
    );
    let sibling_y = sibling_y.expect("sibling table cell text must be drawn");
    let label_y = label_y.expect("label table cell text must be drawn");
    assert!(
        (sibling_y - label_y).abs() < 0.2,
        "sibling cell without direct tcMar must inherit row shared top margin: label_y={label_y:.2}pt sibling_y={sibling_y:.2}pt"
    );

    // Direct-layout PDF build must succeed with Arabic kashida + frame yAlign + row tcMar sharing.
    let rendered = render_word_ir_to_pdf(ir_ascii, &CompileOptions::default(), 0.0)
        .expect("direct pdf with kashida/frame/table");
    assert!(rendered.pdf.starts_with(b"%PDF-"));
}

#[test]
fn omml_balance_padding_asterisk_sup_and_auto_table_grid_and_trailing_footnote_slot() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:body>
    <w:p>
      <w:r><w:t xml:space="preserve">Value </w:t></w:r>
      <m:oMath>
        <m:sSup>
          <m:e><m:r><m:t>ϕ</m:t></m:r></m:e>
          <m:sup><m:r><m:t>*</m:t></m:r></m:sup>
        </m:sSup>
      </m:oMath>
      <w:r><w:t xml:space="preserve"> end</w:t></w:r>
    </w:p>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="0" w:type="auto"/>
        <w:tblLayout w:type="fixed"/>
      </w:tblPr>
      <w:tblGrid>
        <w:gridCol w:w="9000"/>
        <w:gridCol w:w="9000"/>
      </w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr>
            <w:tcW w:w="2880" w:type="dxa"/>
            <w:tcMar><w:start w:w="30" w:type="dxa"/></w:tcMar>
          </w:tcPr>
          <w:p><w:r><w:t>Left</w:t></w:r></w:p>
        </w:tc>
        <w:tc>
          <w:tcPr>
            <w:tcW w:w="2880" w:type="dxa"/>
          </w:tcPr>
          <w:p><w:r><w:t>Right</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:p><w:r><w:t>Body</w:t></w:r></w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

    let settings_zh = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:themeFontLang w:val="en-US" w:eastAsia="zh-CN"/>
  <w:compat>
    <w:balanceSingleByteDoubleByteWidth/>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="14"/>
  </w:compat>
</w:settings>"#;

    let settings_plain = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:themeFontLang w:val="en-US"/>
</w:settings>"#;

    let docx_zh = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/settings.xml", settings_zh),
    ]);
    let docx_plain = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/settings.xml", settings_plain),
    ]);

    let ir_zh = extract_docx_bytes_to_ir(&docx_zh, &CompileOptions::default()).expect("extract zh");
    let ir_plain = extract_docx_bytes_to_ir(&docx_plain, &CompileOptions::default()).expect("extract plain");

    // Inline math boundary padding applies only under zh-* + balanceSingleByteDoubleByteWidth.
    let BlockIR::Paragraph(p_zh) = &ir_zh.sections[0].blocks[0] else {
        panic!("expected zh paragraph");
    };
    let m_zh = p_zh
        .inlines
        .iter()
        .find_map(|item| match item {
            InlineIR::Math(m) => Some(m),
            _ => None,
        })
        .expect("expected zh inline MathIR");
    let BlockIR::Paragraph(p_plain) = &ir_plain.sections[0].blocks[0] else {
        panic!("expected plain paragraph");
    };
    let m_plain = p_plain
        .inlines
        .iter()
        .find_map(|item| match item {
            InlineIR::Math(m) => Some(m),
            _ => None,
        })
        .expect("expected plain inline MathIR");
    assert!(
        (m_zh.left_pad_em - 0.25).abs() < 1e-6 && (m_zh.right_pad_em - 0.25).abs() < 1e-6,
        "zh balanceSingleByteDoubleByteWidth must add 0.25em boundary pads: l={} r={}",
        m_zh.left_pad_em,
        m_zh.right_pad_em
    );
    assert!(
        m_plain.left_pad_em.abs() < 1e-6 && m_plain.right_pad_em.abs() < 1e-6,
        "plain document must not add East Asian boundary pads: l={} r={}",
        m_plain.left_pad_em,
        m_plain.right_pad_em
    );

    // OMML superscript `*` normalizes to U+2217 and keeps compact simple-base height.
    let mut pool = FontPool::new(&ir_zh.embedded_fonts);
    let compiled = super::math_layout::layout_math_ir(m_plain, &mut pool).expect("layout math");
    let has_math_asterisk = compiled.prims.iter().any(|p| {
        matches!(p, super::math_fallback::MathVectorPrim::GlyphRun { text, .. } if text.contains('\u{2217}'))
    });
    assert!(has_math_asterisk, "ASCII '*' in OMML must normalize to U+2217 asterisk operator");
    assert!(
        compiled.height_pt < 16.0,
        "simple-base superscript must remain compact, got height={:.2}pt",
        compiled.height_pt
    );

    // Auto-width fixed table with oversized stale tblGrid must adopt explicit tcW widths,
    // and compat<=14 start-only first-cell tcMar must preserve default left overhang.
    let BlockIR::Table(tbl_zh) = &ir_zh.sections[0].blocks[1] else {
        panic!("expected table");
    };
    assert!(tbl_zh.legacy_start_only_left_overhang);
    let mut mb = MathFallbackBank::new_native(ir_zh.settings.compatibility_mode);
    let grid = super::table_layout::resolve_table_grid(
        tbl_zh,
        451.3,
        false,
        &ir_zh.settings,
        &mut pool,
        &mut mb,
        None,
    );
    assert!(
        (grid.col_widths_pt[0] - 144.0).abs() < 1.0 && (grid.col_widths_pt[1] - 144.0).abs() < 1.0,
        "auto-width fixed table must replace oversized stale tblGrid with explicit tcW: {:?}",
        grid.col_widths_pt
    );
    assert!(
        grid.table_x_offset_pt <= -5.0,
        "legacy start-only tcMar must retain default left overhang, got {:.2}pt",
        grid.table_x_offset_pt
    );

    // Styled empty document-final paragraph above an active footnote area must reserve its full
    // slot (leading + space_after) so final-page overflow matches MS Word.
    let make_fn_doc = |after_twips: u32| {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>
      <w:r><w:t>Line with footnote</w:t></w:r>
      <w:r><w:footnoteReference w:id="1"/></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:spacing w:before="200" w:after="{after_twips}" w:line="320" w:lineRule="auto"/>
        <w:jc w:val="center"/>
        <w:rPr><w:sz w:val="20"/></w:rPr>
      </w:pPr>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="2680"/>
      <w:pgMar w:top="720" w:right="720" w:bottom="720" w:left="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#
        )
    };
    let fn_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1">
    <w:p><w:r><w:separator/></w:r></w:p>
  </w:footnote>
  <w:footnote w:id="1">
    <w:p><w:r><w:t>Footnote body line.</w:t></w:r></w:p>
  </w:footnote>
</w:footnotes>"#;
    let doc_no_after = make_fn_doc(0);
    let doc_with_after = make_fn_doc(240);
    let docx_fn_fit = build_test_docx(&[
        ("word/document.xml", &doc_no_after),
        ("word/footnotes.xml", fn_xml),
    ]);
    let docx_fn_spill = build_test_docx(&[
        ("word/document.xml", &doc_with_after),
        ("word/footnotes.xml", fn_xml),
    ]);
    let ir_fn_fit = extract_docx_bytes_to_ir(&docx_fn_fit, &CompileOptions::default()).expect("extract fn fit");
    let ir_fn_spill = extract_docx_bytes_to_ir(&docx_fn_spill, &CompileOptions::default()).expect("extract fn spill");
    let BlockIR::Paragraph(last_p) = ir_fn_spill.sections[0].blocks.last().unwrap() else {
        panic!("expected trailing paragraph");
    };
    assert!(last_p.has_explicit_ppr);
    let mut fn_pool = FontPool::new(&ir_fn_spill.embedded_fonts);
    let mut fn_mb = MathFallbackBank::new_native(ir_fn_spill.settings.compatibility_mode);
    let paginated_fit = paginate_document(&ir_fn_fit, &mut fn_pool, &mut fn_mb);
    let paginated_spill = paginate_document(&ir_fn_spill, &mut fn_pool, &mut fn_mb);
    assert_eq!(paginated_fit.pages.len(), 1, "without space_after the trailing paragraph must fit on page 1");
    assert_eq!(
        paginated_spill.pages.len(),
        2,
        "styled empty trailing paragraph whose full slot exceeds room above footnotes must spill to page 2"
    );
}

#[test]
fn direct_all_markup_track_changes_table_bars_omml_and_comments_margin_pane() {
    use super::compile_docx_bytes_direct;
    use super::paginator::DrawCmd;
    use crate::{CommentsMode, RevisionsMode};

    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"
            xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">
  <w:body>
    <w:p>
      <w:r><w:t>Before </w:t></w:r>
      <w:ins w:id="1" w:author="Alice"><w:r><w:t>Inserted</w:t></w:r></w:ins>
      <w:del w:id="2" w:author="Alice"><w:r><w:delText>Deleted</w:delText></w:r></w:del>
      <w:moveFrom w:id="3" w:author="Bob"><w:r><w:delText>From</w:delText></w:r></w:moveFrom>
      <w:moveTo w:id="4" w:author="Bob"><w:r><w:t>To</w:t></w:r></w:moveTo>
    </w:p>
    <w:p>
      <w:r><w:t>Review </w:t></w:r>
      <w:commentRangeStart w:id="10"/>
      <w:r><w:t>commented span</w:t></w:r>
      <w:commentRangeEnd w:id="10"/>
      <w:r><w:commentReference w:id="10"/></w:r>
      <w:r><w:t> end.</w:t></w:r>
    </w:p>
    <w:p>
      <m:oMath>
        <m:r><w:ins w:id="5" w:author="Alice"><w:rPr><w:sz w:val="24"/></w:rPr><m:t>x</m:t></w:ins></m:r>
        <m:r><w:del w:id="6" w:author="Alice"><w:rPr><w:sz w:val="24"/></w:rPr><m:t>y</m:t></w:del></m:r>
      </m:oMath>
    </w:p>
    <w:tbl>
      <w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>
      <w:tr>
        <w:tc><w:tcPr><w:shd w:val="clear" w:fill="EEEEEE"/></w:tcPr>
          <w:p><w:ins w:id="7" w:author="Alice"><w:r><w:t>CellIns</w:t></w:r></w:ins></w:p>
        </w:tc>
        <w:tc><w:p><w:r><w:t>Plain</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:p><w:r><w:br w:type="page"/><w:t>Second page without anchors.</w:t></w:r></w:p>
    <w:sectPr>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

    let comments_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">
  <w:comment w:id="10" w:author="Alice Smith" w:initials="AS" w:date="2026-11-12T09:30:00Z">
    <w:p w14:paraId="AAAA0001"><w:r><w:t>Root review note.</w:t></w:r></w:p>
  </w:comment>
  <w:comment w:id="11" w:author="Bob Jones" w:initials="BJ" w:date="2026-11-12T10:00:00Z">
    <w:p w14:paraId="BBBB0002"><w:r><w:t>Reply confirmation.</w:t></w:r></w:p>
  </w:comment>
</w:comments>"#;

    let comments_ext_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w15:commentsEx xmlns:w15="http://schemas.microsoft.com/office/word/2012/wordml">
  <w15:commentEx w15:paraId="AAAA0001" w15:done="0"/>
  <w15:commentEx w15:paraId="BBBB0002" w15:paraIdParent="AAAA0001" w15:done="0"/>
</w15:commentsEx>"#;

    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/comments.xml", comments_xml),
        ("word/commentsExtended.xml", comments_ext_xml),
    ]);

    let markup_opts = CompileOptions {
        revisions: RevisionsMode::Markup,
        comments: CommentsMode::Margin,
        ..CompileOptions::default()
    };

    let ir = extract_docx_bytes_to_ir(&bytes, &markup_opts).expect("extract markup IR");
    assert!(ir.margin_comments.enabled());
    assert_eq!(ir.margin_comments.cards().len(), 2, "root + reply card expected");
    assert_eq!(ir.margin_comments.cards()[0].reply_tag, "1");
    assert_eq!(ir.margin_comments.cards()[1].reply_tag, "1R1");

    // Verify paragraph change bar, double_underline/double_strike, highlight, OMML rev, and table row bar.
    let BlockIR::Paragraph(ref p0) = ir.sections[0].blocks[0] else {
        panic!("expected paragraph 0");
    };
    assert!(p0.has_change_bar, "revised paragraph must carry change bar");
    assert!(p0.inlines.iter().any(|i| matches!(i, InlineIR::Text(t) if t.style.underline && !t.style.double_underline)));
    assert!(p0.inlines.iter().any(|i| matches!(i, InlineIR::Text(t) if t.style.strike && !t.style.double_strike)));
    assert!(p0.inlines.iter().any(|i| matches!(i, InlineIR::Text(t) if t.style.double_strike)));
    assert!(p0.inlines.iter().any(|i| matches!(i, InlineIR::Text(t) if t.style.double_underline)));

    let BlockIR::Paragraph(ref p1) = ir.sections[0].blocks[1] else {
        panic!("expected paragraph 1");
    };
    assert!(p1.inlines.iter().any(|i| matches!(i, InlineIR::ReviewAnchor(1))));
    assert!(p1.inlines.iter().any(|i| matches!(i, InlineIR::Text(t) if t.style.bg_color.is_some())));

    let BlockIR::Paragraph(ref p2) = ir.sections[0].blocks[2] else {
        panic!("expected paragraph 2 (OMML)");
    };
    assert!(p2.has_change_bar);
    let has_decorated_math = p2.inlines.iter().any(|i| match i {
        InlineIR::Math(m) => m.nodes.iter().any(|n| match n {
            super::math_layout::MathNode::Run(r) => r.underline || r.strike,
            _ => false,
        }),
        _ => false,
    });
    assert!(has_decorated_math, "OMML revision runs must retain underline/strike decorations");

    let BlockIR::Table(ref tbl) = ir.sections[0].blocks[3] else {
        panic!("expected table");
    };
    assert!(tbl.rows[0].has_change_bar, "revised body table row must carry change bar");

    // Paginate and verify review margin pane, cards, connectors, change bars, and 300-DPI scaling.
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paginated = paginate_document(&ir, &mut pool, &mut math_bank);
    assert_eq!(paginated.pages.len(), 2);

    // Both pages must open the review pane and share 300-DPI print transform.
    for (pi, page) in paginated.pages.iter().enumerate() {
        let tr = page.page_transform.expect("page must have review print transform");
        assert!(tr.scale > 0.7 && tr.scale < 0.8, "unexpected Letter review scale on page {pi}: {}", tr.scale);
        assert!(
            matches!(
                page.bg_ops.first(),
                Some(DrawCmd::FillRect { color: RgbColor { r: 0xF2, g: 0xF2, b: 0xF2 }, .. })
            ),
            "page {pi} must paint #F2F2F2 margin pane behind body"
        );
    }

    // Page 0 must render 2 rounded comment cards (root + reply) and dotted connectors.
    let p0_cards = paginated.pages[0]
        .fg_ops
        .iter()
        .filter(|c| matches!(c, DrawCmd::RoundedRect { .. }))
        .count();
    assert_eq!(p0_cards, 2, "expected 2 comment cards on page 1");
    let p0_dots = paginated.pages[0]
        .fg_ops
        .iter()
        .filter(|c| matches!(c, DrawCmd::StrokeLine { stroke: BorderStroke { dash: DashKind::Custom { .. }, .. }, .. }))
        .count();
    assert!(p0_dots >= 2, "expected dotted review connector lines");

    // Page 0 must have 0.75pt black change bars in the left margin covering paragraph, OMML, and
    // table row (adjacent paragraph/OMML bars merge into a continuous span across empty spacing).
    let change_bar_heights: Vec<f64> = paginated.pages[0]
        .ops
        .iter()
        .filter_map(|c| match c {
            DrawCmd::FillRect {
                x,
                w,
                h,
                color: RgbColor::BLACK,
                ..
            } if *x < 72.0 && (*w - 0.75).abs() < 1e-3 => Some(*h),
            _ => None,
        })
        .collect();
    let total_bar_h: f64 = change_bar_heights.iter().sum();
    assert!(
        change_bar_heights.len() >= 2 && total_bar_h >= 30.0,
        "expected change bars covering paragraph + math + table row, got count={} total_h={total_bar_h:.2}",
        change_bar_heights.len()
    );

    // End-to-end PDF export in direct-only mode succeeds cleanly.
    let out = compile_docx_bytes_direct(&bytes, &markup_opts).expect("render markup PDF");
    assert_eq!(out.pages, 2);
    assert!(out.pdf.starts_with(b"%PDF-"));

    // Clean Accept+Hide mode must keep pages at native 1:1 scale with zero margin pane or bars.
    let clean_ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("extract clean IR");
    assert!(!clean_ir.margin_comments.enabled());
    let mut clean_pool = FontPool::new(&clean_ir.embedded_fonts);
    let mut clean_mb = MathFallbackBank::new_native(clean_ir.settings.compatibility_mode);
    let clean_pag = paginate_document(&clean_ir, &mut clean_pool, &mut clean_mb);
    assert!(clean_pag.pages.iter().all(|p| p.page_transform.is_none()));
}

#[test]
fn direct_docdefaults_fallback_unnumbered_ref_and_lrpb_page_break() {
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults>
    <w:rPrDefault>
      <w:rPr>
        <w:rFonts w:ascii="'Custom Stack', serif" w:hAnsi="'Custom Stack', serif"/>
        <w:sz w:val="24"/>
      </w:rPr>
    </w:rPrDefault>
  </w:docDefaults>
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:name w:val="Normal"/>
  </w:style>
</w:styles>"#;

    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:bookmarkStart w:id="1" w:name="plain_target"/>
      <w:r><w:t>Unnumbered heading</w:t></w:r>
      <w:bookmarkEnd w:id="1"/>
    </w:p>
    <w:p>
      <w:r><w:t xml:space="preserve">Ref=</w:t></w:r>
      <w:r><w:fldChar w:fldCharType="begin"/></w:r>
      <w:r><w:instrText xml:space="preserve"> REF plain_target \r \h </w:instrText></w:r>
      <w:r><w:fldChar w:fldCharType="separate"/></w:r>
      <w:r><w:t>99</w:t></w:r>
      <w:r><w:fldChar w:fldCharType="end"/></w:r>
    </w:p>
    <w:p>
      <w:r><w:rPr><w:rtl/></w:rPr><w:t>שלום</w:t></w:r>
    </w:p>
    <w:p>
      <w:r><w:lastRenderedPageBreak/><w:br w:type="page"/></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/document.xml", doc_xml),
        ("word/styles.xml", styles_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("extract IR");

    let BlockIR::Paragraph(ref p0) = ir.sections[0].blocks[0] else {
        panic!("expected p0");
    };
    assert!(
        (p0.space_after_pt - 8.0).abs() < 0.05,
        "omitted pPrDefault must inherit Word 8pt Normal spacing, got {}",
        p0.space_after_pt
    );
    assert!(
        p0.p_mark_style.requested_family.eq_ignore_ascii_case("Cambria"),
        "quoted CSS font stack without fontTable must fall back to Cambria, got {}",
        p0.p_mark_style.requested_family
    );

    let BlockIR::Paragraph(ref p1) = ir.sections[0].blocks[1] else {
        panic!("expected p1");
    };
    let p1_text: String = p1
        .inlines
        .iter()
        .filter_map(|i| match i {
            InlineIR::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(p1_text, "Ref=0", "unnumbered REF \\r must resolve to 0");

    let BlockIR::Paragraph(ref p2) = ir.sections[0].blocks[2] else {
        panic!("expected p2");
    };
    let rtl_sz = p2
        .inlines
        .iter()
        .find_map(|i| match i {
            InlineIR::Text(t) => Some(t.style.size_pt),
            _ => None,
        })
        .expect("rtl run");
    assert!(
        (rtl_sz - 10.0).abs() < 0.05,
        "complex-script run without szCs must default to 10pt, got {rtl_sz}"
    );

    let BlockIR::Paragraph(ref p3) = ir.sections[0].blocks[3] else {
        panic!("expected p3");
    };
    assert!(p3.has_last_rendered_page_break);
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut math_bank);
    assert_eq!(pag.pages.len(), 2, "trailing bare page break with lastRenderedPageBreak must keep page 2");
}

#[test]
fn rtl_open_metrics_gutter_mirror_bare_math_centered_auto_and_cont_empty_sec() {
    // 1. RTL metric matching activates only on Open-font substitutes, never on native MS faces.
    assert!(
        super::rtl_metrics::profile("Traditional Arabic", "Noto Naskh Arabic").is_some(),
        "Open substitute face must enable RTL metric profile"
    );
    assert!(
        super::rtl_metrics::profile("Traditional Arabic", "Traditional Arabic").is_none(),
        "Native MS face must not activate RTL substitute profile"
    );
    assert!(
        super::rtl_metrics::profile("Calibri", "Segoe UI").is_none(),
        "Native Windows UI fallback must not activate Open substitute profile"
    );

    // 2. Bare `<m:oMath>` display promotion, gutter mirroring, centered auto-table overhang,
    //    contextualSpacing after a list item, and empty continuous section before nextPage.
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:body>
    <w:p>
      <m:oMath>
        <m:r><m:t>x</m:t></m:r>
        <m:r><m:t>=</m:t></m:r>
        <m:r><m:t>1</m:t></m:r>
      </m:oMath>
    </w:p>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="0" w:type="auto"/>
        <w:jc w:val="center"/>
        <w:tblCellMar>
          <w:left w:w="108" w:type="dxa"/>
          <w:right w:w="108" w:type="dxa"/>
        </w:tblCellMar>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="4680"/><w:gridCol w:w="4680"/></w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcW w:w="4680" w:type="dxa"/></w:tcPr>
          <w:p><w:r><w:t>Centered column one with long overflow text that exceeds narrow width</w:t></w:r></w:p>
        </w:tc>
        <w:tc>
          <w:tcPr><w:tcW w:w="4680" w:type="dxa"/></w:tcPr>
          <w:p><w:r><w:t>Centered column two with long overflow text that exceeds narrow width</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:p>
      <w:pPr><w:spacing w:before="200" w:after="200"/><w:contextualSpacing/></w:pPr>
      <w:r><w:t>Contextual item</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="240" w:after="80"/></w:pPr>
      <w:r><w:t>Following normal paragraph</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:sectPr>
          <w:type w:val="continuous"/>
          <w:pgSz w:w="12240" w:h="15840"/>
          <w:pgMar w:top="1440" w:right="1080" w:bottom="1440" w:left="1800" w:gutter="720"/>
        </w:sectPr>
      </w:pPr>
    </w:p>
    <w:p>
      <w:pPr>
        <w:sectPr>
          <w:type w:val="continuous"/>
          <w:pgSz w:w="12240" w:h="15840"/>
          <w:pgMar w:top="1440" w:right="1080" w:bottom="1440" w:left="1800" w:gutter="720"/>
          <w:cols w:num="2" w:space="432"/>
        </w:sectPr>
      </w:pPr>
    </w:p>
    <w:p><w:r><w:t>Next page section body</w:t></w:r></w:p>
    <w:sectPr>
      <w:type w:val="nextPage"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1080" w:bottom="1440" w:left="1800" w:gutter="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:evenAndOddHeaders/>
  <w:compat>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="14"/>
  </w:compat>
</w:settings>"#;

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/document.xml", doc_xml),
        ("word/settings.xml", settings_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("extract IR");

    assert!(
        (ir.sections[0].margins.gutter_pt - 36.0).abs() < 0.05,
        "gutter must extract as 36pt"
    );
    let BlockIR::Paragraph(ref p0) = ir.sections[0].blocks[0] else {
        panic!("expected p0");
    };
    assert_eq!(p0.align, ParaAlign::Center, "bare sole oMath must promote to centered display");
    let is_display_math = p0
        .inlines
        .iter()
        .any(|inl| matches!(inl, InlineIR::Math(m) if m.display));
    assert!(is_display_math, "bare sole oMath must set display=true");

    let BlockIR::Table(ref tbl) = ir.sections[0].blocks[1] else {
        panic!("expected table");
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    // When tcW == avail_w (468pt), compat<=14 centered auto table must not overhang past 468pt.
    let grid_full = super::table_layout::resolve_table_grid(
        tbl,
        468.0,
        false,
        &ir.settings,
        &mut pool,
        &mut math_bank,
        None,
    );
    assert!(
        (grid_full.total_width_pt - 468.0).abs() < 0.6,
        "centered auto table fitting avail_w must stay at 468pt, got {}",
        grid_full.total_width_pt
    );
    // When tcW (468pt) overflows a narrower column (220pt), compat<=14 centered autofit expands by first_l + last_r.
    let grid_narrow = super::table_layout::resolve_table_grid(
        tbl,
        220.0,
        false,
        &ir.settings,
        &mut pool,
        &mut math_bank,
        None,
    );
    assert!(
        grid_narrow.total_width_pt > 225.0,
        "centered auto table overflowing narrow column must expand by cell margins, got {}",
        grid_narrow.total_width_pt
    );

    let pag = paginate_document(&ir, &mut pool, &mut math_bank);
    assert_eq!(pag.pages.len(), 2, "empty continuous section before nextPage must not create a blank middle page");
}

#[test]
fn direct_open_rtl_kern_cjk_enclosed_and_wingdings3_metrics() {
    // 1. RTL profile matching and baseline optical shifts for Arabic/Hebrew Open substitutes.
    assert_eq!(super::rtl_metrics::profile("Simplified Arabic", "DejaVu Sans"), Some(0));
    assert_eq!(super::rtl_metrics::profile("Traditional Arabic", "DejaVu Sans"), Some(1));
    assert_eq!(super::rtl_metrics::profile("Arabic Typesetting", "DejaVu Sans"), Some(2));
    assert_eq!(super::rtl_metrics::profile("Sakkal Majalla", "DejaVu Sans"), Some(3));
    assert_eq!(super::rtl_metrics::profile("David", "Liberation Serif"), Some(4));
    assert_eq!(super::rtl_metrics::profile("Simplified Arabic", "Simplified Arabic"), None);

    let y_trad = super::rtl_metrics::optical_y_shift_em(
        Some(1),
        "Traditional Arabic",
        "DejaVu Sans",
        '\u{0628}',
        true,
    );
    assert!((y_trad - 0.04).abs() < 1e-6);
    let y_naskh = super::rtl_metrics::optical_y_shift_em(
        Some(8),
        "Times New Roman",
        "DejaVu Sans",
        '\u{0627}',
        false,
    );
    assert!((y_naskh - 0.13).abs() < 1e-6);

    // 2. Fullwidth enclosed parenthesized numerals and ideographic space match 1.0em in MS Mincho.
    let adv_enc = oxdocx_metrics::lookup_text_advance_em(
        "MS Mincho",
        "Liberation Serif",
        false,
        false,
        '\u{2474}',
    );
    assert!(
        adv_enc.is_some_and(|v| (v - 1.0).abs() < 0.05),
        "enclosed CJK numeral U+2474 must be 1.0em in MS Mincho, got {adv_enc:?}"
    );
    let adv_ideo_sp = oxdocx_metrics::lookup_text_advance_em(
        "MS Gothic",
        "Carlito",
        false,
        false,
        '\u{3000}',
    );
    assert!(
        adv_ideo_sp.is_some_and(|v| (v - 1.0).abs() < 0.05),
        "ideographic space U+3000 must be 1.0em in MS Gothic, got {adv_ideo_sp:?}"
    );

    // 3. Arabic contextual kerning table lookup yields a negative ligature delta for Simplified Arabic.
    assert!(
        !oxdocx_metrics::rtl_simplified_kern::ARABIC_KERN_BYTES.is_empty(),
        "Arabic contextual kerning table must be present"
    );
}

#[test]
fn header_table_with_cell_frame_pr_skips_flow_and_reserves_bottom_frame() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let hdr_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:tbl>
    <w:tblGrid><w:gridCol w:w="7000"/></w:tblGrid>
    <w:tr>
      <w:trPr><w:trHeight w:val="6000" w:hRule="exact"/></w:trPr>
      <w:tc>
        <w:p>
          <w:pPr>
            <w:framePr w:w="5000" w:h="2000" w:hRule="exact" w:wrap="auto"
                       w:vAnchor="page" w:hAnchor="page" w:x="1000" w:y="14200"/>
          </w:pPr>
          <w:r><w:t>Stamp</w:t></w:r>
        </w:p>
      </w:tc>
    </w:tr>
  </w:tbl>
  <w:p/>
</w:hdr>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:p><w:r><w:t>Body opening line</w:t></w:r></w:p>
    <w:sectPr>
      <w:headerReference w:type="default" r:id="rId1"/>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1134" w:right="567" w:bottom="1134" w:left="1276" w:header="284" w:footer="439"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
</Relationships>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/document.xml", doc_xml),
        ("word/_rels/document.xml.rels", rels_xml),
        ("word/header1.xml", hdr_xml),
        ("word/settings.xml", settings_xml),
    ]);

    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("extract IR");
    let hdr = ir.sections[0]
        .headers_footers
        .default_header
        .as_ref()
        .expect("default header");
    assert!(
        hdr.bottom_frame_reserve_pt > 120.0,
        "page-anchored wrapping frame near bottom must reserve bottom margin, got {}",
        hdr.bottom_frame_reserve_pt
    );
    let has_frame_tbl = hdr.blocks.iter().any(|b| match b {
        BlockIR::Table(t) => t.has_cell_frame_pr,
        _ => false,
    });
    assert!(has_frame_tbl, "table containing cell framePr must set has_cell_frame_pr");

    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut math_bank);
    assert_eq!(pag.pages.len(), 1, "cell-framePr header table must not push body onto page 2");
}

#[test]
fn missing_settings_preserves_zero_kerning_and_justified_right_tab_wraps_cleanly() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr>
        <w:jc w:val="both"/>
        <w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9920"/></w:tabs>
        <w:ind w:left="540"/>
      </w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="28"/></w:rPr>
        <w:t>1.1 Long section heading text designed to fill the available column width completely</w:t>
      </w:r>
      <w:r><w:tab/></w:r>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="28"/></w:rPr>
        <w:t>65</w:t>
      </w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1134" w:right="567" w:bottom="1134" w:left="1559"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes_no_settings = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/document.xml", doc_xml),
    ]);
    let ir_no = extract_docx_bytes_to_ir(&bytes_no_settings, &CompileOptions::default())
        .expect("extract IR without settings");
    let first_kern = match &ir_no.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => match &p.inlines[0] {
            InlineIR::Text(r) => r.style.kern_pt,
            _ => -1.0,
        },
        _ => -1.0,
    };
    assert_eq!(
        first_kern, 0.0,
        "package without word/settings.xml and without w:kern must keep kern_pt=0"
    );

    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
    let bytes_with = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/document.xml", doc_xml),
        ("word/settings.xml", settings_xml),
    ]);
    let ir_with = extract_docx_bytes_to_ir(&bytes_with, &CompileOptions::default())
        .expect("extract IR with settings");
    let with_kern = match &ir_with.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => match &p.inlines[0] {
            InlineIR::Text(r) => r.style.kern_pt,
            _ => -1.0,
        },
        _ => -1.0,
    };
    assert_eq!(with_kern, 0.0, "package with word/settings.xml and no w:kern keeps kern_pt=0");

    // Verify the justified TOC line wraps the right-tabbed page number onto a second line cleanly.
    let mut pool = FontPool::new(&ir_with.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir_with.settings.compatibility_mode);
    let para = match &ir_with.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => p,
        _ => unreachable!(),
    };
    let lines = super::linebreak::layout_paragraph_lines(
        para,
        489.0,
        &ir_with.settings,
        &mut pool,
        &mut math_bank,
        None,
    );
    assert!(
        lines.len() >= 2,
        "overflowing justified TOC entry must wrap right-tabbed page number onto next line, got {} lines",
        lines.len()
    );
}

#[test]
fn table_page_break_raised_run_theme_ea_priority_and_float_table_bottom_clearance() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="theme/theme1.xml"/>
</Relationships>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:themeFontLang w:val="en-US" w:eastAsia="ja-JP"/>
</w:settings>"#;
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults>
    <w:rPrDefault>
      <w:rPr>
        <w:rFonts w:asciiTheme="minorHAnsi" w:eastAsiaTheme="minorEastAsia" w:hAnsiTheme="minorHAnsi"/>
        <w:sz w:val="22"/>
      </w:rPr>
    </w:rPrDefault>
  </w:docDefaults>
</w:styles>"#;
    let theme_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="Office">
  <a:themeElements>
    <a:fontScheme name="Office">
      <a:majorFont>
        <a:latin typeface="Calibri Light"/>
        <a:ea typeface=""/>
        <a:cs typeface=""/>
        <a:font script="Jpan" typeface="Yu Gothic"/>
      </a:majorFont>
      <a:minorFont>
        <a:latin typeface="Calibri"/>
        <a:ea typeface=""/>
        <a:cs typeface=""/>
        <a:font script="Jpan" typeface="Yu Mincho"/>
        <a:font script="Hant" typeface="PMingLiU"/>
      </a:minorFont>
    </a:fontScheme>
  </a:themeElements>
</a:theme>"#;

    let mut rows_xml = String::new();
    for idx in 0..8 {
        rows_xml.push_str(&format!(
            r#"<w:tr><w:tc><w:tcPr><w:tcW w:w="5000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Row {idx}</w:t></w:r></w:p></w:tc></w:tr>"#
        ));
    }
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r><w:rPr><w:lang w:eastAsia="zh-TW"/></w:rPr><w:t>漢字</w:t></w:r>
    </w:p>
    <w:p>
      <w:r><w:rPr><w:position w:val="6"/></w:rPr><w:t>Raised text</w:t></w:r>
    </w:p>
    <w:tbl>
      <w:tblPr><w:tblW w:w="5000" w:type="dxa"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="5000"/></w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcW w:w="5000" w:type="dxa"/></w:tcPr>
          <w:p><w:r><w:br w:type="page"/><w:t>Cell text after page break</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:tbl>
      <w:tblPr>
        <w:tblpPr w:vertAnchor="text" w:horzAnchor="text" w:bottomFromText="720"/>
        <w:tblW w:w="5000" w:type="dxa"/>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="5000"/></w:tblGrid>
      {rows_xml}
    </w:tbl>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="3600"/>
      <w:pgMar w:top="720" w:right="720" w:bottom="720" w:left="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#
    );

    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/settings.xml", settings_xml),
        ("word/styles.xml", styles_xml),
        ("word/theme/theme1.xml", theme_xml),
        ("word/document.xml", &doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("extract IR");

    // 1. `themeFontLang="ja-JP"` takes priority over local `w:lang="zh-TW"` for `minorEastAsia`.
    let ea_fam = match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => match &p.inlines[0] {
            InlineIR::Text(r) => r.style.east_asia_family.clone(),
            _ => None,
        },
        _ => None,
    };
    assert_eq!(
        ea_fam.as_deref(),
        Some("Yu Mincho"),
        "themeFontLang ja-JP must govern minorEastAsia even when run carries zh-TW"
    );

    // 2. Raised run (`position_pt > 0`) shifts bottom edge up so line height expands by less than `position_pt`.
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let raised_para = match &ir.sections[0].blocks[1] {
        BlockIR::Paragraph(p) => p,
        _ => unreachable!(),
    };
    let raised_lines = super::linebreak::layout_paragraph_lines(
        raised_para,
        400.0,
        &ir.settings,
        &mut pool,
        &mut math_bank,
        None,
    );
    assert_eq!(raised_lines.len(), 1);
    let mut base_para = raised_para.clone();
    if let InlineIR::Text(ref mut r) = base_para.inlines[0] {
        r.style.position_pt = 0.0;
    }
    let base_lines = super::linebreak::layout_paragraph_lines(
        &base_para,
        400.0,
        &ir.settings,
        &mut pool,
        &mut math_bank,
        None,
    );
    let delta_h = raised_lines[0].height_pt - base_lines[0].height_pt;
    assert!(
        delta_h > 0.0 && delta_h < 3.0,
        "raised run (+3pt) should shrink descent before expanding line height, got delta={delta_h}"
    );

    // 3. Explicit `<w:br w:type="page"/>` inside a table cell does not emit a leading empty line.
    let cell_para = match &ir.sections[0].blocks[2] {
        BlockIR::Table(t) => match &t.rows[0].cells[0].blocks[0] {
            BlockIR::Paragraph(p) => p,
            _ => unreachable!(),
        },
        _ => unreachable!(),
    };
    let cell_lines = super::linebreak::layout_paragraph_lines(
        cell_para,
        240.0,
        &ir.settings,
        &mut pool,
        &mut math_bank,
        None,
    );
    assert_eq!(
        cell_lines.len(),
        1,
        "in-table page break must be ignored rather than adding a blank leading line"
    );

    // 4. Text-anchored floating table with `bottomFromText` splits cleanly across pages.
    let paginated = paginate_document(&ir, &mut pool, &mut math_bank);
    let page_count = paginated.pages.len();
    assert!(
        page_count >= 2,
        "floating table with large bottomFromText clearance on short page must paginate cleanly, got {page_count} pages"
    );
}

#[test]
fn missing_settings_doc_defaults_without_rpr_default_enables_default_kerning() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#;
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults>
    <w:pPrDefault><w:pPr/></w:pPrDefault>
  </w:docDefaults>
</w:styles>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Default template kerning check</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/styles.xml", styles_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("extract IR");
    let kern = match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => match &p.inlines[0] {
            InlineIR::Text(r) => r.style.kern_pt,
            _ => unreachable!(),
        },
        _ => unreachable!(),
    };
    assert!(
        (kern - 1.0).abs() < 1e-6,
        "missing settings.xml with docDefaults lacking rPrDefault must activate 1pt kerning, got {kern}"
    );
}

#[test]
fn omath_para_trailing_line_break_and_ctrlpr_size_ignored() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:body>
    <w:p>
      <m:oMathPara>
        <m:oMath>
          <m:groupChr>
            <m:groupChrPr>
              <m:chr m:val="⏟"/>
              <m:ctrlPr><w:rPr><w:sz w:val="20"/></w:rPr></m:ctrlPr>
            </m:groupChrPr>
            <m:e><m:r><w:rPr><w:sz w:val="28"/></w:rPr><m:t>x+y</m:t></m:r></m:e>
          </m:groupChr>
        </m:oMath>
      </m:oMathPara>
      <w:r><w:br/></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("extract IR");
    let para = match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => p,
        _ => unreachable!(),
    };
    let has_line_break = para
        .inlines
        .iter()
        .any(|inl| matches!(inl, InlineIR::LineBreak | InlineIR::StyledLineBreak(_)));
    assert!(
        has_line_break,
        "trailing <w:br/> after paragraph-tail <m:oMathPara> must emit InlineIR::LineBreak"
    );
    let math_ir = para.inlines.iter().find_map(|inl| match inl {
        InlineIR::Math(m) => Some(m),
        _ => None,
    }).expect("math inline");
    assert!(
        (math_ir.size_pt - 14.0).abs() < 1e-6,
        "ctrlPr 10pt size must not shrink 14pt base math run: got size_pt={}",
        math_ir.size_pt
    );
}

#[test]
fn legacy_fe_justified_ascii_punctuation_overhang_keeps_line_compact() {
    let make_doc = |compat: u32| {
        let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
        let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
</Relationships>"#;
        let settings_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat>
    <w:useFELayout/>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="{compat}"/>
  </w:compat>
</w:settings>"#
        );
        let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:jc w:val="both"/><w:overflowPunct w:val="1"/></w:pPr>
      <w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>Alphabetical punctuation. Next</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>
  </w:body>
</w:document>"#;
        build_test_docx(&[
            ("_rels/.rels", root_rels),
            ("word/_rels/document.xml.rels", doc_rels),
            ("word/settings.xml", &settings_xml),
            ("word/document.xml", doc_xml),
        ])
    };
    let ir12 = extract_docx_bytes_to_ir(&make_doc(12), &CompileOptions::default()).expect("ir12");
    let ir15 = extract_docx_bytes_to_ir(&make_doc(15), &CompileOptions::default()).expect("ir15");
    let mut pool = FontPool::new(&ir12.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(12);
    let p12 = match &ir12.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => p,
        _ => unreachable!(),
    };
    let p15 = match &ir15.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => p,
        _ => unreachable!(),
    };
    // Measure exact width of "Alpha beta gamma delta." on a wide line (excluding the trailing space before "Next").
    let probe = super::linebreak::layout_paragraph_lines(p12, 500.0, &ir12.settings, &mut pool, &mut math_bank, None);
    let mut prefix_w = 0.0f64;
    for (x, item) in &probe[0].items {
        if let super::linebreak::PlacedInline::Text(seg) = item {
            if seg.text.contains("Next") {
                break;
            }
            if !seg.text.trim().is_empty() {
                prefix_w = *x + seg.width_pt;
            }
        }
    }
    // Width 1.8pt narrower than "Alphabetical punctuation.": exceeds compat=15 single-space shrink (~0.75pt)
    // while remaining within the trailing period overhang (~3.0pt) allowed by compat<=12 + useFELayout.
    let tight_w = prefix_w - 1.8;
    let lines12 = super::linebreak::layout_paragraph_lines(p12, tight_w, &ir12.settings, &mut pool, &mut math_bank, None);
    let lines15 = super::linebreak::layout_paragraph_lines(p15, tight_w, &ir15.settings, &mut pool, &mut math_bank, None);
    let first_line_text = |line: &super::linebreak::LaidOutLine| -> String {
        line.items.iter().filter_map(|(_, it)| match it {
            super::linebreak::PlacedInline::Text(seg) => Some(seg.text.as_str()),
            _ => None,
        }).collect::<String>()
    };
    assert!(
        first_line_text(&lines12[0]).contains("punctuation."),
        "compat<=12 + useFELayout + overflowPunct must allow trailing period overhang, line1={:?}",
        first_line_text(&lines12[0])
    );
    assert!(
        !first_line_text(&lines15[0]).contains("punctuation."),
        "compat=15 must not use legacy ASCII period overhang, line1={:?}",
        first_line_text(&lines15[0])
    );
}

#[test]
fn table_all_pct_grid_fallback_and_legacy_pct_overhang() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
</Relationships>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="14"/>
  </w:compat>
</w:settings>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="5000" w:type="pct"/>
        <w:tblCellMar>
          <w:left w:w="108" w:type="dxa"/>
          <w:right w:w="108" w:type="dxa"/>
        </w:tblCellMar>
      </w:tblPr>
      <w:tblGrid>
        <w:gridCol w:w="3216"/>
        <w:gridCol w:w="5000"/>
      </w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcW w:w="500" w:type="pct"/></w:tcPr>
          <w:p><w:r><w:t>Superlongunbreakabletoken</w:t></w:r></w:p>
        </w:tc>
        <w:tc>
          <w:tcPr><w:tcW w:w="4500" w:type="pct"/></w:tcPr>
          <w:p><w:r><w:t>Short</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1953" w:bottom="1440" w:left="1953"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/settings.xml", settings_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let tbl = match &ir.sections[0].blocks[0] {
        BlockIR::Table(t) => t,
        _ => unreachable!(),
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(14);
    let avail_w = 400.0;
    let grid = super::table_layout::resolve_table_grid(
        tbl,
        avail_w,
        false,
        &ir.settings,
        &mut pool,
        &mut math_bank,
        None,
    );
    // 1. Legacy compat=14 100% pct table includes left+right cell margin overhang (2 * 5.4pt = 10.8pt).
    assert!(
        grid.total_width_pt > avail_w + 8.0,
        "compat<=14 100% pct table must include cell-margin overhang, got total_w={}",
        grid.total_width_pt
    );
    // 2. Column 0 uses tblGrid (~150pt) rather than 10% pct (~40pt) when tblGrid reduces content deficit.
    assert!(
        grid.col_widths_pt[0] > 120.0,
        "all_pct table must fall back to matching tblGrid when pct widths underfit content, got col0={}",
        grid.col_widths_pt[0]
    );
}

#[test]
fn cell_hidemark_and_contextual_spacing_table_boundaries() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#;
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="CompactRow">
    <w:name w:val="CompactRow"/>
    <w:pPr>
      <w:spacing w:after="240"/>
      <w:contextualSpacing/>
    </w:pPr>
  </w:style>
</w:styles>"#;
    let make_doc = |next_row_style: &str, hide_mark: bool| {
        let hm = if hide_mark { "<w:hideMark/>" } else { "" };
        let doc_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr><w:tblW w:w="5000" w:type="dxa"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="5000"/></w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcW w:w="5000" w:type="dxa"/>{hm}</w:tcPr>
          <w:p><w:pPr><w:pStyle w:val="CompactRow"/></w:pPr><w:r><w:t>Row 1</w:t></w:r></w:p>
          <w:p><w:pPr><w:pStyle w:val="CompactRow"/></w:pPr></w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcW w:w="5000" w:type="dxa"/></w:tcPr>
          <w:p><w:pPr>{next_row_style}</w:pPr><w:r><w:t>RowTwo</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>
  </w:body>
</w:document>"#
        );
        build_test_docx(&[
            ("_rels/.rels", root_rels),
            ("word/_rels/document.xml.rels", doc_rels),
            ("word/styles.xml", styles_xml),
            ("word/document.xml", &doc_xml),
        ])
    };
    let measure_row2_y = |bytes: &[u8]| -> f64 {
        let ir = extract_docx_bytes_to_ir(bytes, &CompileOptions::default()).expect("ir");
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let paginated = paginate_document(&ir, &mut pool, &mut math_bank);
        paginated.pages[0]
            .ops
            .iter()
            .find_map(|op| match op {
                super::paginator::DrawCmd::TextSegment { baseline_y, seg, .. }
                    if seg.text.contains("RowTwo") =>
                {
                    Some(*baseline_y)
                }
                _ => None,
            })
            .expect("Row 2 text run")
    };
    let y_same_hm = measure_row2_y(&make_doc(r#"<w:pStyle w:val="CompactRow"/>"#, true));
    let y_same_no_hm = measure_row2_y(&make_doc(r#"<w:pStyle w:val="CompactRow"/>"#, false));
    let y_diff_hm = measure_row2_y(&make_doc("", true));
    assert!(
        y_same_no_hm > y_same_hm + 8.0,
        "hideMark must suppress trailing empty paragraph height: with={y_same_hm}, without={y_same_no_hm}"
    );
    assert!(
        y_diff_hm > y_same_hm + 10.0,
        "contextualSpacing must preserve cell trailing space_after when next row has a different style: diff={y_diff_hm} vs same={y_same_hm}"
    );
}

#[test]
fn bare_column_break_with_keep_next_does_not_skip_column() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Column one line one</w:t></w:r></w:p>
    <w:p><w:r><w:t>Column one line two</w:t></w:r></w:p>
    <w:p><w:r><w:t>Column one line three</w:t></w:r></w:p>
    <w:p><w:r><w:t>Column one line four</w:t></w:r></w:p>
    <w:p>
      <w:pPr><w:keepNext/><w:keepLines/></w:pPr>
      <w:r><w:br w:type="column"/><w:t>HeadingTwo</w:t></w:r>
    </w:p>
    <w:p><w:r><w:t>Column two body</w:t></w:r></w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="3600"/>
      <w:pgMar w:top="720" w:right="720" w:bottom="720" w:left="720"/>
      <w:cols w:num="3" w:space="360"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paginated = paginate_document(&ir, &mut pool, &mut math_bank);
    assert_eq!(paginated.pages.len(), 1, "three-column page with one column break must stay on 1 page");
    let heading_x = paginated.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            super::paginator::DrawCmd::TextSegment { x, seg, .. }
                if seg.text.contains("HeadingTwo") =>
            {
                Some(*x)
            }
            _ => None,
        })
        .expect("Column two heading");
    // Column 1 starts at x=36, column 2 around x=204, column 3 around x=372.
    assert!(
        heading_x > 160.0 && heading_x < 320.0,
        "bare column break with keepNext must land in column 2, not skip to column 3 (x={heading_x})"
    );
}

#[test]
fn tight_wrap_polygon_extracted_and_effect_extent_suppressed() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
  <w:body>
    <w:p>
      <w:r>
        <w:drawing>
          <wp:anchor distT="0" distB="0" distL="114300" distR="114300" simplePos="0" relativeHeight="1" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
            <wp:simplePos x="0" y="0"/>
            <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
            <wp:extent cx="1828800" cy="1828800"/>
            <wp:effectExtent l="127000" t="127000" r="127000" b="127000"/>
            <wp:wrapTight wrapText="bothSides">
              <wp:wrapPolygon edited="0">
                <wp:start x="10800" y="0"/>
                <wp:lineTo x="21600" y="10800"/>
                <wp:lineTo x="10800" y="21600"/>
                <wp:lineTo x="0" y="10800"/>
                <wp:lineTo x="10800" y="0"/>
              </wp:wrapPolygon>
            </wp:wrapTight>
            <wp:docPr id="1" name="DiamondBox"/>
            <a:graphic>
              <a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
                <wps:wsp>
                  <wps:spPr><a:prstGeom prst="diamond"><a:avLst/></a:prstGeom></wps:spPr>
                  <wps:txbx><w:txbxContent><w:p><w:r><w:t>Box</w:t></w:r></w:p></w:txbxContent></wps:txbx>
                </wps:wsp>
              </a:graphicData>
            </a:graphic>
          </wp:anchor>
        </w:drawing>
      </w:r>
      <w:r><w:t>Body text wrapping around diamond polygon</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let para = match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => p,
        _ => unreachable!(),
    };
    assert_eq!(para.anchored_textboxes.len(), 1);
    let tb = &para.anchored_textboxes[0];
    assert!(matches!(tb.wrap_mode, WrapMode::Tight(_)));
    assert!(
        tb.wrap_polygon.len() >= 4,
        "diamond wrapPolygon must be preserved, got {} points",
        tb.wrap_polygon.len()
    );
    assert!(
        (tb.dist_left_pt - 9.0).abs() < 0.2 && (tb.dist_top_pt - 0.0).abs() < 0.2,
        "tight wrap must not inflate dist_* by effectExtent (got l={}, t={})",
        tb.dist_left_pt,
        tb.dist_top_pt
    );
}

#[test]
fn japanese_balance_tracking_and_dengxian_off_grid_line_height() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
</Relationships>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:themeFontLang w:val="en-US" w:eastAsia="ja-JP"/>
  <w:compat>
    <w:balanceSingleByteDoubleByteWidth/>
  </w:compat>
</w:settings>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r>
        <w:rPr><w:rFonts w:eastAsia="MS Mincho"/><w:spacing w:val="40"/><w:sz w:val="20"/></w:rPr>
        <w:t>日本語テスト</w:t>
      </w:r>
      <w:r>
        <w:rPr><w:rFonts w:eastAsia="MS Mincho"/><w:spacing w:val="40"/><w:fitText w:val="1200" w:id="1"/><w:sz w:val="20"/></w:rPr>
        <w:t>調整</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:pPr><w:snapToGrid w:val="0"/></w:pPr>
      <w:r>
        <w:rPr><w:rFonts w:ascii="DengXian" w:eastAsia="DengXian" w:hAnsi="DengXian"/><w:sz w:val="20"/></w:rPr>
        <w:t>中文测试段落</w:t>
      </w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/settings.xml", settings_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let p0 = match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => p,
        _ => unreachable!(),
    };
    let r0_extra = match &p0.inlines[0] {
        InlineIR::Text(r) => r.style.cjk_extra_tracking_pt,
        _ => unreachable!(),
    };
    let r1_extra = match &p0.inlines[1] {
        InlineIR::Text(r) => r.style.cjk_extra_tracking_pt,
        _ => unreachable!(),
    };
    assert!(
        (r0_extra - 2.0).abs() < 1e-6,
        "balanceSingleByteDoubleByteWidth must add extra 1x tracking for full-width Japanese runs, got {r0_extra}"
    );
    assert!(
        r1_extra.abs() < 1e-6,
        "fitText runs must clear cjk_extra_tracking_pt so fit width is respected, got {r1_extra}"
    );

    let p1 = match &ir.sections[0].blocks[1] {
        BlockIR::Paragraph(p) => p,
        _ => unreachable!(),
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let lines = super::linebreak::layout_paragraph_lines(
        p1,
        400.0,
        &ir.settings,
        &mut pool,
        &mut math_bank,
        None,
    );
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].height_pt > 13.0,
        "off-grid DengXian 10pt must use ~1.3x single line height (>13pt), got {}",
        lines[0].height_pt
    );
}

#[test]
fn courier_hollow_bullet_does_not_inflate_calibri_line_and_keep_next_row_stays_intact() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/>
</Relationships>"#;
    let num_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="0">
    <w:lvl w:ilvl="0">
      <w:numFmt w:val="bullet"/>
      <w:lvlText w:val="o"/>
      <w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/></w:rPr>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
</w:numbering>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="22"/></w:rPr></w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="22"/></w:rPr><w:t>Bullet item text</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="22"/></w:rPr></w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="22"/></w:rPr><w:t>Plain item text</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/numbering.xml", num_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let p_bullet = match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => p,
        _ => unreachable!(),
    };
    let p_plain = match &ir.sections[0].blocks[1] {
        BlockIR::Paragraph(p) => p,
        _ => unreachable!(),
    };
    let l_b = super::linebreak::layout_paragraph_lines(p_bullet, 400.0, &ir.settings, &mut pool, &mut math_bank, None);
    let l_p = super::linebreak::layout_paragraph_lines(p_plain, 400.0, &ir.settings, &mut pool, &mut math_bank, None);
    assert!(
        (l_b[0].height_pt - l_p[0].height_pt).abs() < 0.05,
        "Courier New 'o' bullet must not inflate Calibri line height (bullet={}, plain={})",
        l_b[0].height_pt,
        l_p[0].height_pt
    );
}

#[test]
fn zwnj_stays_attached_to_arabic_shaping_piece() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
  <w:body>\
    <w:p><w:r><w:rPr><w:rFonts w:ascii=\"Times New Roman\" w:cs=\"Traditional Arabic\"/><w:rtl/></w:rPr><w:t>\u{0645}\u{0646}\u{200C}\u{0644}\u{0643}\u{0645}</w:t></w:r></w:p>\
    <w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/></w:sectPr>\
  </w:body>\
</w:document>";
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let st = match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => match &p.inlines[0] {
            InlineIR::Text(r) => r.style.clone(),
            _ => unreachable!(),
        },
        _ => unreachable!(),
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let segs = super::shaper::shape_text_run(
        &mut pool,
        "\u{0645}\u{0646}\u{200C}\u{0644}\u{0643}\u{0645}",
        &st,
        true,
    );
    assert_eq!(
        segs.len(),
        1,
        "ZWNJ inside Arabic text must stay on the active Arabic face rather than splitting onto Latin"
    );
}

#[test]
fn inline_image_run_position_offsets_baseline_and_line_box() {
    let png_1x1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
        0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
        0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78,
        0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
        0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdImg" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/img1.png"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
  <w:body>
    <w:p>
      <w:r><w:t>Eq </w:t></w:r>
      <w:r>
        <w:rPr><w:position w:val="-14"/></w:rPr>
        <w:drawing>
          <wp:inline>
            <wp:extent cx="254000" cy="254000"/>
            <wp:docPr id="1" name="Eq"/>
            <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <pic:pic><pic:nvPicPr><pic:cNvPr id="1" name="Eq"/><pic:cNvPicPr/></pic:nvPicPr>
                <pic:blipFill><a:blip r:embed="rIdImg"/></pic:blipFill>
                <pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="254000" cy="254000"/></a:xfrm></pic:spPr>
              </pic:pic>
            </a:graphicData></a:graphic>
          </wp:inline>
        </w:drawing>
      </w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx_raw(&[
        ("_rels/.rels", root_rels.as_bytes()),
        ("word/_rels/document.xml.rels", doc_rels.as_bytes()),
        ("word/document.xml", doc_xml.as_bytes()),
        ("word/media/img1.png", png_1x1),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let para = match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => p,
        _ => unreachable!(),
    };
    let img = para
        .inlines
        .iter()
        .find_map(|inl| match inl {
            InlineIR::InlineImage(im) => Some(im),
            _ => None,
        })
        .expect("inline image");
    assert!(
        (img.position_pt - (-7.0)).abs() < 1e-6,
        "w:position=-14 half-points must map to -7.0pt, got {}",
        img.position_pt
    );
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let lines = super::linebreak::layout_paragraph_lines(
        para,
        400.0,
        &ir.settings,
        &mut pool,
        &mut math_bank,
        None,
    );
    assert!(
        lines[0].max_descent_pt >= 6.9,
        "lowered inline image must extend line descent to at least 7pt, got {}",
        lines[0].max_descent_pt
    );
}

#[test]
fn dont_use_html_autospacing_sums_list_auto_spacing_in_direct_layout() {
    let build = |with_compat: bool| {
        let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
        let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
</Relationships>"#;
        let num_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="0"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl></w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
</w:numbering>"#;
        let settings_xml = if with_compat {
            r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:compat><w:doNotUseHTMLParagraphAutoSpacing/></w:compat></w:settings>"#
        } else {
            r#"<?xml version="1.0" encoding="UTF-8"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#
        };
        let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr><w:spacing w:beforeAutospacing="1" w:afterAutospacing="1" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:t>First item</w:t></w:r></w:p>
    <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr><w:spacing w:beforeAutospacing="1" w:afterAutospacing="1" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:t>Second item</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
        let bytes = build_test_docx(&[
            ("_rels/.rels", root_rels),
            ("word/_rels/document.xml.rels", doc_rels),
            ("word/numbering.xml", num_xml),
            ("word/settings.xml", settings_xml),
            ("word/document.xml", doc_xml),
        ]);
        let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let pag = paginate_document(&ir, &mut pool, &mut math_bank);
        let ys: Vec<f64> = pag.pages[0]
            .ops
            .iter()
            .filter_map(|cmd| match cmd {
                DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("item") => {
                    Some(*baseline_y)
                }
                _ => None,
            })
            .collect();
        assert_eq!(ys.len(), 2);
        ys[1] - ys[0]
    };
    let html_gap = build(false);
    let legacy_gap = build(true);
    assert!(
        legacy_gap > html_gap + 8.0,
        "doNotUseHTMLParagraphAutoSpacing must preserve and sum auto spacing between list items (legacy={legacy_gap:.2}, html={html_gap:.2})"
    );
}

#[test]
fn header_cell_frame_pr_table_renders_at_frame_coords_without_inflating_header() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdH1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
  <Relationship Id="rIdF1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer" Target="footer1.xml"/>
</Relationships>"#;
    let hdr_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:tbl>
    <w:tblGrid><w:gridCol w:w="2400"/></w:tblGrid>
    <w:tr><w:trPr><w:trHeight w:val="600" w:hRule="exact"/></w:trPr>
      <w:tc><w:tcPr><w:tcW w:w="2400" w:type="dxa"/></w:tcPr>
        <w:p><w:pPr><w:framePr w:w="2400" w:h="600" w:hRule="exact" w:wrap="auto" w:vAnchor="page" w:hAnchor="page" w:x="1000" w:y="15000"/></w:pPr><w:r><w:t>STAMP</w:t></w:r></w:p>
      </w:tc>
    </w:tr>
  </w:tbl>
</w:hdr>"#;
    let ftr_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>FOOT</w:t></w:r></w:p>
</w:ftr>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:p><w:r><w:t>BODY</w:t></w:r></w:p>
    <w:sectPr>
      <w:headerReference w:type="default" r:id="rIdH1"/>
      <w:footerReference w:type="default" r:id="rIdF1"/>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/header1.xml", hdr_xml),
        ("word/footer1.xml", ftr_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut math_bank);
    assert_eq!(pag.pages.len(), 1);
    let mut order: Vec<(&str, f64)> = Vec::new();
    for cmd in &pag.pages[0].ops {
        if let DrawCmd::TextSegment { baseline_y, seg, .. } = cmd {
            if matches!(seg.text.as_str(), "FOOT" | "STAMP" | "BODY") {
                order.push((seg.text.as_str(), *baseline_y));
            }
        }
    }
    let labels: Vec<&str> = order.iter().map(|(t, _)| *t).collect();
    assert_eq!(
        labels,
        vec!["FOOT", "STAMP", "BODY"],
        "footer -> header (including cell framePr stamp table) -> body stream order must match Word"
    );
    let stamp_y = order.iter().find(|(t, _)| *t == "STAMP").unwrap().1;
    assert!(
        stamp_y > 745.0 && stamp_y < 785.0,
        "cell framePr table with y=15000 twips (750pt) must render at ~750pt, got {stamp_y}"
    );
}

#[test]
fn review_anchor_is_transparent_for_non_breaking_clusters_and_margin_cards() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdC" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="comments.xml"/>
</Relationships>"#;
    let comments_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:comment w:id="1" w:author="Reviewer" w:initials="RV">
    <w:p><w:r><w:t>Short remark line one.</w:t></w:r></w:p>
    <w:p><w:r><w:t>Second remark line.</w:t></w:r></w:p>
  </w:comment>
</w:comments>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r><w:t>Alpha beta gamma delta epsilon zeta eta theta iota kappa </w:t></w:r>
      <w:commentRangeStart w:id="1"/><w:r><w:t>token</w:t></w:r><w:commentRangeEnd w:id="1"/><w:r><w:commentReference w:id="1"/></w:r><w:r><w:t>.</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="7000" w:h="12000"/><w:pgMar w:top="720" w:right="720" w:bottom="720" w:left="720"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/comments.xml", comments_xml),
        ("word/document.xml", doc_xml),
    ]);
    let opts = CompileOptions {
        revisions: crate::RevisionsMode::Markup,
        comments: crate::CommentsMode::Margin,
        ..CompileOptions::default()
    };
    let ir = extract_docx_bytes_to_ir(&bytes, &opts).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let mut pag = paginate_document(&ir, &mut pool, &mut math_bank);
    super::review_margin::apply_review_margin(&ir, &mut pag.pages, &mut pool, &mut math_bank);
    assert_eq!(pag.pages.len(), 1);
    let card_h = pag.pages[0]
        .fg_ops
        .iter()
        .find_map(|cmd| match cmd {
            DrawCmd::RoundedRect { h, .. } => Some(*h),
            _ => None,
        })
        .expect("rendered comment balloon");
    assert!(
        card_h < 36.0,
        "compact review balloon line advance (0.95*fs, zero par spacing) must stay tight, got {card_h:.2}pt"
    );
}

#[test]
fn revised_bare_page_break_preserves_line_height_and_trailing_sheet() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Leading body text.</w:t></w:r></w:p>
    <w:p><w:del w:id="1" w:author="Editor"><w:r><w:br w:type="page"/></w:r></w:del></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/document.xml", doc_xml),
    ]);
    let opts = CompileOptions {
        revisions: crate::RevisionsMode::Markup,
        ..CompileOptions::default()
    };
    let ir = extract_docx_bytes_to_ir(&bytes, &opts).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut math_bank);
    assert_eq!(
        pag.pages.len(),
        2,
        "a tracked-changes trailing bare page break in Markup mode must not be absorbed at document end"
    );
}

#[test]
fn footnote_separator_reserves_full_proportional_line_advance_above_notes() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdFn" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes" Target="footnotes.xml"/>
</Relationships>"#;
    let fn_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:footnote>
  <w:footnote w:id="1"><w:p><w:r><w:rPr><w:sz w:val="20"/></w:rPr><w:t>Footnote body line.</w:t></w:r></w:p></w:footnote>
</w:footnotes>"#;
    let mut body = String::from(
        r#"<w:p><w:pPr><w:spacing w:line="360" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="28"/></w:rPr><w:t>First line</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r></w:p>"#,
    );
    for i in 2..=6 {
        body.push_str(&format!(
            r#"<w:p><w:pPr><w:spacing w:line="360" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="28"/></w:rPr><w:t>Line {i}</w:t></w:r></w:p>"#
        ));
    }
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    {body}
    <w:sectPr><w:pgSz w:w="11906" w:h="4900"/><w:pgMar w:top="720" w:right="1440" w:bottom="720" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#
    );
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/footnotes.xml", fn_xml),
        ("word/document.xml", &doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut math_bank);
    assert_eq!(
        pag.pages.len(),
        2,
        "1.5x body lines above a footnote separator must reserve full proportional line advance and wrap the 6th line onto page 2"
    );
}

#[test]
fn explicit_zero_cell_spacing_marks_separated_border_model() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="5000" w:type="dxa"/>
        <w:tblCellSpacing w:w="0" w:type="dxa"/>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="5000"/></w:tblGrid>
      <w:tr><w:tc><w:p><w:r><w:t>Row 1</w:t></w:r></w:p></w:tc></w:tr>
      <w:tr><w:tc><w:p><w:r><w:t>Row 2</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let tbl = match &ir.sections[0].blocks[0] {
        BlockIR::Table(t) => t,
        _ => panic!("expected table"),
    };
    assert!(
        tbl.has_explicit_cell_spacing,
        "explicit tblCellSpacing w:w=\"0\" must preserve separated-border model"
    );
}

#[test]
fn style_inherited_text_alignment_center_sets_ir_flag() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdSt" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#;
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="CenteredInline">
    <w:name w:val="CenteredInline"/>
    <w:pPr><w:textAlignment w:val="center"/></w:pPr>
  </w:style>
</w:styles>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="CenteredInline"/></w:pPr><w:r><w:t>Centered line</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/styles.xml", styles_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let para = match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => p,
        _ => panic!("expected paragraph"),
    };
    assert!(
        para.text_alignment_center,
        "textAlignment=\"center\" inherited from paragraph style must populate ParagraphIR::text_alignment_center"
    );
}

#[test]
fn fe_docgrid_proportional_line_spacing_snaps_large_latin_heading_to_two_rows() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdSet" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
</Relationships>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat><w:useFELayout/></w:compat>
</w:settings>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr>
        <w:spacing w:line="360" w:lineRule="auto"/>
        <w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="40"/></w:rPr>
      </w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="40"/></w:rPr><w:t>Large Title</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1800" w:bottom="1440" w:left="1800"/>
      <w:docGrid w:type="lines" w:linePitch="312"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/settings.xml", settings_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let para = match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => p,
        _ => panic!("expected paragraph"),
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let lines = super::linebreak::layout_paragraph_lines(
        para,
        415.0,
        &ir.settings,
        &mut pool,
        &mut math_bank,
        None,
    );
    assert_eq!(lines.len(), 1);
    assert!(
        (lines[0].height_pt - 31.2).abs() < 0.2,
        "20pt 1.5x heading on 15.6pt FE docGrid must snap to 2 rows (31.2pt), got {}",
        lines[0].height_pt
    );
}

#[test]
fn cjk_overflow_punct_handles_fullwidth_semicolon_with_compression() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdSet" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
</Relationships>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:characterSpacingControl w:val="compressPunctuation"/>
  <w:compat><w:useFELayout/></w:compat>
</w:settings>"#;
    // 10 CJK glyphs including `，` plus trailing `；` = 11 * 10.5 = 115.5pt;
    // in 103.5pt width, compressing `，` absorbs 1.5pt and `；` hangs via overflowPunct -> 1 line.
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:jc w:val="both"/></w:pPr>
      <w:r>
        <w:rPr><w:rFonts w:eastAsia="SimSun"/><w:sz w:val="21"/></w:rPr>
        <w:t>甲乙丙丁，戊己庚辛壬；</w:t>
      </w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/settings.xml", settings_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let para = match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => p,
        _ => panic!("expected paragraph"),
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let lines = super::linebreak::layout_paragraph_lines(
        para,
        103.5,
        &ir.settings,
        &mut pool,
        &mut math_bank,
        None,
    );
    assert_eq!(
        lines.len(),
        1,
        "fullwidth semicolon with compressible comma on the line must stay on 1 line via overflowPunct"
    );
}

#[test]
fn leading_left_tabs_before_long_word_defer_last_tab_and_split_overflow() {
    let docx = minimal_docx(
        r#"<w:p>
             <w:pPr>
               <w:tabs>
                 <w:tab w:val="left" w:pos="2000"/>
                 <w:tab w:val="left" w:pos="4200"/>
               </w:tabs>
             </w:pPr>
             <w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:tab/><w:tab/><w:t>SupercalifragilisticexpialidociousLongIdentifierWithoutSpaces</w:t></w:r>
           </w:p>"#,
    );
    let ir = extract_docx_bytes_to_ir(&docx, &CompileOptions::default()).expect("ir");
    let para = match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => p,
        _ => panic!("expected paragraph"),
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let lines = super::linebreak::layout_paragraph_lines(
        para,
        280.0,
        &ir.settings,
        &mut pool,
        &mut math_bank,
        None,
    );
    assert!(
        lines.len() >= 2,
        "multiple leading left tabs before a long overflowing word must wrap cleanly, got {} lines",
        lines.len()
    );
    let second_line_first_x = lines[1]
        .items
        .iter()
        .find_map(|(x, it)| matches!(it, super::linebreak::PlacedInline::Text(_)).then_some(*x))
        .expect("second line must carry deferred word");
    assert!(
        second_line_first_x >= 95.0,
        "deferred trailing left tab must indent the wrapped word to the first tab stop (100pt), got {second_line_first_x}"
    );
}

#[test]
fn markup_table_grid_change_with_cell_del_retains_deleted_column_width() {
    let docx = minimal_docx(
        r#"<w:tbl>
             <w:tblGrid>
               <w:gridCol w:w="4000"/>
               <w:tblGridChange w:id="1" w:author="Reviewer">
                 <w:tblGrid>
                   <w:gridCol w:w="4000"/>
                   <w:gridCol w:w="3000"/>
                 </w:tblGrid>
               </w:tblGridChange>
             </w:tblGrid>
             <w:tr>
               <w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Kept</w:t></w:r></w:p></w:tc>
               <w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/><w:cellDel w:id="2" w:author="Reviewer"/></w:tcPr><w:p><w:r><w:t>Removed</w:t></w:r></w:p></w:tc>
             </w:tr>
           </w:tbl>"#,
    );
    let opts = CompileOptions {
        revisions: crate::revisions::RevisionsMode::Markup,
        ..CompileOptions::default()
    };
    let ir = extract_docx_bytes_to_ir(&docx, &opts).expect("ir");
    let tbl = match &ir.sections[0].blocks[0] {
        BlockIR::Table(t) => t,
        _ => panic!("expected table"),
    };
    assert_eq!(
        tbl.col_widths_pt.len(),
        2,
        "All Markup with cellDel must retain the historical tblGridChange column count"
    );
    assert!(
        (tbl.col_widths_pt[1] - 150.0).abs() < 1.0,
        "deleted column width must come from tblGridChange (150pt), got {:?}",
        tbl.col_widths_pt
    );
}

#[test]
fn table_cell_keep_lines_splits_row_without_splitting_protected_paragraph() {
    let mut paras = String::new();
    for i in 0..16 {
        paras.push_str(&format!(
            r#"<w:p><w:r><w:rPr><w:sz w:val="28"/></w:rPr><w:t>Filler paragraph line number {i} inside table cell.</w:t></w:r></w:p>"#
        ));
    }
    // A multi-line paragraph with keepLines near the bottom of the first page.
    paras.push_str(
        r#"<w:p><w:pPr><w:keepLines/></w:pPr><w:r><w:rPr><w:sz w:val="28"/></w:rPr><w:t>KEEP_GROUP_ALPHA one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty KEEP_GROUP_OMEGA</w:t></w:r></w:p>"#,
    );
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
      <w:tr><w:tc>{paras}</w:tc></w:tr>
    </w:tbl>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="7200"/>
      <w:pgMar w:top="720" w:right="720" w:bottom="720" w:left="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#
    );
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/>
  </w:compat>
</w:settings>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", &doc_xml),
        ("word/settings.xml", settings_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert!(pag.pages.len() >= 2, "tall cell must split across pages");
    let find_page = |needle: &str| {
        pag.pages.iter().position(|p| {
            p.ops.iter().any(|op| {
                matches!(op, DrawCmd::TextSegment { seg, .. } if seg.text.contains(needle))
            })
        })
    };
    let p_alpha = find_page("KEEP_GROUP_ALPHA").expect("alpha present");
    let p_omega = find_page("KEEP_GROUP_OMEGA").expect("omega present");
    assert_eq!(
        p_alpha, p_omega,
        "keepLines paragraph inside a splitting table cell must move intact onto one page"
    );
}

#[test]
fn math_inline_fraction_size_threshold_keeps_12pt_compact_and_14pt_generous() {
    let make_frac = |sz_half_pt: u32| {
        minimal_docx(&format!(
            r#"<w:p>
                 <w:pPr><w:rPr><w:sz w:val="{sz_half_pt}"/></w:rPr></w:pPr>
                 <m:oMath>
                   <m:f>
                     <m:num><m:r><w:rPr><w:sz w:val="{sz_half_pt}"/></w:rPr><m:t>a</m:t></m:r></m:num>
                     <m:den><m:r><w:rPr><w:sz w:val="{sz_half_pt}"/></w:rPr><m:t>b</m:t></m:r></m:den>
                   </m:f>
                 </m:oMath>
               </w:p>"#
        ))
    };
    let measure = |sz_half_pt: u32| {
        let bytes = make_frac(sz_half_pt);
        let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
        let para = match &ir.sections[0].blocks[0] {
            BlockIR::Paragraph(p) => p,
            _ => panic!("expected paragraph"),
        };
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let lines = super::linebreak::layout_paragraph_lines(
            para,
            400.0,
            &ir.settings,
            &mut pool,
            &mut mb,
            None,
        );
        lines[0].height_pt / (sz_half_pt as f64 * 0.5)
    };
    let ratio_12 = measure(24);
    let ratio_14 = measure(28);
    assert!(
        ratio_14 > ratio_12,
        "14pt inline fraction should have larger relative height than compact 12pt fraction: 12pt={ratio_12:.3}, 14pt={ratio_14:.3}"
    );
}

#[test]
fn floating_table_tblpxspec_right_with_jc_right_compat11_preserves_pair_and_flow() {
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="11"/>
  </w:compat>
</w:settings>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>Top Banner Line</w:t></w:r></w:p>
    <w:tbl>
      <w:tblPr>
        <w:tblpPr w:leftFromText="180" w:rightFromText="180" w:vertAnchor="text" w:horzAnchor="margin" w:tblpXSpec="right" w:tblpY="138"/>
        <w:tblW w:w="4492" w:type="dxa"/>
        <w:jc w:val="right"/>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="4492"/></w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcW w:w="4492" w:type="dxa"/></w:tcPr>
          <w:p><w:r><w:rPr><w:sz w:val="22"/></w:rPr><w:t>RIGHT_FLOAT_HEADER</w:t></w:r></w:p>
          <w:p><w:r><w:rPr><w:sz w:val="22"/></w:rPr><w:t>Second right line</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:p><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t></w:t></w:r></w:p>
    <w:p><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t></w:t></w:r></w:p>
    <w:p><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t></w:t></w:r></w:p>
    <w:p><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t></w:t></w:r></w:p>
    <w:tbl>
      <w:tblPr>
        <w:tblpPr w:leftFromText="180" w:rightFromText="180" w:vertAnchor="text" w:horzAnchor="page" w:tblpX="831" w:tblpY="-70"/>
        <w:tblW w:w="4374" w:type="dxa"/>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="4374"/></w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcW w:w="4374" w:type="dxa"/></w:tcPr>
          <w:p><w:r><w:rPr><w:sz w:val="22"/></w:rPr><w:t>LEFT_FLOAT_HEADER</w:t></w:r></w:p>
          <w:p><w:r><w:rPr><w:sz w:val="22"/></w:rPr><w:t>Second left line</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:p><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t></w:t></w:r></w:p>
    <w:p><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t></w:t></w:r></w:p>
    <w:p><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>MAIN_BODY_FLOW_ANCHOR</w:t></w:r></w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1134" w:right="567" w:bottom="1134" w:left="1134" w:header="708" w:footer="708"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/settings.xml", settings_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(
        pag.pages.len(),
        1,
        "single-page letter with paired header floating tables must remain on 1 page"
    );

    let find_xy = |needle: &str| -> Option<(f64, f64)> {
        pag.pages[0].ops.iter().find_map(|op| match op {
            DrawCmd::TextSegment { x, baseline_y, seg } if seg.text.contains(needle) => {
                Some((*x, *baseline_y))
            }
            _ => None,
        })
    };
    let (rx, ry) = find_xy("RIGHT_FLOAT_HEADER").expect("right floating table must not disappear");
    let (lx, ly) = find_xy("LEFT_FLOAT_HEADER").expect("left floating table must be rendered");
    let (_bx, by) = find_xy("MAIN_BODY_FLOW_ANCHOR").expect("main body paragraph must be rendered");

    // Page width is 595.3pt, right margin is 28.35pt, right table width is 224.6pt -> x0 ~= 342.35pt.
    assert!(
        rx >= 335.0 && rx <= 370.0,
        "right floating table with tblpXSpec=right and jc=right must stay inside the right margin (not double-shifted off-page), got x={rx:.2}"
    );
    // Left table has horzAnchor=page tblpX=831 dxa (41.55pt).
    assert!(
        lx >= 38.0 && lx <= 60.0,
        "left floating table must stay at page anchor x~=41.55pt, got x={lx:.2}"
    );
    // Empty Normal paragraphs wrap beside the paired floats without pushing the body flow down by +70..+100pt.
    assert!(
        by < ry.max(ly) + 120.0,
        "paired floating tables must not push main body flow excessively downward: ry={ry:.1}, ly={ly:.1}, body_y={by:.1}"
    );
}

#[test]
fn doc_font_snapshot_preserves_font_context_for_layout() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r>
        <w:rPr>
          <w:rFonts w:ascii="CustomSyntheticSans" w:hAnsi="CustomSyntheticSans" w:eastAsia="Meiryo"/>
          <w:sz w:val="21"/>
        </w:rPr>
        <w:t>日本語の段落テスト</w:t>
      </w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
      <w:docGrid w:type="lines" w:linePitch="360"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let font_table_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:fonts xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:font w:name="CustomSyntheticSans">
    <w:altName w:val="Arial"/>
    <w:family w:val="swiss"/>
  </w:font>
</w:fonts>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/fontTable.xml", font_table_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    assert!(
        crate::metrics::font_table_alternate(Some("CustomSyntheticSans")).is_none(),
        "TLS font alternates are cleared after extract returns"
    );
    {
        let _guard = crate::metrics::EmbeddedFontMetricsGuard::enter_with_snapshot(
            &ir.embedded_fonts,
            &ir.doc_font_snapshot,
        );
        assert_eq!(
            crate::metrics::font_table_alternate(Some("CustomSyntheticSans")).as_deref(),
            Some("Arial"),
            "enter_with_snapshot must restore fontTable alternates for layout"
        );
    }
    let out = render_word_ir_to_pdf(ir, &CompileOptions::default(), 0.0).expect("pdf");
    assert!(out.pdf.starts_with(b"%PDF-"), "render_word_ir_to_pdf must produce valid PDF");
}

#[test]
fn meiryo_on_docgrid_uses_effective_single_line_for_grid_steps() {
    // When `Meiryo` is absent but another Japanese/CJK fallback (e.g. `Yu Gothic` / `MS Gothic`
    // on Windows Server runners) is installed, `resolve_effective_fe_face` intentionally adopts
    // the fallback face's docGrid metrics instead of Meiryo's 1.50 single-line height.
    if !crate::metrics::has_exact_font("Meiryo")
        && ["Yu Gothic", "Yu Mincho", "MS Mincho", "MS Gothic", "SimSun"]
            .iter()
            .any(|f| crate::metrics::has_exact_font(f))
    {
        return;
    }
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r>
        <w:rPr>
          <w:rFonts w:ascii="メイリオ" w:hAnsi="メイリオ" w:eastAsia="メイリオ"/>
          <w:sz w:val="21"/>
        </w:rPr>
        <w:t>一行目の日本語テスト</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:r>
        <w:rPr>
          <w:rFonts w:ascii="メイリオ" w:hAnsi="メイリオ" w:eastAsia="メイリオ"/>
          <w:sz w:val="21"/>
        </w:rPr>
        <w:t>二行目の日本語テスト</w:t>
      </w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
      <w:docGrid w:type="lines" w:linePitch="360"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let _guard = crate::metrics::EmbeddedFontMetricsGuard::enter_with_snapshot(
        &ir.embedded_fonts,
        &ir.doc_font_snapshot,
    );
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    let find_y = |needle: &str| -> Option<f64> {
        pag.pages[0].ops.iter().find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains(needle) => {
                Some(*baseline_y)
            }
            _ => None,
        })
    };
    let y0 = find_y("一").expect("first paragraph must render");
    let y1 = find_y("二").expect("second paragraph must render");
    let dy = y1 - y0;
    // Meiryo 10.5pt has natural height 1.50 * 10.5 = 15.75pt and effective single 1.3 * 15.75 = 20.475pt > 18pt pitch -> 2 grid rows (36pt).
    assert!(
        (dy - 36.0).abs() < 1.5,
        "Meiryo 10.5pt on 18pt docGrid must snap to 2 grid rows (36pt), got dy={dy:.2} (y0={y0:.2}, y1={y1:.2})"
    );
}

#[test]
fn canonical_east_asian_aliases_cover_localized_windows_names() {
    use super::linebreak::canonical_east_asian_declared_font;

    assert_eq!(canonical_east_asian_declared_font("メイリオ"), Some("Meiryo"));
    assert_eq!(canonical_east_asian_declared_font("メイリオ UI"), Some("Meiryo UI"));
    assert_eq!(canonical_east_asian_declared_font("游ゴシック Medium"), Some("Yu Gothic"));
    assert_eq!(canonical_east_asian_declared_font("游明朝 Light"), Some("Yu Mincho"));
    assert_eq!(canonical_east_asian_declared_font("新細明體"), Some("PMingLiU"));
    assert_eq!(canonical_east_asian_declared_font("新细明体"), Some("PMingLiU"));
    assert_eq!(canonical_east_asian_declared_font("STKaiti"), Some("KaiTi"));
}

#[test]
fn rare_script_fallback_maps_non_latin_scripts() {
    use super::font_pool::rare_script_fallback_for_char;

    assert!(rare_script_fallback_for_char('क').is_some_and(|l| l.contains(&"Nirmala UI")));
    assert!(rare_script_fallback_for_char('ก').is_some_and(|l| l.contains(&"Leelawadee UI")));
    assert!(rare_script_fallback_for_char('ກ').is_some_and(|l| l.contains(&"Noto Sans Lao")));
    assert!(rare_script_fallback_for_char('က').is_some_and(|l| l.contains(&"Myanmar Text")));
    assert!(rare_script_fallback_for_char('ក').is_some_and(|l| l.contains(&"Leelawadee UI")));
    assert!(rare_script_fallback_for_char('ཀ').is_some_and(|l| l.contains(&"Microsoft Himalaya")));
    assert!(rare_script_fallback_for_char('ა').is_some_and(|l| l.contains(&"Sylfaen")));
    assert!(rare_script_fallback_for_char('Ա').is_some_and(|l| l.contains(&"Sylfaen")));
    assert!(rare_script_fallback_for_char('ሀ').is_some_and(|l| l.contains(&"Nyala")));
    assert!(rare_script_fallback_for_char('Ꭰ').is_some_and(|l| l.contains(&"Gadugi")));
    assert!(rare_script_fallback_for_char('ᠠ').is_some_and(|l| l.contains(&"Mongolian Baiti")));
    assert!(rare_script_fallback_for_char('A').is_none());
}

#[test]
fn cjk_line_height_prefers_east_asia_slot_over_ascii_slot() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>
      <w:r>
        <w:rPr>
          <w:rFonts w:ascii="Meiryo UI" w:hAnsi="Meiryo UI" w:eastAsia="MS Gothic"/>
          <w:sz w:val="24"/>
        </w:rPr>
        <w:t>一純粋な日本語の段落</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>
      <w:r>
        <w:rPr>
          <w:rFonts w:ascii="Meiryo UI" w:hAnsi="Meiryo UI" w:eastAsia="MS Gothic"/>
          <w:sz w:val="24"/>
        </w:rPr>
        <w:t>二純粋な日本語の段落</w:t>
      </w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let _guard = crate::metrics::EmbeddedFontMetricsGuard::enter_with_snapshot(
        &ir.embedded_fonts,
        &ir.doc_font_snapshot,
    );
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    let find_y = |needle: &str| -> Option<f64> {
        pag.pages[0].ops.iter().find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains(needle) => {
                Some(*baseline_y)
            }
            _ => None,
        })
    };
    let y0 = find_y("一").expect("first pure CJK paragraph must render");
    let y1 = find_y("二").expect("second pure CJK paragraph must render");
    let dy = y1 - y0;
    // MS Gothic 12pt FE single line is 1.3 * 1.0 * 12 = 15.60pt (not Meiryo UI 19.81pt).
    assert!(
        (dy - 15.60).abs() < 0.8,
        "pure CJK paragraph with ascii=Meiryo UI and eastAsia=MS Gothic must use MS Gothic 15.60pt line height, got dy={dy:.2}"
    );
}

#[test]
fn trailing_ideographic_space_preserved_on_right_aligned_cjk_form() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:jc w:val="right"/></w:pPr>
      <w:r>
        <w:rPr><w:rFonts w:ascii="MS Mincho" w:eastAsia="MS Mincho"/><w:sz w:val="24"/></w:rPr>
        <w:t xml:space="preserve">事業所名：　　　　　</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:pPr><w:jc w:val="right"/></w:pPr>
      <w:r>
        <w:rPr><w:rFonts w:ascii="MS Mincho" w:eastAsia="MS Mincho"/><w:sz w:val="24"/></w:rPr>
        <w:t>参照行</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:r>
        <w:rPr><w:rFonts w:ascii="MS Mincho" w:eastAsia="MS Mincho"/><w:sz w:val="24"/></w:rPr>
        <w:t xml:space="preserve">氏名　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　　</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:r>
        <w:rPr><w:rFonts w:ascii="MS Mincho" w:eastAsia="MS Mincho"/><w:sz w:val="24"/></w:rPr>
        <w:t>次行</w:t>
      </w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    let find_xy = |needle: &str| -> Option<(f64, f64)> {
        pag.pages[0].ops.iter().find_map(|op| match op {
            DrawCmd::TextSegment { x, baseline_y, seg } if seg.text.contains(needle) => {
                Some((*x, *baseline_y))
            }
            _ => None,
        })
    };
    let (x_form, _) = find_xy("事").expect("form label must render");
    let (x_ref, _) = find_xy("参").expect("reference line must render");
    let (_, y_overflow) = find_xy("氏").expect("overflowing trailing U+3000 line must render");
    let (_, y_next) = find_xy("次").expect("following line must render");
    // 5 fullwidth ideographic spaces (5 * 12pt = 60pt) + 2 extra chars must shift the form label well left of the plain right-aligned line.
    assert!(
        x_form + 50.0 < x_ref,
        "trailing U+3000 ideographic spaces must not be trimmed on right-aligned lines: x_form={x_form:.1}, x_ref={x_ref:.1}"
    );
    // 45 trailing U+3000 spaces exceed the line width and must hang without wrapping to a blank continuation line.
    assert!(
        y_next - y_overflow < 22.0,
        "overflowing trailing U+3000 spaces must hang on one line without creating blank lines: dy={:.1}",
        y_next - y_overflow
    );
}

#[test]
fn kinsoku_disable_top_line_punct_and_kana_compression() {
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:characterSpacingControl w:val="compressPunctuationAndJapaneseKana"/>
  <w:compat><w:useFELayout/></w:compat>
</w:settings>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:kinsoku w:val="0"/><w:topLinePunct/><w:jc w:val="both"/></w:pPr>
      <w:r>
        <w:rPr><w:rFonts w:ascii="MS Mincho" w:eastAsia="MS Mincho"/><w:sz w:val="24"/></w:rPr>
        <w:t>（あいうえおかきくけこさしすせそたちつてと。）</w:t>
      </w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="5000" w:h="10000"/>
      <w:pgMar w:top="720" w:right="720" w:bottom="720" w:left="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/settings.xml", settings_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    assert!(ir.settings.compress_cjk_punctuation);
    assert!(ir.settings.compress_cjk_kana);
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    assert!(!p.kinsoku, "w:kinsoku w:val=0 must disable kinsoku");
    assert!(p.top_line_punct, "w:topLinePunct must enable leading punctuation compression");
    let out = render_word_ir_to_pdf(ir, &CompileOptions::default(), 0.0).expect("pdf");
    assert!(out.pdf.starts_with(b"%PDF-"));
}

#[test]
fn word_wrap_zero_breaks_latin_word_on_filled_line() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:wordWrap w:val="0"/></w:pPr>
      <w:r>
        <w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial"/><w:sz w:val="24"/></w:rPr>
        <w:t>Alpha Beta Supercalifragilistic</w:t>
      </w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="4200" w:h="10000"/>
      <w:pgMar w:top="720" w:right="720" w:bottom="720" w:left="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    // Collect distinct line baseline Ys and verify the third word starts on line 1 (split mid-word)
    // instead of pushing the entire word onto line 2.
    let mut line_texts: Vec<(f64, String)> = Vec::new();
    for op in &pag.pages[0].ops {
        if let DrawCmd::TextSegment { baseline_y, seg, .. } = op {
            if let Some(last) = line_texts.last_mut().filter(|(y, _)| (*y - *baseline_y).abs() < 1.0) {
                last.1.push_str(&seg.text);
            } else {
                line_texts.push((*baseline_y, seg.text.clone()));
            }
        }
    }
    assert!(line_texts.len() >= 2, "expected wrapped lines, got {line_texts:?}");
    assert!(
        line_texts[0].1.contains("Super"),
        "w:wordWrap=0 must split the overflowing word onto the end of line 1 instead of wrapping it whole: {line_texts:?}"
    );
}

#[test]
fn east_asian_emphasis_marks_and_combined_text_render_natively() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r>
        <w:rPr><w:rFonts w:eastAsia="MS Mincho"/><w:em w:val="dot"/><w:sz w:val="24"/></w:rPr>
        <w:t>重要</w:t>
      </w:r>
      <w:r>
        <w:rPr><w:rFonts w:eastAsia="MS Mincho"/><w:em w:val="circle"/><w:sz w:val="24"/></w:rPr>
        <w:t>事項</w:t>
      </w:r>
      <w:r>
        <w:rPr><w:rFonts w:eastAsia="MS Mincho"/><w:em w:val="comma"/><w:sz w:val="24"/></w:rPr>
        <w:t>確認</w:t>
      </w:r>
      <w:r>
        <w:rPr><w:rFonts w:eastAsia="MS Mincho"/><w:em w:val="underDot"/><w:sz w:val="24"/></w:rPr>
        <w:t>完了</w:t>
      </w:r>
      <w:r>
        <w:rPr><w:rFonts w:eastAsia="MS Mincho"/><w:eastAsianLayout w:id="1" w:combine="1" w:combineBrackets="round"/><w:sz w:val="24"/></w:rPr>
        <w:t>割注表記</w:t>
      </w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    assert!(p.inlines.iter().any(|i| matches!(
        i,
        InlineIR::Text(tr) if tr.style.emphasis_mark == EmphasisMarkKind::Dot
    )));
    assert!(p.inlines.iter().any(|i| matches!(
        i,
        InlineIR::CombinedText(cb) if cb.brackets == CombineBracketsKind::Round && !cb.top.is_empty() && !cb.bottom.is_empty()
    )));
    let out = render_word_ir_to_pdf(ir, &CompileOptions::default(), 0.0).expect("pdf");
    assert!(out.pdf.starts_with(b"%PDF-"), "emphasis marks and combined text must render to PDF");
}

#[test]
fn vertical_section_text_direction_tbrl_and_btlr_paginate_cleanly() {
    let mut paras = String::new();
    for i in 0..40 {
        paras.push_str(&format!(
            r#"<w:p><w:r><w:rPr><w:rFonts w:eastAsia="MS Mincho"/><w:sz w:val="24"/></w:rPr><w:t>縦書きセクションの段落番号{i}テスト文字列</w:t></w:r></w:p>"#
        ));
    }
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    {paras}
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
      <w:textDirection w:val="tbRl"/>
    </w:sectPr>
  </w:body>
</w:document>"#
    );
    let bytes = build_test_docx(&[("word/document.xml", &doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    assert_eq!(ir.sections[0].text_direction, CellTextDirection::TbRl);
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert!(
        pag.pages.len() >= 2,
        "40 vertical lines on A4 tbRl section must paginate across >=2 pages, got {}",
        pag.pages.len()
    );
    assert!(
        (pag.pages[0].width_pt - 595.3).abs() < 1.0 && (pag.pages[0].height_pt - 841.9).abs() < 1.0,
        "tbRl section must preserve physical A4 page dimensions"
    );
    assert!(
        pag.pages[0]
            .ops
            .iter()
            .any(|op| matches!(op, DrawCmd::RotatedGroup { angle_deg, .. } if (*angle_deg - 90.0).abs() < 0.1)),
        "tbRl vertical section must emit a 90-degree RotatedGroup"
    );
}

#[test]
fn rare_scripts_cluster_safe_syllable_breaking_and_thai_distribute() {
    use super::linebreak::{cluster_boundaries, next_sea_syllable_end};

    // Devanagari akshara conjunct (`क्ष` = क + ् + ष) must remain one cluster.
    let deva = "क्षमा";
    let deva_b = cluster_boundaries(deva);
    assert_eq!(deva_b, vec![0, "क्ष".len(), deva.len()]);

    // Thai preposed vowel + consonant + combining vowel + tone mark (`เกี้`) must stay unbroken.
    let thai_word = "เกี้ยว";
    assert!(
        next_sea_syllable_end(thai_word) >= "เกี้".len(),
        "Thai preposed vowel + consonant + tone cluster must not split"
    );

    // Khmer coeng subscript (`ក្រ`) and Myanmar virama (`မ္မ`) must remain single clusters.
    assert_eq!(cluster_boundaries("ក្រ"), vec![0, "ក្រ".len()]);
    assert_eq!(cluster_boundaries("မ္မ"), vec![0, "မ္မ".len()]);

    // Long spaceless Thai, Tibetan, Myanmar, Khmer, and Devanagari paragraphs must wrap within page margins.
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:jc w:val="thaiDistribute"/></w:pPr>
      <w:r>
        <w:rPr><w:lang w:val="th-TH" w:bidi="th-TH"/><w:sz w:val="24"/></w:rPr>
        <w:t>คู่มือการเขียนเอกสารอ้างอิงภาษาไทยแบบไม่มีช่องว่างระหว่างคำยาวมากเพื่อให้ตัดบรรทัดได้ถูกต้องตามพยางค์</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:r>
        <w:rPr><w:sz w:val="24"/></w:rPr>
        <w:t>བོད་ཡིག་གི་ཚིག་གྲུབ་རིང་པོ་འདི་ཚེག་བར་དུ་གཅོད་ཐུབ་པ་དགོས།བོད་ཡིག་གི་ཚིག་གྲུབ་རིང་པོ་འདི་ཚེག་བར་དུ་གཅོད་ཐུབ་པ་དགོས།</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:r>
        <w:rPr><w:lang w:val="hi-IN" w:bidi="hi-IN"/><w:sz w:val="24"/></w:rPr>
        <w:t>क्षमा और विज्ञान | មេរៀនភាសាខ្មែរ | မြန်မာစာပေ | ქართული | Հայերեն | አማርኛ | ᏣᎳᎩ | ᠮᠣᠩᠭᠣᠯ</w:t>
      </w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="6000" w:h="12000"/>
      <w:pgMar w:top="720" w:right="720" w:bottom="720" w:left="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(thai_p) = &ir.sections[0].blocks[0] else {
        panic!("expected Thai paragraph");
    };
    assert!(thai_p.thai_distribute);
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    // Page width is 300pt with 36pt margins -> right text margin is 264pt.
    let mut distinct_ys: Vec<f64> = Vec::new();
    for op in &pag.pages[0].ops {
        if let DrawCmd::TextSegment { x, baseline_y, seg } = op {
            if !distinct_ys.iter().any(|y| (*y - *baseline_y).abs() < 1.0) {
                distinct_ys.push(*baseline_y);
            }
            assert!(
                *x + seg.width_pt <= 285.0,
                "spaceless rare-script segment must wrap inside page right margin, got right={:.1} for {:?}",
                *x + seg.width_pt,
                seg.text
            );
        }
    }
    assert!(
        distinct_ys.len() >= 5,
        "long spaceless Thai/Tibetan/rare paragraphs must wrap across multiple lines, got {} lines",
        distinct_ys.len()
    );
    let out = render_word_ir_to_pdf(ir, &CompileOptions::default(), 0.0).expect("pdf");
    assert!(out.pdf.starts_with(b"%PDF-"));
}

#[test]
fn absent_cjk_face_resolves_to_cjk_fallback_not_latin_open_sub() {
    let mut pool = FontPool::new(&[]);
    let has_cjk_font = [
        "SimSun",
        "Microsoft YaHei",
        "DengXian",
        "SimHei",
        "Noto Sans CJK SC",
        "Noto Sans SC",
        "MS Gothic",
    ]
    .iter()
    .any(|fam| {
        pool.resolve_primary(fam, false, false)
            .is_some_and(|rf| pool.get(rf.font_id).has_char('中'))
    });
    if !has_cjk_font {
        return;
    }
    if let Some((rf, _, _)) = pool.resolve_for_char(
        "方正小标宋简体",
        Some("仿宋_GB2312"),
        Some("zh-CN"),
        false,
        false,
        '中',
    ) {
        let fam = pool.get(rf.font_id).actual_family.to_ascii_lowercase();
        assert!(
            !fam.contains("liberation") && !fam.contains("carlito"),
            "absent CJK face must fall back to a CJK face rather than Latin open substitute, got {fam}"
        );
        assert!(
            pool.get(rf.font_id).has_char('中'),
            "resolved CJK fallback face {fam} must cover Han ideographs"
        );
    }
}

fn sample_1x1_png() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(4, 2, image::Rgba([0x22, 0x55, 0x88, 0xFF]));
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .expect("encode png");
    out
}

#[test]
fn strict_ooxml_aligned_anchor_no_double_offset_and_compat15() {
    let png = sample_1x1_png();
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://purl.oclc.org/ooxml/wordprocessingml/main"
            xmlns:r="http://purl.oclc.org/ooxml/officeDocument/relationships"
            xmlns:wp="http://purl.oclc.org/ooxml/drawingml/wordprocessingDrawing"
            xmlns:a="http://purl.oclc.org/ooxml/drawingml/main"
            xmlns:pic="http://purl.oclc.org/ooxml/drawingml/picture"
            w:conformance="strict">
  <w:body>
    <w:p>
      <w:r><w:drawing>
        <wp:anchor distT="0" distB="0" distL="114300" distR="114300" simplePos="0" relativeHeight="100" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
          <wp:simplePos x="0" y="0"/>
          <wp:positionH relativeFrom="column"><wp:align>right</wp:align></wp:positionH>
          <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
          <wp:extent cx="1828800" cy="1371600"/>
          <wp:wrapSquare wrapText="bothSides"/>
          <wp:docPr id="1" name="FloatRight"/>
          <a:graphic><a:graphicData uri="http://purl.oclc.org/ooxml/drawingml/picture">
            <pic:pic>
              <pic:nvPicPr><pic:cNvPr id="1" name="img.png"/><pic:cNvPicPr/></pic:nvPicPr>
              <pic:blipFill><a:blip r:embed="rIdImg"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>
              <pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="1828800" cy="1371600"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>
            </pic:pic>
          </a:graphicData></a:graphic>
        </wp:anchor>
      </w:drawing></w:r>
      <w:r><w:t>Wrapped text next to a right-aligned Strict OOXML anchored image across multiple lines so wrapping is exercised cleanly.</w:t></w:r>
    </w:p>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="100%" w:type="pct"/>
        <w:tblCellMar><w:start w:w="180" w:type="dxa"/><w:end w:w="180" w:type="dxa"/></w:tblCellMar>
        <w:tblBorders>
          <w:top w:val="single" w:sz="6" w:color="000000"/>
          <w:start w:val="single" w:sz="6" w:color="000000"/>
          <w:bottom w:val="single" w:sz="6" w:color="000000"/>
          <w:end w:val="single" w:sz="6" w:color="000000"/>
        </w:tblBorders>
      </w:tblPr>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="50%" w:type="pct"/></w:tcPr><w:p><w:r><w:t>Cell A</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="50%" w:type="pct"/></w:tcPr><w:p><w:r><w:t>Cell B</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdImg" Type="http://purl.oclc.org/ooxml/officeDocument/relationships/image" Target="media/img.png"/>
</Relationships>"#;
    let bytes = build_test_docx_bytes(&[
        ("word/document.xml", doc_xml.as_bytes()),
        ("word/_rels/document.xml.rels", rels_xml.as_bytes()),
        ("word/media/img.png", &png),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    assert_eq!(ir.settings.compatibility_mode, 15, "Strict OOXML without explicit compatMode must default to 15");
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    assert_eq!(p.anchored_images.len(), 1);
    assert_eq!(p.anchored_images[0].h_align, Some(ParaAlign::Right));
    assert!(p.anchored_images[0].offset_x_pt.abs() < 1e-4, "aligned anchor must keep zero auxiliary offset_x_pt");

    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    let img_x = pag.pages[0]
        .fg_ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::Image { x, .. } => Some(*x),
            _ => None,
        })
        .expect("anchored image must render");
    // Page width 595.3pt, margins 72pt -> column right edge 523.3pt, image width 144pt -> x ~= 379.3pt.
    assert!(
        (img_x - 379.3).abs() < 1.0,
        "right-aligned anchored image must sit at ~379.3pt without double offset, got {img_x:.2}"
    );
    // Table border x0 must align with left margin (72pt), not overhang by -9pt under compat15.
    let min_rule_x = pag.pages[0]
        .ops
        .iter()
        .filter_map(|op| match op {
            DrawCmd::StrokeLine { x1, .. } => Some(*x1),
            _ => None,
        })
        .fold(f64::INFINITY, f64::min);
    assert!(
        (min_rule_x - 72.0).abs() < 1.0,
        "Strict compat15 table left border must sit at 72pt margin, got {min_rule_x:.2}"
    );
}

#[test]
fn strict_package_backslashes_bin_media_o_relid_footnote_and_unsigned_charspace() {
    let png = sample_1x1_png();
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"
            xmlns:v="urn:schemas-microsoft-com:vml"
            xmlns:o="urn:schemas-microsoft-com:office:office">
  <w:body>
    <w:p>
      <w:pPr><w:tabs><w:tab w:val="end" w:pos="7200"/></w:tabs></w:pPr>
      <w:r><w:t>Note</w:t><w:footnoteReference w:customMarkFollows="false" w:id="1"/></w:r>
      <w:r><w:ptab w:relativeTo="margin" w:alignment="end" w:leader="none"/><w:t>End</w:t></w:r>
    </w:p>
    <w:p>
      <w:r><w:drawing><wp:inline>
        <wp:docPr id="1" name="NoExtentPng"/>
        <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
          <pic:pic>
            <pic:blipFill><a:blip r:link="rIdBin"/></pic:blipFill>
            <pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="914400" cy="457200"/></a:xfrm></pic:spPr>
          </pic:pic>
        </a:graphicData></a:graphic>
      </wp:inline></w:drawing></w:r>
      <w:r><w:pict>
        <v:shape style="width:72pt;height:36pt"><v:imagedata o:relid="rIdBin"/></v:shape>
      </w:pict></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
      <w:docGrid w:type="linesAndChars" w:linePitch="312" w:charSpace="4294961151"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdBin" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media\pic.bin"/>
  <Relationship Id="rIdFn" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes" Target="footnotes.xml"/>
</Relationships>"#;
    let fn_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:id="1"><w:p><w:r><w:footnoteRef/><w:t> Footnote body</w:t></w:r></w:p></w:footnote>
</w:footnotes>"#;
    let bytes = build_test_docx_bytes(&[
        (r"word\document.xml", doc_xml.as_bytes()),
        (r"word\_rels\document.xml.rels", rels_xml.as_bytes()),
        (r"word\footnotes.xml", fn_xml.as_bytes()),
        (r"word\media\pic.bin", &png),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected first paragraph");
    };
    assert_eq!(p0.tabs.len(), 1);
    assert_eq!(p0.tabs[0].align, TabAlignKind::Right);
    assert!(
        p0.inlines.iter().any(|i| matches!(i, InlineIR::FootnoteRef { mark_text, .. } if mark_text == "1")),
        "footnoteReference with customMarkFollows=\"false\" must emit mark \"1\""
    );
    assert!(
        p0.inlines.iter().any(|i| matches!(i, InlineIR::PositionalTab { align: TabAlignKind::Right, .. })),
        "ptab alignment=\"end\" must resolve to Right"
    );
    let BlockIR::Paragraph(p1) = &ir.sections[0].blocks[1] else {
        panic!("expected second paragraph");
    };
    let inline_imgs: Vec<(f64, f64)> = p1
        .inlines
        .iter()
        .filter_map(|i| match i {
            InlineIR::InlineImage(im) => Some((im.width_pt, im.height_pt)),
            _ => None,
        })
        .collect();
    assert_eq!(inline_imgs.len(), 2, "both r:link without wp:extent and VML o:relid must extract");
    assert!((inline_imgs[0].0 - 72.0).abs() < 0.5 && (inline_imgs[0].1 - 36.0).abs() < 0.5);
    assert!((inline_imgs[1].0 - 72.0).abs() < 0.5 && (inline_imgs[1].1 - 36.0).abs() < 0.5);
    // Unsigned 32-bit `4294961151` decodes to `-6145` -> delta ~= -1.5pt, not +1e6pt or 0.
    let delta = ir.sections[0].doc_grid_char_delta_pt.expect("charSpace delta");
    assert!(delta < -1.0 && delta > -2.0, "expected ~-1.5pt charSpace delta, got {delta}");
}

#[test]
fn template_defaults_without_styles_supply_12pt_complex_script_metrics() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://purl.oclc.org/ooxml/wordprocessingml/main" w:conformance="strict">
  <w:body>
    <w:p><w:pPr><w:bidi/></w:pPr><w:r><w:rPr><w:rtl/></w:rPr><w:t>اختبار</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://purl.oclc.org/ooxml/officeDocument/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let bytes = build_test_docx(&[("_rels/.rels", rels_root), ("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    let InlineIR::Text(run) = &p.inlines[0] else {
        panic!("expected text run");
    };
    assert!(
        (run.style.size_pt - 12.0).abs() < 0.1,
        "RTL run without styles.xml must inherit 12pt template default, got {}",
        run.style.size_pt
    );
}

#[test]
fn vml_right_aligned_shape_no_double_offset() {
    let png = sample_1x1_png();
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:v="urn:schemas-microsoft-com:vml">
  <w:body>
    <w:p>
      <w:r><w:pict>
        <v:shape style="position:absolute;width:100pt;height:50pt;mso-position-horizontal:right;mso-position-horizontal-relative:margin;mso-position-vertical:top;mso-position-vertical-relative:paragraph">
          <v:imagedata r:id="rIdImg"/>
        </v:shape>
      </w:pict></w:r>
      <w:r><w:t>Body text alongside a right-aligned VML floating image.</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdImg" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/img.png"/>
</Relationships>"#;
    let bytes = build_test_docx_bytes(&[
        ("word/document.xml", doc_xml.as_bytes()),
        ("word/_rels/document.xml.rels", rels_xml.as_bytes()),
        ("word/media/img.png", &png),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    let img_x = pag.pages[0]
        .fg_ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::Image { x, .. } => Some(*x),
            _ => None,
        })
        .expect("VML floating image must render");
    // Page width 595.3pt, margins 72pt -> right margin 523.3pt, width 100pt -> x ~= 423.3pt.
    assert!(
        (img_x - 423.3).abs() < 1.0,
        "right-aligned VML image must sit at ~423.3pt without double offset, got {img_x:.2}"
    );
}

#[test]
fn strict_anchor_alternate_content_position_and_wne_textbox_content() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://purl.oclc.org/ooxml/wordprocessingml/main"
            xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"
            xmlns:wp="http://purl.oclc.org/ooxml/drawingml/wordprocessingDrawing"
            xmlns:wp14="http://schemas.microsoft.com/office/word/2010/wordprocessingDrawing"
            xmlns:a="http://purl.oclc.org/ooxml/drawingml/main"
            xmlns:wne="http://schemas.microsoft.com/office/word/2006/wordml"
            mc:Ignorable="wp14 wne"
            w:conformance="strict">
  <w:body>
    <w:p>
      <w:r><w:drawing>
        <wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="100" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
          <wp:simplePos x="0" y="0"/>
          <mc:AlternateContent>
            <mc:Choice Requires="wp14"><wp:positionH relativeFrom="page"><wp14:pctPosHOffset>50%</wp14:pctPosHOffset></wp:positionH></mc:Choice>
            <mc:Fallback><wp:positionH relativeFrom="page"><wp:posOffset>2540000</wp:posOffset></wp:positionH></mc:Fallback>
          </mc:AlternateContent>
          <mc:AlternateContent>
            <mc:Choice Requires="wp14"><wp:positionV relativeFrom="page"><wp14:pctPosVOffset>25%</wp14:pctPosVOffset></wp:positionV></mc:Choice>
            <mc:Fallback><wp:positionV relativeFrom="page"><wp:posOffset>1905000</wp:posOffset></wp:positionV></mc:Fallback>
          </mc:AlternateContent>
          <wp:extent cx="1828800" cy="457200"/>
          <wp:wrapNone/>
          <wp:docPr id="5" name="StrictBox"/>
          <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
            <wp:wsp>
              <wp:cNvSpPr txBox="1"/>
              <wp:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="1828800" cy="457200"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></wp:spPr>
              <wp:txbx><wne:txbxContent><w:p><w:r><w:t>Strict Cover Box</w:t></w:r></w:p></wne:txbxContent></wp:txbx>
              <wp:bodyPr/>
            </wp:wsp>
          </a:graphicData></a:graphic>
        </wp:anchor>
      </w:drawing></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    assert_eq!(p.anchored_textboxes.len(), 1, "Strict wp:wsp + wne:txbxContent must extract");
    let tb = &p.anchored_textboxes[0];
    assert_eq!(tb.rel_h, AnchorRelH::Page);
    assert_eq!(tb.rel_v, AnchorRelV::Page);
    // Fallback posOffset = 2540000 EMU = 200pt, 1905000 EMU = 150pt.
    assert!((tb.offset_x_pt - 200.0).abs() < 0.5, "expected x=200pt, got {}", tb.offset_x_pt);
    assert!((tb.offset_y_pt - 150.0).abs() < 0.5, "expected y=150pt, got {}", tb.offset_y_pt);
    assert_eq!(tb.blocks.len(), 1);
}

#[test]
fn nonword_framepr_text_anchor_style_inheritance_and_table_band_size() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdSt" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#;
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="SideCallout">
    <w:name w:val="SideCallout"/>
    <w:pPr>
      <w:framePr w:w="3000" w:h="1200" w:hRule="atLeast" w:hSpace="180" w:vSpace="120" w:wrap="around" w:hAnchor="margin" w:vAnchor="text" w:xAlign="right" w:y="0"/>
      <w:shd w:val="clear" w:fill="F5F5F5"/>
    </w:pPr>
  </w:style>
  <w:style w:type="table" w:styleId="NoBandSizeGrid">
    <w:name w:val="NoBandSizeGrid"/>
    <w:tblStylePr w:type="firstRow"><w:tcPr><w:shd w:val="clear" w:fill="4472C4"/></w:tcPr></w:tblStylePr>
    <w:tblStylePr w:type="band1Horz"><w:tcPr><w:shd w:val="clear" w:fill="D9E1F2"/></w:tcPr></w:tblStylePr>
  </w:style>
</w:styles>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="SideCallout"/></w:pPr><w:r><w:t>Callout inherited from style</w:t></w:r></w:p>
    <w:p><w:r><w:t>Body text wrapping to the left of the right-aligned text-anchored frame across multiple lines so wrap narrowing is verified cleanly.</w:t></w:r></w:p>
    <w:tbl>
      <w:tblPr><w:tblStyle w:val="NoBandSizeGrid"/><w:tblW w:w="5000" w:type="pct"/><w:tblLook w:val="04A0" w:firstRow="1" w:noHBand="0" w:noVBand="1"/></w:tblPr>
      <w:tr><w:tc><w:p><w:r><w:t>Header</w:t></w:r></w:p></w:tc></w:tr>
      <w:tr><w:tc><w:p><w:r><w:t>Body 1</w:t></w:r></w:p></w:tc></w:tr>
      <w:tr><w:tc><w:p><w:r><w:t>Body 2</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", rels_root),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/styles.xml", styles_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(fp_p) = &ir.sections[0].blocks[0] else {
        panic!("expected frame paragraph");
    };
    assert!(fp_p.frame_pr.is_some(), "framePr must inherit from paragraph style");
    let BlockIR::Table(tbl) = &ir.sections[0].blocks[2] else {
        panic!("expected table");
    };
    assert!(tbl.rows[0].cells[0].bg_color.is_some(), "firstRow shading must apply");
    assert!(
        tbl.rows[1].cells[0].bg_color.is_none(),
        "band1Horz without tblStyleRowBandSize must remain unshaded per ECMA-376"
    );

    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    // Frame background must render in fg_ops on the right side (x > 300pt), while body lines stay < 370pt.
    let frame_bg_x = pag.pages[0]
        .fg_ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::FillRect { x, .. } => Some(*x),
            _ => None,
        })
        .expect("framePr background rect must render");
    assert!(frame_bg_x > 350.0, "right-aligned framePr must sit near right margin, got x={frame_bg_x:.1}");
    let first_body_y = pag.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("Body") => Some(*baseline_y),
            _ => None,
        })
        .expect("body text must render");
    assert!(first_body_y < 100.0, "body text must flow beside text-anchored frame at top, got y={first_body_y:.1}");
}

#[test]
fn nonword_floating_table_gap_exact_tcmar_floor_and_thai_last_line() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="14"/></w:compat>
</w:settings>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdSet" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:spacing w:after="200"/></w:pPr><w:r><w:t>Heading before floating table</w:t></w:r></w:p>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="3000" w:type="dxa"/>
        <w:tblpPr w:leftFromText="180" w:rightFromText="180" w:vertAnchor="text" w:horzAnchor="margin" w:tblpXSpec="right" w:tblpY="0"/>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="3000"/></w:tblGrid>
      <w:tr><w:trPr><w:trHeight w:val="70" w:hRule="exact"/></w:trPr>
        <w:tc><w:tcPr><w:tcW w:w="3000" w:type="dxa"/><w:shd w:val="clear" w:fill="264653"/><w:tcMar><w:top w:w="80" w:type="dxa"/><w:bottom w:w="80" w:type="dxa"/></w:tcMar></w:tcPr><w:p/></w:tc>
      </w:tr>
    </w:tbl>
    <w:p><w:r><w:t>Body after floating table</w:t></w:r></w:p>
    <w:p><w:pPr><w:jc w:val="thaiDistribute"/></w:pPr>
      <w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>เอกสารทดสอบการจัดหน้าข้อความภาษาไทยแบบกระจายเพื่อให้ตรวจสอบความแม่นยำของการตัดคำและการจัดแนว</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", rels_root),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/settings.xml", settings_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);

    // 1. Exact row height 3.5pt with 8pt tcMar must floor at 8pt, not sum to 11.5pt.
    let bar_h = pag.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::FillRect { h, .. } => Some(*h),
            _ => None,
        })
        .expect("exact table row fill must render");
    assert!((bar_h - 8.0).abs() < 0.5, "exact row height <= v_mar must floor at ~8pt, got {bar_h:.2}");

    // 2. Side-wrapped floating table must preserve preceding paragraph space_after (10pt).
    let head_y = pag.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("Heading") => Some(*baseline_y),
            _ => None,
        })
        .unwrap();
    let body_y = pag.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("Body") => Some(*baseline_y),
            _ => None,
        })
        .unwrap();
    assert!(
        body_y - head_y >= 24.0,
        "body paragraph after side-wrapped tblpPr must preserve heading space_after, delta={:.2}",
        body_y - head_y
    );

    // 3. Last short line of thaiDistribute paragraph must NOT stretch across full column width (right edge ~523pt).
    let mut thai_lines: Vec<(f64, f64)> = Vec::new();
    for op in &pag.pages[0].ops {
        if let DrawCmd::TextSegment { x, baseline_y, seg } = op {
            if seg.text.chars().any(|c| ('\u{0E00}'..='\u{0E7F}').contains(&c)) {
                if let Some(entry) = thai_lines.iter_mut().find(|(y, _)| (*y - *baseline_y).abs() < 1.5) {
                    entry.1 = entry.1.max(*x + seg.width_pt);
                } else {
                    thai_lines.push((*baseline_y, *x + seg.width_pt));
                }
            }
        }
    }
    assert!(thai_lines.len() >= 2, "Thai sample must wrap onto >= 2 lines, got {}", thai_lines.len());
    let first_right = thai_lines[0].1;
    let last_right = thai_lines.last().unwrap().1;
    assert!(
        first_right > 500.0 && last_right < first_right - 35.0,
        "last short line of thaiDistribute must stay compact rather than stretching to full margin, got first={first_right:.1} last={last_right:.1}"
    );
}

#[test]
fn missing_settings_package_skips_overhang_and_resolves_cjk_first_line_chars_from_run() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:ind w:firstLineChars="200"/></w:pPr>
      <w:r><w:rPr><w:sz w:val="21"/></w:rPr><w:t>中文首行缩进两字符测试段落。</w:t></w:r>
    </w:p>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="5000" w:type="pct"/>
        <w:tblCellMar><w:left w:w="180" w:type="dxa"/><w:right w:w="180" w:type="dxa"/></w:tblCellMar>
      </w:tblPr>
      <w:tr><w:tc><w:p><w:r><w:t>No overhang cell</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
      <w:docGrid w:type="lines" w:linePitch="312"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("_rels/.rels", rels_root), ("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    // 200 hundredths of a 10.5pt char = 21.0pt (not 24.0pt from 12pt template fallback).
    assert!(
        (p.ind_first_line_pt - 21.0).abs() < 0.25,
        "firstLineChars without styles.xml must use run font size 10.5pt -> 21pt, got {:.2}",
        p.ind_first_line_pt
    );
    let BlockIR::Table(tbl) = &ir.sections[0].blocks[1] else {
        panic!("expected table");
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let grid = super::table_layout::resolve_table_grid(tbl, 451.3, false, &ir.settings, &mut pool, &mut mb, None);
    assert!(
        grid.table_x_offset_pt.abs() < 0.5,
        "package without settings.xml must not apply legacy negative left overhang, got {:.2}",
        grid.table_x_offset_pt
    );
}

#[test]
fn odd_even_section_breaks_insert_unheaded_blank_pages_and_format_roman_page_fields() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdH" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
</Relationships>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:evenAndOddHeaders/>
</w:settings>"#;
    let hdr_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p>
    <w:r><w:t>HDR:</w:t></w:r>
    <w:r><w:fldChar w:fldCharType="begin"/></w:r>
    <w:r><w:instrText> PAGE </w:instrText></w:r>
    <w:r><w:fldChar w:fldCharType="separate"/></w:r>
    <w:r><w:t>1</w:t></w:r>
    <w:r><w:fldChar w:fldCharType="end"/></w:r>
    <w:r><w:t>/</w:t></w:r>
    <w:r><w:fldChar w:fldCharType="begin"/></w:r>
    <w:r><w:instrText> SECTIONPAGES </w:instrText></w:r>
    <w:r><w:fldChar w:fldCharType="separate"/></w:r>
    <w:r><w:t>1</w:t></w:r>
    <w:r><w:fldChar w:fldCharType="end"/></w:r>
  </w:p>
</w:hdr>"#;
    // Sec 0 (p1, odd): cover -> Sec 1 (oddPage + start=3 lowerRoman): blank p2 (no header!), content on p3 ("iii/1")
    // -> Sec 2 (nextPage + start=1 decimal, evenAndOddHeaders=true): blank p4 (no header!), content on p5 ("1/2") + p6 ("2/2").
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:p><w:r><w:t>Cover</w:t></w:r></w:p>
    <w:p><w:pPr><w:sectPr>
      <w:headerReference w:type="default" r:id="rIdH"/>
      <w:headerReference w:type="even" r:id="rIdH"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
    </w:sectPr></w:pPr></w:p>
    <w:p><w:r><w:t>Preface</w:t></w:r></w:p>
    <w:p><w:pPr><w:sectPr>
      <w:type w:val="oddPage"/>
      <w:pgNumType w:fmt="lowerRoman" w:start="3"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
    </w:sectPr></w:pPr></w:p>
    <w:p><w:r><w:t>Chapter 1</w:t></w:r></w:p>
    <w:p><w:r><w:br w:type="page"/></w:r><w:r><w:t>Chapter 1 page 2</w:t></w:r></w:p>
    <w:sectPr>
      <w:type w:val="nextPage"/>
      <w:pgNumType w:fmt="decimal" w:start="1"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", rels_root),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/settings.xml", settings_xml),
        ("word/header1.xml", hdr_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);

    assert_eq!(pag.pages.len(), 6, "expected 6 physical pages (2 inserted blanks)");
    let page_text = |pi: usize| -> String {
        pag.pages[pi]
            .ops
            .iter()
            .filter_map(|op| match op {
                DrawCmd::TextSegment { seg, .. } => Some(seg.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("")
    };
    assert!(page_text(1).is_empty(), "inserted blank page 2 must have no header, got {:?}", page_text(1));
    assert!(page_text(2).contains("HDR:iii/1"), "page 3 must render lowerRoman page & section pages, got {:?}", page_text(2));
    assert!(page_text(3).is_empty(), "inserted duplex blank page 4 must have no header, got {:?}", page_text(3));
    assert!(page_text(4).contains("HDR:1/2"), "page 5 must render 1/2, got {:?}", page_text(4));
    assert!(page_text(5).contains("HDR:2/2"), "page 6 must render 2/2, got {:?}", page_text(5));
}

#[test]
fn section_valign_bottom_and_center_shift_body_without_moving_headers() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdH" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
</Relationships>"#;
    let hdr_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>TopHeader</w:t></w:r></w:p>
</w:hdr>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:p><w:r><w:t>CenteredTitle</w:t></w:r></w:p>
    <w:p><w:pPr><w:sectPr>
      <w:headerReference w:type="default" r:id="rIdH"/>
      <w:vAlign w:val="center"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
    </w:sectPr></w:pPr></w:p>
    <w:p><w:r><w:t>BottomNote</w:t></w:r></w:p>
    <w:sectPr>
      <w:type w:val="nextPage"/>
      <w:vAlign w:val="bottom"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", rels_root),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/header1.xml", hdr_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 2);

    let find_y = |pi: usize, needle: &str| -> f64 {
        pag.pages[pi]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains(needle) => Some(*baseline_y),
                _ => None,
            })
            .expect(needle)
    };
    let h0 = find_y(0, "TopHeader");
    let c0 = find_y(0, "CenteredTitle");
    let h1 = find_y(1, "TopHeader");
    let b1 = find_y(1, "BottomNote");
    assert!(h0 < 65.0 && h1 < 65.0, "headers must stay near top margin, got h0={h0:.1}, h1={h1:.1}");
    assert!(c0 > 350.0 && c0 < 450.0, "vAlign=center must place body near vertical middle, got {c0:.1}");
    assert!(b1 > 690.0 && b1 < 730.0, "vAlign=bottom must place body near bottom margin, got {b1:.1}");
}

#[test]
fn next_column_section_break_and_multicolumn_balanced_footnotes_with_sep() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdF" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes" Target="footnotes.xml"/>
</Relationships>"#;
    let footnotes_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:footnote>
  <w:footnote w:id="1"><w:p><w:r><w:t>FN_ONE</w:t></w:r></w:p></w:footnote>
  <w:footnote w:id="2"><w:p><w:r><w:t>FN_TWO</w:t></w:r></w:p></w:footnote>
  <w:footnote w:id="3"><w:p><w:r><w:t>FN_THREE</w:t></w:r></w:p></w:footnote>
  <w:footnote w:id="4"><w:p><w:r><w:t>FN_FOUR</w:t></w:r></w:p></w:footnote>
</w:footnotes>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Alpha</w:t><w:footnoteReference w:id="1"/></w:r></w:p>
    <w:p><w:r><w:t>Beta</w:t><w:footnoteReference w:id="2"/></w:r></w:p>
    <w:p><w:r><w:t>Gamma</w:t><w:footnoteReference w:id="3"/></w:r></w:p>
    <w:p><w:r><w:t>Delta</w:t><w:footnoteReference w:id="4"/></w:r></w:p>
    <w:p><w:pPr><w:sectPr>
      <w:cols w:num="2" w:space="720" w:sep="1"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr></w:pPr></w:p>
    <w:p><w:r><w:t>AfterContinuous</w:t></w:r></w:p>
    <w:sectPr>
      <w:type w:val="continuous"/>
      <w:cols w:num="1"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", rels_root),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/footnotes.xml", footnotes_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 1);

    let find_pos = |needle: &str| -> (f64, f64) {
        pag.pages[0]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { x, baseline_y, seg } if seg.text.contains(needle) => Some((*x, *baseline_y)),
                _ => None,
            })
            .expect(needle)
    };
    let (xa, _) = find_pos("Alpha");
    let (xb, _) = find_pos("Beta");
    let (xg, _) = find_pos("Gamma");
    assert!((xa - xb).abs() < 2.0, "Alpha and Beta must balance into column 0, got xa={xa:.1}, xb={xb:.1}");
    assert!(xg > xa + 180.0, "Gamma must balance into column 1, got xa={xa:.1}, xg={xg:.1}");

    let (xf1, yf1) = find_pos("FN_ONE");
    let (xf3, yf3) = find_pos("FN_THREE");
    assert!(xf3 > xf1 + 180.0, "footnotes in 2-col section must balance into 2 columns, got xf1={xf1:.1}, xf3={xf3:.1}");
    assert!((yf1 - yf3).abs() < 2.0, "footnote column 0 and column 1 must align at top, got yf1={yf1:.1}, yf3={yf3:.1}");

    let vert_seps = pag.pages[0]
        .ops
        .iter()
        .filter(|op| matches!(op, DrawCmd::StrokeLine { x1, x2, y1, y2, .. } if (x1 - x2).abs() < 0.5 && (y2 - y1).abs() > 8.0))
        .count();
    assert_eq!(vert_seps, 2, "expected 1 body column separator + 1 footnote column separator, got {vert_seps}");
}

#[test]
fn continuous_section_overflow_preserves_space_before_and_carrier_after_collapse() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:spacing w:after="120"/></w:pPr><w:r><w:t>HeadingOut</w:t></w:r></w:p>
    <w:p><w:pPr><w:spacing w:before="120" w:after="0"/><w:sectPr>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr></w:pPr></w:p>
    <w:p><w:pPr><w:spacing w:before="120" w:after="0"/></w:pPr><w:r><w:t>FirstInCols</w:t></w:r></w:p>
    <w:sectPr>
      <w:type w:val="continuous"/>
      <w:cols w:num="2" w:space="720"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("_rels/.rels", rels_root), ("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    let find_y = |needle: &str| -> f64 {
        pag.pages[0]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains(needle) => Some(*baseline_y),
                _ => None,
            })
            .expect(needle)
    };
    let dy = find_y("FirstInCols") - find_y("HeadingOut");
    // Single line (~13.8pt) + 6pt outgoing after + 6pt incoming before = ~25.8pt (not collapsed to ~19.8pt).
    assert!(dy >= 24.0, "zero-after empty carrier must not collapse incoming 6pt before with outgoing 6pt after, dy={dy:.2}");
}

#[test]
fn leading_column_break_preserves_space_before_same_page_and_suppresses_on_new_page() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>ColOneStart</w:t></w:r></w:p>
    <w:p>
      <w:pPr><w:spacing w:before="360"/></w:pPr>
      <w:r><w:br w:type="column"/></w:r>
      <w:r><w:t>ColTwoAfterBreak</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="360"/></w:pPr>
      <w:r><w:br w:type="column"/></w:r>
      <w:r><w:t>NextPageColOne</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:cols w:num="2" w:space="720"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("_rels/.rels", rels_root), ("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 2, "second column break from col 1 must open page 2");

    let find_pos = |pi: usize, needle: &str| -> (f64, f64) {
        pag.pages[pi]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { x, baseline_y, seg } if seg.text.contains(needle) => {
                    Some((*x, *baseline_y))
                }
                _ => None,
            })
            .expect(needle)
    };
    let (x1, y1) = find_pos(0, "ColOneStart");
    let (x2, y2) = find_pos(0, "ColTwoAfterBreak");
    let (x3, y3) = find_pos(1, "NextPageColOne");
    assert!(x2 > x1 + 180.0, "ColTwoAfterBreak must land in col 2 (x1={x1:.1}, x2={x2:.1})");
    assert!(
        (y2 - y1) >= 16.0 && (y2 - y1) <= 20.0,
        "leading column break on same page must keep 18pt space_before, got dy={:.2}",
        y2 - y1
    );
    assert!(x3 < x1 + 5.0, "NextPageColOne must land in col 1 of page 2 (x3={x3:.1})");
    assert!(
        (y3 - y1).abs() < 1.5,
        "leading column break advancing to a new page must suppress space_before (y1={y1:.2}, y3={y3:.2})"
    );
}

#[test]
fn text_wrapping_clear_break_clears_float_without_blank_line() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
  <w:body>
    <w:p>
      <w:r>
        <w:drawing>
          <wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="1" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
            <wp:simplePos x="0" y="0"/>
            <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
            <wp:extent cx="1524000" cy="1016000"/>
            <wp:wrapSquare wrapText="bothSides"/>
            <wp:docPr id="1" name="FloatBox"/>
            <a:graphic>
              <a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
                <wps:wsp>
                  <wps:spPr><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></wps:spPr>
                  <wps:txbx><w:txbxContent><w:p><w:r><w:t>Box</w:t></w:r></w:p></w:txbxContent></wps:txbx>
                </wps:wsp>
              </a:graphicData>
            </a:graphic>
          </wp:anchor>
        </w:drawing>
      </w:r>
      <w:r><w:t>BesideFloat</w:t></w:r>
    </w:p>
    <w:p>
      <w:r><w:br w:type="textWrapping" w:clear="all"/></w:r>
      <w:r><w:t>BelowFloatLine</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("_rels/.rels", rels_root), ("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 1);
    let find_pos = |needle: &str| -> (f64, f64) {
        pag.pages[0]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { x, baseline_y, seg } if seg.text.contains(needle) => {
                    Some((*x, *baseline_y))
                }
                _ => None,
            })
            .expect(needle)
    };
    let (xb, yb) = find_pos("BesideFloat");
    let (xc, yc) = find_pos("BelowFloatLine");
    // Float is 120pt wide x 80pt tall at top margin y=72pt (bottom at 152pt).
    assert!(xb > 180.0, "BesideFloat must wrap to the right of the 120pt square float, got x={xb:.1}");
    assert!(xc < 80.0, "BelowFloatLine must return to the left margin after clear=all, got x={xc:.1}");
    assert!(
        yc >= 152.0 && yc < 178.0,
        "leading clear=all must land directly below float bottom (152pt) without extra blank line, got y={yc:.1} (beside y={yb:.1})"
    );
}

#[test]
fn mid_paragraph_anchor_defers_to_continuation_page_on_split() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let long_a = "FirstHalfWord ".repeat(65);
    let long_b = "SecondHalfWord ".repeat(14);
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
  <w:body>
    <w:p>
      <w:r><w:t>{long_a}</w:t></w:r>
      <w:r>
        <w:drawing>
          <wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="1" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
            <wp:simplePos x="0" y="0"/>
            <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="margin"><wp:posOffset>0</wp:posOffset></wp:positionV>
            <wp:extent cx="1524000" cy="635000"/>
            <wp:wrapTopAndBottom/>
            <wp:docPr id="1" name="DeferredBox"/>
            <a:graphic>
              <a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
                <wps:wsp>
                  <wps:spPr><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></wps:spPr>
                  <wps:txbx><w:txbxContent><w:p><w:r><w:t>DEFTAG</w:t></w:r></w:p></w:txbxContent></wps:txbx>
                </wps:wsp>
              </a:graphicData>
            </a:graphic>
          </wp:anchor>
        </w:drawing>
      </w:r>
      <w:r><w:t>{long_b}</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="7200" w:h="4600"/>
      <w:pgMar w:top="720" w:right="720" w:bottom="720" w:left="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#
    );
    let bytes = build_test_docx(&[("_rels/.rels", rels_root), ("word/document.xml", &doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert!(pag.pages.len() >= 2, "compact page must split the long paragraph across >=2 pages");

    fn cmd_contains_text(cmd: &DrawCmd, needle: &str) -> bool {
        match cmd {
            DrawCmd::TextSegment { seg, .. } => seg.text.contains(needle),
            DrawCmd::ClipRect { ops, .. } | DrawCmd::RotatedGroup { ops, .. } => {
                ops.iter().any(|c| cmd_contains_text(c, needle))
            }
            _ => false,
        }
    }
    let has_tag = |pi: usize| -> bool {
        pag.pages[pi]
            .ops
            .iter()
            .chain(pag.pages[pi].fg_ops.iter())
            .chain(pag.pages[pi].bg_ops.iter())
            .any(|op| cmd_contains_text(op, "DEFTAG"))
    };
    assert!(!has_tag(0), "mid-paragraph anchor past page-1 overflow must not appear on page 1");
    assert!(
        (1..pag.pages.len()).any(&has_tag),
        "mid-paragraph anchor must be deferred onto a continuation page (total pages={})",
        pag.pages.len()
    );
}

#[test]
fn page_anchored_wrapping_frame_two_pass_and_zero_width_empty_frame_ignored() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>FirstColLeadLine</w:t></w:r></w:p>
    <w:p><w:pPr><w:framePr w:w="0" w:h="0" w:vAnchor="margin" w:hAnchor="margin" w:xAlign="right" w:yAlign="top"/></w:pPr></w:p>
    <w:p>
      <w:r><w:br w:type="column"/></w:r>
      <w:r><w:t>SecondColLead</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:framePr w:w="6000" w:h="1200" w:hRule="exact" w:wrap="around" w:hAnchor="margin" w:vAnchor="margin" w:x="0" w:y="0"/>
      </w:pPr>
      <w:r><w:t>TopBannerFrame</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:cols w:num="2" w:space="720"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("_rels/.rels", rels_root), ("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 1);
    let find_y = |needle: &str| -> f64 {
        pag.pages[0]
            .ops
            .iter()
            .chain(pag.pages[0].fg_ops.iter())
            .find_map(|op| match op {
                DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains(needle) => {
                    Some(*baseline_y)
                }
                _ => None,
            })
            .expect(needle)
    };
    let y_banner = find_y("TopBannerFrame");
    let y_col1 = find_y("FirstColLeadLine");
    // TopBannerFrame sits at y=72..132pt across col 1 (300pt wide); two-pass preseed must push FirstColLeadLine below 132pt.
    assert!(y_banner < 100.0, "TopBannerFrame must sit at top margin, got y={y_banner:.1}");
    assert!(
        y_col1 >= 132.0,
        "two-pass page-anchored wrapping frame must displace earlier column 1 text below frame bottom (132pt), got y={y_col1:.1}"
    );

    // Zero-size empty framePr alone must NOT displace body text from the top margin.
    let zero_doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>NormalTopLine</w:t></w:r></w:p>
    <w:p><w:pPr><w:framePr w:w="0" w:h="0" w:vAnchor="margin" w:hAnchor="margin" w:xAlign="right" w:yAlign="top"/></w:pPr></w:p>
    <w:sectPr>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let z_bytes = build_test_docx(&[("_rels/.rels", rels_root), ("word/document.xml", zero_doc)]);
    let z_ir = extract_docx_bytes_to_ir(&z_bytes, &CompileOptions::default()).expect("ir");
    let mut z_pool = FontPool::new(&z_ir.embedded_fonts);
    let mut z_mb = MathFallbackBank::new_native(z_ir.settings.compatibility_mode);
    let z_pag = paginate_document(&z_ir, &mut z_pool, &mut z_mb);
    let y_top = z_pag.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("NormalTopLine") => {
                Some(*baseline_y)
            }
            _ => None,
        })
        .expect("NormalTopLine");
    assert!(y_top < 92.0, "empty zero-size framePr must not push NormalTopLine down, got y={y_top:.1}");
}

#[test]
fn balanced_drop_cap_contextual_col_after_and_explicit_dxa_grid_table() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdS" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#;
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="ListItem">
    <w:name w:val="ListItem"/>
    <w:pPr><w:contextualSpacing/><w:spacing w:after="280"/></w:pPr>
  </w:style>
</w:styles>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="ListItem"/></w:pPr><w:r><w:t>ItemOne</w:t></w:r></w:p>
    <w:p><w:pPr><w:pStyle w:val="ListItem"/></w:pPr><w:r><w:t>ItemTwo</w:t></w:r></w:p>
    <w:p><w:pPr><w:pStyle w:val="ListItem"/></w:pPr><w:r><w:t>ItemThree</w:t></w:r></w:p>
    <w:p><w:pPr><w:pStyle w:val="ListItem"/></w:pPr><w:r><w:t>ItemFour</w:t></w:r></w:p>
    <w:p><w:pPr><w:sectPr>
      <w:cols w:num="2" w:space="720"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr></w:pPr></w:p>
    <w:p><w:r><w:t>AfterListSection</w:t></w:r></w:p>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="9360" w:type="dxa"/>
        <w:tblLayout w:type="autofit"/>
      </w:tblPr>
      <w:tblGrid>
        <w:gridCol w:w="7000"/>
        <w:gridCol w:w="2360"/>
      </w:tblGrid>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>LeftCol</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="1500" w:type="dxa"/></w:tcPr><w:p><w:pPr><w:jc w:val="right"/></w:pPr><w:r><w:t>RightPageNum</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr>
      <w:type w:val="continuous"/>
      <w:cols w:num="1"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", rels_root),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/styles.xml", styles_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 1);
    let find_pos = |needle: &str| -> (f64, f64) {
        pag.pages[0]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { x, baseline_y, seg } if seg.text.contains(needle) => {
                    Some((*x, *baseline_y))
                }
                _ => None,
            })
            .expect(needle)
    };
    let (_, y_i2) = find_pos("ItemTwo");
    let (_, y_after) = find_pos("AfterListSection");
    // ItemFour (last item of section) keeps its 14pt after, while ItemTwo (col 0) suppresses after
    // via contextualSpacing before ItemThree; AfterListSection must sit right after ItemFour + 14pt.
    assert!(
        (y_after - y_i2) >= 24.0 && (y_after - y_i2) <= 34.0,
        "contextualSpacing in col 0 must not double trailing section gap (y_i2={y_i2:.1}, y_after={y_after:.1})"
    );
    let (x_right, _) = find_pos("RightPageNum");
    // tblW=9360 dxa (468pt) == gridCol sum (350+118pt) starting at x=72pt => right edge ~540pt.
    assert!(
        x_right > 440.0,
        "AutoFit table with explicit tblW matching tblGrid must expand to grid widths despite stale tcW (x_right={x_right:.1})"
    );
}

#[test]
fn table_cell_vanished_empty_paragraph_collapses_height_without_collapsing_vanished_only_cell() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr><w:tblW w:w="9000" w:type="dxa"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="9000"/></w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcW w:w="9000" w:type="dxa"/></w:tcPr>
          <w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>TOP_CELL_LINE</w:t></w:r></w:p>
          <w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="480" w:lineRule="auto"/><w:rPr><w:vanish/></w:rPr></w:pPr><w:r><w:rPr><w:vanish/></w:rPr></w:r></w:p>
          <w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>BOTTOM_CELL_LINE</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcW w:w="9000" w:type="dxa"/></w:tcPr>
          <w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/><w:rPr><w:vanish/></w:rPr></w:pPr><w:r><w:rPr><w:vanish/></w:rPr></w:r></w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcW w:w="9000" w:type="dxa"/></w:tcPr>
          <w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>AFTER_VANISHED_ROW</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1134" w:right="1134" w:bottom="1134" w:left="1134"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);

    let find_y = |needle: &str| -> f64 {
        pag.pages[0]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains(needle) => {
                    Some(*baseline_y)
                }
                _ => None,
            })
            .expect(needle)
    };
    let y_top = find_y("TOP_CELL_LINE");
    let y_bot = find_y("BOTTOM_CELL_LINE");
    let y_after = find_y("AFTER_VANISHED_ROW");

    assert!(
        (y_bot - y_top) < 18.0,
        "vanished empty paragraph inside non-empty cell must collapse to 0pt, got gap={:.2}pt",
        y_bot - y_top
    );
    assert!(
        (y_after - y_bot) > 20.0,
        "cell containing only a vanished paragraph must preserve non-zero row height, got {:.2}pt",
        y_after - y_bot
    );
}

#[test]
fn floating_table_square_wrap_preserves_preceding_paragraph_space_after() {
    let make_doc = |with_float: bool| {
        let float_xml = if with_float {
            r#"<w:tbl>
      <w:tblPr>
        <w:tblpPr w:leftFromText="180" w:rightFromText="180" w:vertAnchor="text" w:horzAnchor="margin" w:tblpXSpec="right" w:tblpY="0"/>
        <w:tblW w:w="2800" w:type="dxa"/>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="2800"/></w:tblGrid>
      <w:tr><w:tc><w:tcPr><w:tcW w:w="2800" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>SIDE_FLOAT</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>"#
        } else {
            ""
        };
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:spacing w:before="0" w:after="240" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>BEFORE_FLOAT</w:t></w:r></w:p>
    {float_xml}
    <w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>AFTER_FLOAT</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1134" w:right="1134" w:bottom="1134" w:left="1134"/></w:sectPr>
  </w:body>
</w:document>"#
        )
    };

    let measure_gap = |with_float: bool| -> f64 {
        let bytes = build_test_docx(&[("word/document.xml", &make_doc(with_float))]);
        let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let pag = paginate_document(&ir, &mut pool, &mut mb);
        let find_y = |needle: &str| -> f64 {
            pag.pages[0]
                .ops
                .iter()
                .find_map(|op| match op {
                    DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains(needle) => {
                        Some(*baseline_y)
                    }
                    _ => None,
                })
                .expect(needle)
        };
        find_y("AFTER_FLOAT") - find_y("BEFORE_FLOAT")
    };

    let gap_plain = measure_gap(false);
    let gap_with_float = measure_gap(true);
    assert!(
        (gap_with_float - gap_plain).abs() < 0.5,
        "side-wrapped floating table must preserve preceding paragraph space_after: plain={gap_plain:.2}pt, with_float={gap_with_float:.2}pt"
    );
}

#[test]
fn font_availability_guard_rejects_text_without_fonts() {
    assert!(super::validate_font_availability(true, 0, false).is_err());
    assert!(super::validate_font_availability(false, 0, false).is_ok());
    assert!(super::validate_font_availability(true, 1, false).is_ok());
    assert!(super::validate_font_availability(true, 0, true).is_ok());

    let text_doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Hello</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1134" w:right="1134" w:bottom="1134" w:left="1134"/></w:sectPr>
  </w:body>
</w:document>"#;
    let empty_doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p/>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1134" w:right="1134" w:bottom="1134" w:left="1134"/></w:sectPr>
  </w:body>
</w:document>"#;
    let ir_text = extract_docx_bytes_to_ir(
        &build_test_docx(&[("word/document.xml", text_doc)]),
        &CompileOptions::default(),
    )
    .expect("ir_text");
    let ir_empty = extract_docx_bytes_to_ir(
        &build_test_docx(&[("word/document.xml", empty_doc)]),
        &CompileOptions::default(),
    )
    .expect("ir_empty");
    assert!(super::ir_has_visible_text(&ir_text));
    assert!(!super::ir_has_visible_text(&ir_empty));
}

#[test]
fn retroactive_float_wrap_and_tall_inline_line_rebreak() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdImg" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/box.svg"/>
</Relationships>"#;
    let svg_box = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="100"><rect width="100" height="100" fill="#2266aa"/></svg>"##;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
  <w:body>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>
      <w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>Leading inline picture prefix text </w:t></w:r>
      <w:r>
        <w:drawing>
          <wp:inline distT="0" distB="0" distL="0" distR="0">
            <wp:extent cx="2286000" cy="1270000"/>
            <wp:docPr id="1" name="InlineBox"/>
            <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <pic:pic>
                <pic:nvPicPr><pic:cNvPr id="1" name="InlineBox"/><pic:cNvPicPr/></pic:nvPicPr>
                <pic:blipFill><a:blip r:embed="rIdImg"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>
                <pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="2286000" cy="1270000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>
              </pic:pic>
            </a:graphicData></a:graphic>
          </wp:inline>
        </w:drawing>
      </w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>
      <w:r>
        <w:drawing>
          <wp:anchor distT="114300" distB="0" distL="114300" distR="114300" simplePos="0" relativeHeight="10" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
            <wp:simplePos x="0" y="0"/>
            <wp:positionH relativeFrom="column"><wp:align>right</wp:align></wp:positionH>
            <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
            <wp:extent cx="2286000" cy="1143000"/>
            <wp:wrapSquare wrapText="bothSides"/>
            <wp:docPr id="2" name="RightFloat"/>
            <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <pic:pic>
                <pic:nvPicPr><pic:cNvPr id="2" name="RightFloat"/><pic:cNvPicPr/></pic:nvPicPr>
                <pic:blipFill><a:blip r:embed="rIdImg"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>
                <pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="2286000" cy="1143000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>
              </pic:pic>
            </a:graphicData></a:graphic>
          </wp:anchor>
        </w:drawing>
      </w:r>
      <w:r><w:t>Body text after anchored image.</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", rels_root),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/media/box.svg", svg_box),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 1);
    let prefix_y = pag.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("Leading") => {
                Some(*baseline_y)
            }
            _ => None,
        })
        .expect("prefix text");
    let inline_img_y = pag.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::Image { y, h, .. } if *h > 90.0 => Some(*y),
            _ => None,
        })
        .expect("inline image");
    assert!(
        inline_img_y > prefix_y - 2.0,
        "distT intrusion from following anchor must force tall inline image onto next line (prefix_y={prefix_y:.1}, inline_img_y={inline_img_y:.1})"
    );
}

#[test]
fn floating_table_overlap_never_and_mirror_inside_outside_margins_and_size_rel() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="word/settings.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdS" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
  <Relationship Id="rIdImg" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/box.svg"/>
</Relationships>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:mirrorMargins/>
</w:settings>"#;
    let svg_box = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="40"><rect width="40" height="40" fill="#333333"/></svg>"##;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:wp14="http://schemas.microsoft.com/office/word/2010/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
  <w:body>
    <w:tbl>
      <w:tblPr>
        <w:tblpPr w:horzAnchor="page" w:vertAnchor="page" w:tblpX="1440" w:tblpY="1440"/>
        <w:tblOverlap w:val="never"/>
        <w:tblW w:w="3600" w:type="dxa"/>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="3600"/></w:tblGrid>
      <w:tr><w:trPr><w:trHeight w:val="720" w:hRule="exact"/></w:trPr><w:tc><w:p><w:r><w:t>TBL_ONE</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>
    <w:tbl>
      <w:tblPr>
        <w:tblpPr w:horzAnchor="page" w:vertAnchor="page" w:tblpX="1440" w:tblpY="1540"/>
        <w:tblOverlap w:val="never"/>
        <w:tblW w:w="3600" w:type="dxa"/>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="3600"/></w:tblGrid>
      <w:tr><w:trPr><w:trHeight w:val="720" w:hRule="exact"/></w:trPr><w:tc><w:p><w:r><w:t>TBL_TWO</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>
    <w:p>
      <w:r>
        <w:drawing>
          <wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="10" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="0">
            <wp:simplePos x="0" y="0"/>
            <wp:positionH relativeFrom="insideMargin"><wp:posOffset>0</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="page"><wp:posOffset>3810000</wp:posOffset></wp:positionV>
            <wp:extent cx="0" cy="0"/>
            <wp:wrapNone/>
            <wp:docPr id="10" name="RelSized"/>
            <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <pic:pic>
                <pic:nvPicPr><pic:cNvPr id="10" name="RelSized"/><pic:cNvPicPr/></pic:nvPicPr>
                <pic:blipFill><a:blip r:embed="rIdImg"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>
                <pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>
              </pic:pic>
            </a:graphicData></a:graphic>
            <wp14:sizeRelH relativeFrom="page"><wp14:pctWidth>10000</wp14:pctWidth></wp14:sizeRelH>
            <wp14:sizeRelV relativeFrom="page"><wp14:pctHeight>5000</wp14:pctHeight></wp14:sizeRelV>
          </wp:anchor>
        </w:drawing>
      </w:r>
      <w:r><w:br w:type="page"/></w:r>
    </w:p>
    <w:p>
      <w:r>
        <w:drawing>
          <wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="11" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
            <wp:simplePos x="0" y="0"/>
            <wp:positionH relativeFrom="insideMargin"><wp:posOffset>0</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="page"><wp:posOffset>1270000</wp:posOffset></wp:positionV>
            <wp:extent cx="381000" cy="381000"/>
            <wp:wrapNone/>
            <wp:docPr id="11" name="EvenPageInside"/>
            <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <pic:pic>
                <pic:nvPicPr><pic:cNvPr id="11" name="EvenPageInside"/><pic:cNvPicPr/></pic:nvPicPr>
                <pic:blipFill><a:blip r:embed="rIdImg"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>
                <pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="381000" cy="381000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>
              </pic:pic>
            </a:graphicData></a:graphic>
          </wp:anchor>
        </w:drawing>
      </w:r>
      <w:r><w:t>EvenPage</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="2160"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", rels_root),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/settings.xml", settings_xml),
        ("word/media/box.svg", svg_box),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 2);

    let find_y = |needle: &str| -> f64 {
        pag.pages[0]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains(needle) => {
                    Some(*baseline_y)
                }
                _ => None,
            })
            .expect(needle)
    };
    let y1 = find_y("TBL_ONE");
    let y2 = find_y("TBL_TWO");
    assert!(
        y2 >= y1 + 32.0,
        "tblOverlap=never must push overlapping floating table below TBL_ONE (y1={y1:.1}, y2={y2:.1})"
    );

    let p1_img = pag.pages[0]
        .fg_ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::Image { x, w, h, .. } => Some((*x, *w, *h)),
            _ => None,
        })
        .expect("page 1 sizeRel image");
    assert!(
        p1_img.0 < 10.0 && (p1_img.1 - 61.2).abs() < 1.0 && (p1_img.2 - 39.6).abs() < 1.0,
        "odd-page insideMargin + wp14:sizeRelH/V fallback expected x~0 w~61.2 h~39.6, got {p1_img:?}"
    );
    let p2_img_x = pag.pages[1]
        .fg_ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::Image { x, .. } => Some(*x),
            _ => None,
        })
        .expect("page 2 insideMargin image");
    assert!(
        p2_img_x > 480.0,
        "even-page mirrored insideMargin must resolve to right margin edge, got x={p2_img_x:.1}"
    );
}

#[test]
fn header_negative_tblp_y_and_nested_single_cell_spacing_vcenter_split() {
    let rels_root = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdHdr" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
</Relationships>"#;
    let hdr_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>HDR_LINE</w:t></w:r></w:p>
  <w:tbl>
    <w:tblPr>
      <w:tblpPr w:vertAnchor="text" w:horzAnchor="margin" w:tblpX="0" w:tblpY="-600"/>
      <w:tblW w:w="4000" w:type="dxa"/>
    </w:tblPr>
    <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
    <w:tr><w:trPr><w:trHeight w:val="600" w:hRule="exact"/></w:trPr><w:tc><w:p><w:r><w:t>HDR_BANNER</w:t></w:r></w:p></w:tc></w:tr>
  </w:tbl>
</w:hdr>"#;
    let mut nested_paras = String::new();
    for i in 0..30 {
        nested_paras.push_str(&format!(
            "<w:p><w:r><w:t>NestedLine_{i} filler text for multi page nested split.</w:t></w:r></w:p>"
        ));
    }
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:p><w:r><w:t>BODY_TOP</w:t></w:r></w:p>
    <w:tbl>
      <w:tblPr><w:tblW w:w="9000" w:type="dxa"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="9000"/></w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcW w:w="9000" w:type="dxa"/></w:tcPr>
          <w:tbl>
            <w:tblPr>
              <w:tblW w:w="8600" w:type="dxa"/>
              <w:tblCellSpacing w:w="15" w:type="dxa"/>
            </w:tblPr>
            <w:tblGrid><w:gridCol w:w="8600"/></w:tblGrid>
            <w:tr><w:tc><w:tcPr><w:tcW w:w="8600" w:type="dxa"/><w:vAlign w:val="center"/></w:tcPr>{nested_paras}</w:tc></w:tr>
          </w:tbl>
          <w:p/>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr>
      <w:headerReference w:type="default" r:id="rIdHdr"/>
      <w:pgSz w:w="11906" w:h="7200"/>
      <w:pgMar w:top="1440" w:right="1134" w:bottom="1440" w:left="1134" w:header="720" w:footer="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#
    );
    let bytes = build_test_docx(&[
        ("_rels/.rels", rels_root),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/header1.xml", hdr_xml),
        ("word/document.xml", &doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    let body_top_y = pag.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("BODY_TOP") => {
                Some(*baseline_y)
            }
            _ => None,
        })
        .expect("BODY_TOP");
    assert!(
        body_top_y < 95.0,
        "negative tblpY in header floating table must not inflate header height / push body down (body_top_y={body_top_y:.1})"
    );
    let has_first_on_p0 = pag.pages[0].ops.iter().any(|op| matches!(
        op,
        DrawCmd::TextSegment { seg, .. } if seg.text.contains("NestedLine_0")
    ));
    let has_last_on_later = pag.pages[1..].iter().any(|pg| {
        pg.ops.iter().any(|op| matches!(
            op,
            DrawCmd::TextSegment { seg, .. } if seg.text.contains("NestedLine_29")
        ))
    });
    assert!(
        pag.pages.len() >= 2 && has_first_on_p0 && has_last_on_later,
        "single-cell nested table with cellSpacing and full-height vAlign=center must split cleanly across pages (pages={}, p0={has_first_on_p0}, later={has_last_on_later})",
        pag.pages.len()
    );
}

#[test]
fn drawingml_group_projection_preserves_stroke_and_flip_and_blip_fill() {
    let png = sample_1x1_png();
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
  xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
  xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
  xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape"
  xmlns:wpg="http://schemas.microsoft.com/office/word/2010/wordprocessingGroup"
  xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
<w:body>
  <w:p><w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="1" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
    <wp:simplePos x="0" y="0"/>
    <wp:positionH relativeFrom="margin"><wp:posOffset>0</wp:posOffset></wp:positionH>
    <wp:positionV relativeFrom="margin"><wp:posOffset>0</wp:posOffset></wp:positionV>
    <wp:extent cx="3810000" cy="118745"/>
    <wp:wrapNone/>
    <wp:docPr id="1" name="RuleGroup"/>
    <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingGroup">
      <wpg:wgp>
        <wpg:cNvGrpSpPr/>
        <wpg:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="3810000" cy="118745"/><a:chOff x="720" y="0"/><a:chExt cx="11520" cy="2"/></a:xfrm></wpg:grpSpPr>
        <wps:wsp>
          <wps:cNvSpPr/>
          <wps:spPr>
            <a:xfrm><a:off x="720" y="0"/><a:ext cx="11520" cy="2"/></a:xfrm>
            <a:custGeom><a:pathLst><a:path w="11520"><a:moveTo><a:pt x="0" y="0"/></a:moveTo><a:lnTo><a:pt x="11520" y="0"/></a:lnTo></a:path></a:pathLst></a:custGeom>
            <a:noFill/><a:ln w="12700"><a:solidFill><a:srgbClr val="1C75BC"/></a:solidFill></a:ln>
          </wps:spPr>
        </wps:wsp>
      </wpg:wgp>
    </a:graphicData></a:graphic>
  </wp:anchor></w:drawing></w:r></w:p>
  <w:p><w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="2" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
    <wp:simplePos x="0" y="0"/>
    <wp:positionH relativeFrom="margin"><wp:posOffset>0</wp:posOffset></wp:positionH>
    <wp:positionV relativeFrom="margin"><wp:posOffset>635000</wp:posOffset></wp:positionV>
    <wp:extent cx="2540000" cy="1270000"/>
    <wp:wrapNone/>
    <wp:docPr id="2" name="FlipGroup"/>
    <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingGroup">
      <wpg:wgp>
        <wpg:cNvGrpSpPr/>
        <wpg:grpSpPr><a:xfrm flipH="1"><a:off x="0" y="0"/><a:ext cx="2540000" cy="1270000"/><a:chOff x="0" y="0"/><a:chExt cx="2540000" cy="1270000"/></a:xfrm></wpg:grpSpPr>
        <wps:wsp>
          <wps:cNvSpPr/>
          <wps:spPr>
            <a:xfrm><a:off x="0" y="0"/><a:ext cx="1016000" cy="635000"/></a:xfrm>
            <a:prstGeom prst="round2DiagRect"><a:avLst/></a:prstGeom>
            <a:blipFill><a:blip r:embed="rId1"><a:alphaModFix amt="85000"/></a:blip><a:stretch><a:fillRect/></a:stretch></a:blipFill>
          </wps:spPr>
          <wps:txbx><w:txbxContent><w:p><w:r><w:t>CARD</w:t></w:r></w:p></w:txbxContent></wps:txbx>
          <wps:bodyPr anchor="ctr"/>
        </wps:wsp>
      </wpg:wgp>
    </a:graphicData></a:graphic>
  </wp:anchor></w:drawing></w:r></w:p>
  <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
</w:body></w:document>"#;
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/card.png"/>
</Relationships>"#;
    let bytes = build_test_docx_raw(&[
        ("word/document.xml", doc_xml.as_bytes()),
        ("word/_rels/document.xml.rels", rels_xml.as_bytes()),
        ("word/media/card.png", &png),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let rule_svg = ir
        .images
        .iter()
        .find_map(|img| {
            let s = std::str::from_utf8(&img.bytes).ok()?;
            s.contains("#1C75BC").then_some(s)
        })
        .expect("rule group svg");
    assert!(
        !rule_svg.contains("scale(26.") && rule_svg.contains("stroke-width=\"1.0000\""),
        "projected group rule must preserve 1pt stroke width without non-uniform group scale: {rule_svg}"
    );
    let card_svg = ir
        .images
        .iter()
        .find_map(|img| {
            let s = std::str::from_utf8(&img.bytes).ok()?;
            s.contains("data:image/png;base64,").then_some(s)
        })
        .expect("wsp blipFill svg inside flipped group");
    assert!(
        card_svg.contains("opacity=\"0.85000\"") && card_svg.contains("clipPath"),
        "wsp blipFill must keep alphaModFix opacity and shape clipPath"
    );
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    let card_x = pag.pages[0]
        .fg_ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { x, seg, .. } if seg.text.contains("CARD") => Some(*x),
            _ => None,
        })
        .expect("CARD text");
    // Group width=200pt at margin x=72pt, card width=80pt originally at local x=0 -> mirrored to local x=120pt -> abs x>=192pt.
    assert!(
        card_x > 180.0,
        "flipH on parent wpg must mirror child textbox position to right half (card_x={card_x:.1})"
    );
}

#[test]
fn drawingml_svg_pad_preserves_wrap_bounds_presets_and_autofit() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
  xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
  xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
  xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
<w:body>
  <w:p>
    <w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="1" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
      <wp:simplePos x="0" y="0"/>
      <wp:positionH relativeFrom="margin"><wp:posOffset>0</wp:posOffset></wp:positionH>
      <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
      <wp:extent cx="0" cy="457200"/>
      <wp:wrapTopAndBottom distT="0" distB="0"/>
      <wp:docPr id="1" name="ArrowDown"/>
      <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
        <wps:wsp>
          <wps:cNvSpPr/>
          <wps:spPr>
            <a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="457200"/></a:xfrm>
            <a:prstGeom prst="straightConnector1"><a:avLst/></a:prstGeom>
            <a:ln w="57150"><a:solidFill><a:srgbClr val="000000"/></a:solidFill><a:tailEnd type="triangle" w="med" len="med"/></a:ln>
          </wps:spPr>
        </wps:wsp>
      </a:graphicData></a:graphic>
    </wp:anchor></w:drawing></w:r>
    <w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="2" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
      <wp:simplePos x="0" y="0"/>
      <wp:positionH relativeFrom="margin"><wp:posOffset>1270000</wp:posOffset></wp:positionH>
      <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
      <wp:extent cx="1524000" cy="762000"/>
      <wp:wrapNone/>
      <wp:docPr id="2" name="CalloutBox"/>
      <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
        <wps:wsp>
          <wps:cNvSpPr/>
          <wps:spPr>
            <a:xfrm><a:off x="0" y="0"/><a:ext cx="1524000" cy="762000"/></a:xfrm>
            <a:prstGeom prst="wedgeRoundRectCallout"><a:avLst/></a:prstGeom>
            <a:gradFill><a:gsLst><a:gs pos="0"><a:srgbClr val="4472C4"/></a:gs><a:gs pos="100000"><a:srgbClr val="ED7D31"/></a:gs></a:gsLst><a:lin ang="5400000"/></a:gradFill>
          </wps:spPr>
          <wps:txbx><w:txbxContent><w:p><w:r><w:rPr><w:sz w:val="40"/></w:rPr><w:t>SCALED_CALLOUT</w:t></w:r></w:p></w:txbxContent></wps:txbx>
          <wps:bodyPr anchor="ctr"><a:normAutofit fontScale="50000" lnSpcReduction="20000"/></wps:bodyPr>
        </wps:wsp>
      </a:graphicData></a:graphic>
    </wp:anchor></w:drawing></w:r>
    <w:r><w:t>AFTER_ARROW</w:t></w:r>
  </w:p>
  <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
</w:body></w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    let arrow_anc = &p.anchored_images[0];
    assert!(
        (arrow_anc.height_pt - 36.0).abs() < 0.1 && arrow_anc.svg_pad_y_pt > 5.0,
        "arrow logical height must remain 36pt while visual pad stays in svg_pad_y_pt (h={}, pad_y={})",
        arrow_anc.height_pt,
        arrow_anc.svg_pad_y_pt
    );
    let callout_svg = ir
        .images
        .iter()
        .find_map(|img| {
            let s = std::str::from_utf8(&img.bytes).ok()?;
            s.contains("linearGradient").then_some(s)
        })
        .expect("callout gradient svg");
    assert!(callout_svg.contains("<path "));
    let tb = &p.anchored_textboxes[0];
    let BlockIR::Paragraph(tp) = &tb.blocks[0] else {
        panic!("expected textbox paragraph");
    };
    let scaled_sz = match &tp.inlines[0] {
        InlineIR::Text(tr) => tr.style.size_pt,
        _ => panic!("expected text run"),
    };
    assert!(
        (scaled_sz - 10.0).abs() < 0.2,
        "normAutofit fontScale=50000 must halve 20pt text to 10pt (got {scaled_sz:.2})"
    );
}

#[test]
fn raster_flip_alpha_negative_src_rect_and_vml_path_arrows_work() {
    let png = sample_1x1_png();
    let doc_xml = r##"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
  xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
  xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
  xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"
  xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
  xmlns:v="urn:schemas-microsoft-com:vml">
<w:body>
  <w:p><w:r><w:drawing><wp:inline>
    <wp:extent cx="914400" cy="914400"/>
    <wp:docPr id="1" name="FlippedPic"/>
    <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
      <pic:pic>
        <pic:nvPicPr><pic:cNvPr id="1" name="Pic"/><pic:cNvPicPr/></pic:nvPicPr>
        <pic:blipFill>
          <a:blip r:embed="rId1"><a:alphaModFix amt="60000"/></a:blip>
          <a:srcRect l="-10000" t="5000" r="0" b="0"/>
          <a:stretch><a:fillRect/></a:stretch>
        </pic:blipFill>
        <pic:spPr>
          <a:xfrm flipH="1" flipV="1"><a:off x="0" y="0"/><a:ext cx="914400" cy="914400"/></a:xfrm>
          <a:prstGeom prst="rect"><a:avLst/></a:prstGeom>
        </pic:spPr>
      </pic:pic>
    </a:graphicData></a:graphic>
  </wp:inline></w:drawing></w:r></w:p>
  <w:p><w:r><w:pict>
    <v:shape id="s1" style="position:absolute;margin-left:10pt;margin-top:20pt;width:120pt;height:4pt" coordorigin="0,0" coordsize="1200,40" path="m0,20r1200,e" filled="f" strokecolor="#112233" strokeweight="1pt"/>
    <v:polyline id="p1" points="0pt,0pt 40pt,0pt 40pt,30pt" style="position:absolute;margin-left:10pt;margin-top:40pt" filled="f" strokecolor="#445566" strokeweight="1pt">
      <v:stroke endarrow="classic"/>
    </v:polyline>
    <v:shape id="im1" style="width:60pt;height:40pt;flip:x">
      <v:imagedata r:id="rId1" croptop="16384f"/>
    </v:shape>
  </w:pict></w:r></w:p>
  <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
</w:body></w:document>"##;
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/pic.png"/>
</Relationships>"#;
    let bytes = build_test_docx_raw(&[
        ("word/document.xml", doc_xml.as_bytes()),
        ("word/_rels/document.xml.rels", rels_xml.as_bytes()),
        ("word/media/pic.png", &png),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected p0");
    };
    let InlineIR::InlineImage(im0) = &p0.inlines[0] else {
        panic!("expected inline image");
    };
    assert!(im0.flip_h && im0.flip_v, "flipH and flipV must propagate to InlineImageIR");
    assert!((im0.opacity - 0.6).abs() < 0.01, "alphaModFix must set opacity=0.6");
    let cr = im0.crop.expect("negative srcRect must be preserved");
    assert!((cr.left + 0.1).abs() < 0.001 && (cr.top - 0.05).abs() < 0.001);

    let BlockIR::Paragraph(p1) = &ir.sections[0].blocks[1] else {
        panic!("expected p1");
    };
    assert_eq!(p1.anchored_images.len(), 2, "v:shape path and v:polyline must both extract");
    let vml_shape_svg = std::str::from_utf8(&ir.images[p1.anchored_images[0].image_id].bytes).unwrap();
    assert!(
        vml_shape_svg.contains("L 120.000 2.000"),
        "VML omitted zero after comma (`r1200,e`) must emit horizontal segment: {vml_shape_svg}"
    );
    let vml_poly_svg = std::str::from_utf8(&ir.images[p1.anchored_images[1].image_id].bytes).unwrap();
    assert!(
        vml_poly_svg.contains("<polyline ") && vml_poly_svg.contains("<polygon "),
        "VML polyline with endarrow=classic must emit polyline and arrowhead polygon"
    );
    let InlineIR::InlineImage(vml_im) = &p1.inlines[0] else {
        panic!("expected inline VML imagedata");
    };
    assert!(vml_im.flip_h && (vml_im.crop.unwrap().top - 0.25).abs() < 0.01);

    // End-to-end PDF render smoke check for opacity, flip, negative crop, and VML SVGs.
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    let pdf = super::render_krilla::render_paginated_to_pdf(&ir, &pag, &pool, &mb, &CompileOptions::default())
        .expect("pdf render");
    assert!(pdf.starts_with(b"%PDF-"));
}

#[test]
fn half_point_divider_float_preserves_wrap_exclusion() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
  xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
  xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
  xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
<w:body>
  <w:p>
    <w:r><w:drawing><wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="1" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
      <wp:simplePos x="0" y="0"/>
      <wp:positionH relativeFrom="margin"><wp:posOffset>0</wp:posOffset></wp:positionH>
      <wp:positionV relativeFrom="paragraph"><wp:posOffset>254000</wp:posOffset></wp:positionV>
      <wp:extent cx="5715000" cy="6350"/>
      <wp:wrapSquare wrapText="bothSides"/>
      <wp:docPr id="1" name="HalfPtRule"/>
      <a:graphic><a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
        <wps:wsp>
          <wps:cNvSpPr/>
          <wps:spPr>
            <a:xfrm><a:off x="0" y="0"/><a:ext cx="5715000" cy="6350"/></a:xfrm>
            <a:prstGeom prst="rect"><a:avLst/></a:prstGeom>
            <a:solidFill><a:srgbClr val="000000"/></a:solidFill>
          </wps:spPr>
        </wps:wsp>
      </a:graphicData></a:graphic>
    </wp:anchor></w:drawing></w:r>
  </w:p>
  <w:p><w:r><w:t>BELOW_RULE</w:t></w:r></w:p>
  <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
</w:body></w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    let below_y = pag.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("BELOW_RULE") => Some(*baseline_y),
            _ => None,
        })
        .expect("BELOW_RULE text segment");
    assert!(
        below_y > 92.0,
        "0.50pt (6350 EMU) wrapSquare rule at +20pt must push following text past its bottom (got y={below_y:.2})"
    );
}

#[test]
fn typographic_spaces_preserve_primary_face_metrics_and_em_advance() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0"/></w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>A&#x2003;B</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0"/></w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>A&#x2002;B</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    let mut ys: Vec<f64> = Vec::new();
    for op in &pag.pages[0].ops {
        if let DrawCmd::TextSegment { baseline_y, .. } = op {
            if ys.last().is_none_or(|&prev| (prev - *baseline_y).abs() > 1.0) {
                ys.push(*baseline_y);
            }
        }
    }
    assert_eq!(ys.len(), 2, "expected 2 lines");
    let dy = ys[1] - ys[0];
    // Times New Roman 12pt single line is ~13.80pt; must not inflate to Calibri (~14.65pt).
    assert!(
        (dy - 13.80).abs() < 0.5,
        "U+2003 EM SPACE must stay in primary face vertical metrics (~13.80pt), got {dy:.2}"
    );
}

#[test]
fn biz_udpgothic_and_indic_cs_slot_resolve_cleanly() {
    assert_eq!(
        super::linebreak::canonical_east_asian_declared_font("BIZ UDPGothic"),
        Some("BIZ UDPGothic")
    );
    assert_eq!(
        super::linebreak::canonical_east_asian_declared_font("BIZ UDPゴシック"),
        Some("BIZ UDPGothic")
    );
    assert_eq!(
        super::linebreak::canonical_east_asian_declared_font("FangSong_GB2312"),
        Some("FangSong_GB2312")
    );
    assert_eq!(
        super::linebreak::canonical_east_asian_declared_font("FangSong"),
        Some("FangSong")
    );
    assert!(oxdocx_metrics::lookup_vertical_metrics("BIZ UDPGothic", false, false).is_some());

    // LTR Devanagari and Thai runs should select their declared `w:cs` font and size.
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r>
        <w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:cs="Mangal"/><w:sz w:val="20"/><w:szCs w:val="28"/></w:rPr>
        <w:t>Hello नमस्ते world</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:r>
        <w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri" w:cs="Browallia New"/><w:cs/><w:sz w:val="20"/><w:szCs w:val="30"/></w:rPr>
        <w:t>สวัสดี</w:t>
      </w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected p0");
    };
    let deva = p0
        .inlines
        .iter()
        .find_map(|inl| match inl {
            InlineIR::Text(tr) if tr.text.contains("नमस्ते") => Some(tr),
            _ => None,
        })
        .expect("Devanagari run");
    assert_eq!(deva.style.requested_family, "Mangal");
    assert!((deva.style.size_pt - 14.0).abs() < 0.05);

    let BlockIR::Paragraph(p1) = &ir.sections[0].blocks[1] else {
        panic!("expected p1");
    };
    let thai = p1
        .inlines
        .iter()
        .find_map(|inl| match inl {
            InlineIR::Text(tr) if tr.text.contains("สวัสดี") => Some(tr),
            _ => None,
        })
        .expect("Thai run");
    assert_eq!(thai.style.requested_family, "Browallia New");
    assert!((thai.style.size_pt - 15.0).abs() < 0.05);
}

#[test]
fn nonword_template_defaults_pct_overhang_cjk_justify_and_compat15_marker_height() {
    // 1. Package without styles.xml or sectPr uses A4 template defaults (Aptos 12pt, line=278, hAnsi=Aptos)
    //    and a percentage table without settings.xml expands its pct basis by outer cell margins.
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:jc w:val="both"/></w:pPr><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="SimSun"/><w:sz w:val="21"/></w:rPr><w:t>本段落模拟 WPS Office 导出的典型中文公文格式包含行网格以及中英文混排测试内容数据检查基线偏移是否一致。</w:t></w:r></w:p>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="5000" w:type="pct"/>
        <w:tblCellMar><w:left w:w="180" w:type="dxa"/><w:right w:w="180" w:type="dxa"/></w:tblCellMar>
      </w:tblPr>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="1500" w:type="pct"/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="3500" w:type="pct"/></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", "<Relationships/>"),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let sec = &ir.sections[0];
    assert!((sec.page_width_pt - 595.3).abs() < 0.5, "missing sectPr + styles.xml should use A4 width");
    assert!((sec.page_height_pt - 841.9).abs() < 0.5, "missing sectPr + styles.xml should use A4 height");
    // CJK `w:jc="both"` distributes justification extra space across ideograph boundaries as well as ASCII spaces.
    let BlockIR::Paragraph(p0) = &sec.blocks[0] else {
        panic!("expected p0");
    };
    let mut pool = FontPool::new(&[]);
    let mut math = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let cjk_lines = super::linebreak::layout_paragraph_lines(p0, 326.0, &ir.settings, &mut pool, &mut math, None);
    assert!(cjk_lines.len() >= 2, "expected wrapped CJK justified paragraph");
    let first_line_xs: Vec<f64> = cjk_lines[0]
        .items
        .iter()
        .filter_map(|(x_pt, it)| match it {
            super::linebreak::PlacedInline::Text(_) => Some(*x_pt),
            _ => None,
        })
        .collect();
    assert!(
        first_line_xs.len() >= 4 && (first_line_xs[1] - first_line_xs[0]) > 10.65,
        "expected inter-ideograph spacing expansion on justified CJK line, got {:?}",
        &first_line_xs[..first_line_xs.len().min(6)]
    );
    // Percentage table without settings.xml expands total width by first_l + last_r (9 + 9 = 18pt) without left shift.
    let BlockIR::Table(tbl) = &sec.blocks[1] else {
        panic!("expected table");
    };
    let avail_w = sec.page_width_pt - sec.margins.left_pt - sec.margins.right_pt;
    let grid = super::table_layout::resolve_table_grid(
        tbl, avail_w, false, &ir.settings, &mut pool, &mut math, None,
    );
    assert!(
        (grid.total_width_pt - (avail_w + 18.0)).abs() < 0.5,
        "expected pct width {} + 18 = {}, got {}",
        avail_w,
        avail_w + 18.0,
        grid.total_width_pt
    );
    assert!(grid.table_x_offset_pt.abs() < 0.1, "modern template pct table must not overhang left");

    // 2. Taller list marker under Auto(1.158x): compat>=15 absorbs marker descent into extra leading,
    //    while compat<=14 preserves legacy additive height.
    let num_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="1">
    <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/>
      <w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr></w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>
</w:numbering>"#;
    let list_doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Arial" w:hAnsi="Arial"/><w:sz w:val="22"/></w:rPr><w:t>Item one</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let list_bytes = build_test_docx(&[
        ("_rels/.rels", "<Relationships/>"),
        ("word/document.xml", list_doc),
        ("word/numbering.xml", num_xml),
        (
            "word/_rels/document.xml.rels",
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering" Target="numbering.xml"/></Relationships>"#,
        ),
    ]);
    let list_ir = extract_docx_bytes_to_ir(&list_bytes, &CompileOptions::default()).expect("list ir");
    let BlockIR::Paragraph(lp) = &list_ir.sections[0].blocks[0] else {
        panic!("expected list para");
    };
    let mut s15 = list_ir.settings.clone();
    s15.compatibility_mode = 15;
    let mut s14 = list_ir.settings.clone();
    s14.has_settings_xml = true;
    s14.compatibility_mode = 14;
    let l15 = super::linebreak::layout_paragraph_lines(lp, 468.0, &s15, &mut pool, &mut math, None);
    let l14 = super::linebreak::layout_paragraph_lines(lp, 468.0, &s14, &mut pool, &mut math, None);
    assert!(
        l15[0].height_pt + 0.5 < l14[0].height_pt,
        "compat15 marker line height ({}) should be tighter than compat14 ({})",
        l15[0].height_pt,
        l14[0].height_pt
    );
}

#[test]
fn keep_next_natural_split_display_nested_fraction_and_single_line_footnote_sep() {
    // 1. Display <m:oMathPara> nested fraction retains base size and full numerator superscript ascent.
    let math_doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:body>
    <w:p>
      <m:oMathPara><m:oMath>
        <m:f>
          <m:num><m:sSup><m:e><m:r><m:t>x</m:t></m:r></m:e><m:sup><m:r><m:t>n+1</m:t></m:r></m:sup></m:sSup></m:num>
          <m:den><m:r><m:t>1+</m:t></m:r><m:f><m:num><m:r><m:t>k</m:t></m:r></m:num><m:den><m:r><m:t>m+1</m:t></m:r></m:den></m:f></m:den>
        </m:f>
      </m:oMath></m:oMathPara>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let math_styles = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults><w:rPrDefault><w:rPr><w:sz w:val="22"/></w:rPr></w:rPrDefault></w:docDefaults>
</w:styles>"#;
    let mbytes = build_test_docx(&[
        ("word/document.xml", math_doc),
        ("word/styles.xml", math_styles),
    ]);
    let mir = extract_docx_bytes_to_ir(&mbytes, &CompileOptions::default()).expect("math ir");
    let BlockIR::Paragraph(mp) = &mir.sections[0].blocks[0] else {
        panic!("expected math para");
    };
    let math_ir = mp.inlines.iter().find_map(|i| match i {
        InlineIR::Math(m) => Some(m),
        _ => None,
    }).expect("native math");
    let mut pool = FontPool::new(&[]);
    let laid = super::math_layout::layout_math_ir(math_ir, &mut pool).expect("math snippet");
    assert!(
        laid.height_pt > 36.0,
        "nested display fraction with superscript numerator should keep full Word height, got {}",
        laid.height_pt
    );

    // 2. Explicit w:line="240" on <w:footnote w:type="separator"/> suppresses double-counting 1.5x docDefaults leading.
    let fn_styles = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults>
    <w:rPrDefault><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/></w:rPr></w:rPrDefault>
    <w:pPrDefault><w:pPr><w:spacing w:line="360" w:lineRule="auto"/></w:pPr></w:pPrDefault>
  </w:docDefaults>
</w:styles>"#;
    let fn_part = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1">
    <w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:separator/></w:r></w:p>
  </w:footnote>
</w:footnotes>"#;
    let fn_doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Body text</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1134" w:right="851" w:bottom="1134" w:left="1701"/></w:sectPr>
  </w:body>
</w:document>"#;
    let fn_bytes = build_test_docx(&[
        ("word/document.xml", fn_doc),
        ("word/styles.xml", fn_styles),
        ("word/footnotes.xml", fn_part),
    ]);
    let fn_ir = extract_docx_bytes_to_ir(&fn_bytes, &CompileOptions::default()).expect("fn ir");
    assert!(
        fn_ir.footnote_sep_height_pt <= 16.0,
        "explicit single-spaced footnote separator under 1.5x docDefaults should not double-count leading, got {}",
        fn_ir.footnote_sep_height_pt
    );

    // 3. Multi-paragraph keepNext chain with a splittable (!keepLines) middle paragraph allows
    //    breaking inside that paragraph when it naturally overflows the remaining page height.
    let long_txt = "Sentence text verifying multi-line paragraph pagination behavior across page boundaries. ".repeat(6);
    let kn_doc = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:spacing w:after="2400"/></w:pPr><w:r><w:t>Spacer top</w:t></w:r></w:p>
    <w:p><w:pPr><w:keepNext/><w:keepLines/></w:pPr><w:r><w:t>Heading</w:t></w:r></w:p>
    <w:p><w:pPr><w:keepNext/><w:keepLines/></w:pPr><w:r><w:t>{long_txt}</w:t></w:r></w:p>
    <w:p><w:pPr><w:keepNext/></w:pPr><w:r><w:t>{long_txt}</w:t></w:r></w:p>
    <w:p><w:pPr><w:keepLines/></w:pPr><w:r><w:t>{long_txt}</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="7200"/><w:pgMar w:top="720" w:right="1440" w:bottom="720" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#
    );
    let kn_bytes = build_test_docx(&[("word/document.xml", &kn_doc)]);
    let kn_ir = extract_docx_bytes_to_ir(&kn_bytes, &CompileOptions::default()).expect("kn ir");
    let mut mb = MathFallbackBank::new_native(kn_ir.settings.compatibility_mode);
    let pages = super::paginator::paginate_document(&kn_ir, &mut pool, &mut mb);
    assert_eq!(
        pages.pages.len(),
        2,
        "splittable keepNext chain should begin on page 1 and finish on page 2, got {} pages",
        pages.pages.len()
    );
}

#[test]
fn c09_shading_solid_pct_nil_theme_hyperlink_and_omml_theme_color() {
    let theme_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<a:theme xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" name="T">
  <a:themeElements>
    <a:clrScheme name="C">
      <a:dk1><a:srgbClr val="000000"/></a:dk1>
      <a:lt1><a:srgbClr val="FFFFFF"/></a:lt1>
      <a:dk2><a:srgbClr val="1F4E79"/></a:dk2>
      <a:lt2><a:srgbClr val="E7E6E6"/></a:lt2>
      <a:accent1><a:srgbClr val="4472C4"/></a:accent1>
      <a:accent2><a:srgbClr val="ED7D31"/></a:accent2>
      <a:accent3><a:srgbClr val="A5A5A5"/></a:accent3>
      <a:accent4><a:srgbClr val="FFC000"/></a:accent4>
      <a:accent5><a:srgbClr val="5B9BD5"/></a:accent5>
      <a:accent6><a:srgbClr val="70AD47"/></a:accent6>
      <a:hlink><a:srgbClr val="0563C1"/></a:hlink>
      <a:folHlink><a:srgbClr val="954F72"/></a:folHlink>
    </a:clrScheme>
  </a:themeElements>
</a:theme>"#;
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdTheme" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/theme" Target="theme/theme1.xml"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"
            xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">
  <w:background w:themeColor="accent1" w:themeTint="20"/>
  <w:body>
    <w:p>
      <w:pPr><w:shd w:val="solid" w:color="336699" w:fill="auto"/></w:pPr>
      <w:r>
        <w:rPr>
          <w:color w:themeColor="hyperlink"/>
          <w:highlight w:val="darkCyan"/>
          <w:bdr w:val="single" w:sz="8" w:space="1" w:color="FF0000"/>
        </w:rPr>
        <w:t>SolidAndBorder</w:t>
      </w:r>
      <w:r>
        <w:rPr>
          <w14:textFill><w14:solidFill><w14:srgbClr w14:val="228844"/></w14:solidFill></w14:textFill>
        </w:rPr>
        <w:t>W14Fill</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:pPr><w:shd w:val="pct50" w:color="000000" w:fill="FFFFFF"/></w:pPr>
      <m:oMath>
        <m:r><w:rPr><w:color w:themeColor="accent2"/></w:rPr><m:t>x</m:t></m:r>
      </m:oMath>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/theme/theme1.xml", theme_xml),
        ("word/_rels/document.xml.rels", rels_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    assert!(ir.paper_fill.is_some(), "w:background themeColor must resolve");
    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected p0");
    };
    assert_eq!(p0.bg_color, Some(RgbColor { r: 0x33, g: 0x66, b: 0x99 }));
    assert!(p0.inlines.iter().any(|inl| matches!(
        inl,
        InlineIR::BorderedText { run, border }
            if run.style.color == (RgbColor { r: 0x05, g: 0x63, b: 0xC1 })
                && run.style.highlight == Some(RgbColor { r: 0, g: 128, b: 128 })
                && border.color == (RgbColor { r: 0xFF, g: 0, b: 0 })
    )));
    assert!(p0.inlines.iter().any(|inl| matches!(
        inl,
        InlineIR::Text(run) if run.text == "W14Fill" && run.style.color == (RgbColor { r: 0x22, g: 0x88, b: 0x44 })
    )));
    let BlockIR::Paragraph(p1) = &ir.sections[0].blocks[1] else {
        panic!("expected p1");
    };
    assert_eq!(p1.bg_color, Some(RgbColor { r: 0x80, g: 0x80, b: 0x80 }));
    assert!(p1.inlines.iter().any(|inl| matches!(
        inl,
        InlineIR::Math(m) if matches!(m.nodes.first(), Some(super::math_layout::MathNode::Run(r)) if r.color == Some(RgbColor { r: 0xED, g: 0x7D, b: 0x31 }))
    )));
}

#[test]
fn c09_page_borders_paragraph_bar_and_sdt_checkbox_stale_sync() {
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:bordersDoNotSurroundHeader w:val="1"/>
  <w:bordersDoNotSurroundFooter w:val="1"/>
</w:settings>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">
  <w:body>
    <w:p>
      <w:pPr><w:pBdr><w:bar w:val="single" w:sz="12" w:space="4" w:color="112233"/></w:pBdr></w:pPr>
      <w:sdt>
        <w:sdtPr>
          <w:rPr><w:vanish/></w:rPr>
        </w:sdtPr>
        <w:sdtContent><w:r><w:t>VisiblePlaceholder</w:t></w:r></w:sdtContent>
      </w:sdt>
      <w:sdt>
        <w:sdtPr>
          <w14:checkbox>
            <w14:checked w14:val="1"/>
            <w14:checkedState w14:val="2612"/>
            <w14:uncheckedState w14:val="2610"/>
          </w14:checkbox>
        </w:sdtPr>
        <w:sdtContent><w:r><w:t>&#x2610;</w:t></w:r></w:sdtContent>
      </w:sdt>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
      <w:pgBorders w:display="firstPage" w:offsetFrom="page" w:zOrder="front">
        <w:top w:val="double" w:sz="8" w:space="24" w:color="003366"/>
        <w:left w:val="single" w:sz="8" w:space="24" w:color="003366"/>
        <w:bottom w:val="double" w:sz="8" w:space="24" w:color="003366"/>
        <w:right w:val="single" w:sz="8" w:space="24" w:color="003366"/>
      </w:pgBorders>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/settings.xml", settings_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    assert!(ir.settings.borders_do_not_surround_header);
    assert!(ir.settings.borders_do_not_surround_footer);
    let pb = ir.sections[0].page_borders.as_ref().expect("page_borders");
    assert_eq!(pb.display, PageBorderDisplay::FirstPage);
    assert!(pb.offset_from_page);
    assert!(!pb.behind_doc);
    assert_eq!(pb.edges[0].as_ref().unwrap().bands.len(), 2);

    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    assert!(p.borders.bar.is_some());
    let joined: String = p
        .inlines
        .iter()
        .filter_map(|inl| match inl {
            InlineIR::Text(tr) => Some(tr.text.as_str()),
            _ => None,
        })
        .collect();
    assert!(joined.contains("VisiblePlaceholder"), "sdtPr/rPr vanish must not hide sdtContent");
    assert!(joined.contains('\u{2612}'), "stale unchecked glyph must sync to checked=1");

    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    let fg_strokes = pag.pages[0]
        .fg_ops
        .iter()
        .filter(|op| matches!(op, DrawCmd::StrokeLine { .. }))
        .count();
    assert_eq!(fg_strokes, 6, "double top/bottom + single left/right must emit 6 page border strokes");
}

#[test]
fn c09_symbol_pua_families_and_cnf_style_bool_attrs_or_merge() {
    assert_eq!(super::font_pool::decode_symbol_pua_to_unicode("Symbol", '\u{F061}'), Some('α'));
    assert_eq!(super::font_pool::decode_symbol_pua_to_unicode("Wingdings", '\u{F0FC}'), Some('✓'));
    assert_eq!(super::font_pool::decode_symbol_pua_to_unicode("Wingdings 2", '\u{F052}'), Some('✓'));
    assert_eq!(super::font_pool::decode_symbol_pua_to_unicode("OpenSymbol", '\u{E00A}'), Some('•'));
    assert_eq!(super::font_pool::decode_symbol_pua_to_unicode("MT Extra", '\u{F06C}'), Some('ℓ'));

    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="table" w:styleId="TGrid">
    <w:name w:val="TGrid"/>
    <w:tblPr>
      <w:tblStyleRowBandSize w:val="1"/>
      <w:tblBorders><w:insideH w:val="single" w:sz="8" w:color="333333"/></w:tblBorders>
    </w:tblPr>
    <w:tblStylePr w:type="firstRow">
      <w:tcPr><w:shd w:val="clear" w:fill="112233"/></w:tcPr>
    </w:tblStylePr>
    <w:tblStylePr w:type="band1Horz">
      <w:tcPr>
        <w:tcBorders><w:insideH w:val="nil"/></w:tcBorders>
        <w:shd w:val="clear" w:fill="EEEEEE"/>
      </w:tcPr>
    </w:tblStylePr>
  </w:style>
</w:styles>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr><w:tblStyle w:val="TGrid"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="2400"/><w:gridCol w:w="2400"/></w:tblGrid>
      <w:tr>
        <w:trPr><w:cnfStyle w:firstRow="1" w:firstColumn="0"/></w:trPr>
        <w:tc><w:tcPr><w:cnfStyle w:firstRow="0" w:firstColumn="1"/></w:tcPr><w:p><w:r><w:t>H1</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:cnfStyle w:firstRow="1" w:firstColumn="0"/></w:tcPr><w:p><w:r><w:t>H2</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:trPr><w:cnfStyle w:oddHBand="1"/></w:trPr>
        <w:tc><w:tcPr><w:shd w:val="nil"/></w:tcPr><w:p><w:r><w:t>Cleared</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>Banded</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:p><w:r><w:t>R3C1</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>R3C2</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/styles.xml", styles_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Table(tbl) = &ir.sections[0].blocks[0] else {
        panic!("expected table");
    };
    assert_eq!(
        tbl.rows[0].cells[0].bg_color,
        Some(RgbColor { r: 0x11, g: 0x22, b: 0x33 }),
        "tcPr cnfStyle firstRow=0 must OR with trPr firstRow=1 rather than clear it"
    );
    assert_eq!(tbl.rows[1].cells[0].bg_color, None, "tcPr shd val=nil must clear band1Horz bg");
    assert_eq!(tbl.rows[1].cells[1].bg_color, Some(RgbColor { r: 0xEE, g: 0xEE, b: 0xEE }));
    assert!(
        tbl.rows[1].cells[1].borders.bottom.is_some(),
        "band1Horz insideH=nil must not erase border between band1Horz and adjacent row"
    );
}

#[test]
fn compat15_page_break_before_suppresses_top_space_and_empty_sect_carrier_uses_own_after() {
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/>
  </w:compat>
</w:settings>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:spacing w:after="240"/></w:pPr><w:r><w:t>Section 1 text</w:t></w:r></w:p>
    <w:p>
      <w:pPr>
        <w:spacing w:after="0"/>
        <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="720" w:right="1440" w:bottom="720" w:left="1440"/></w:sectPr>
      </w:pPr>
    </w:p>
    <w:p><w:pPr><w:spacing w:before="240" w:after="0"/></w:pPr><w:r><w:t>Section 2 start</w:t></w:r></w:p>
    <w:p><w:pPr><w:pageBreakBefore/><w:spacing w:before="240" w:after="0"/></w:pPr><w:r><w:t>Page 3 pbb</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="720" w:right="1440" w:bottom="720" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/settings.xml", settings_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 3);
    let first_y = |pg: &super::paginator::LaidOutPage| {
        pg.ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { baseline_y, .. } => Some(*baseline_y),
                _ => None,
            })
            .expect("text segment")
    };
    let y_s2 = first_y(&pag.pages[1]);
    let y_p3 = first_y(&pag.pages[2]);
    // Page 2 opens after an empty sectPr carrier with after=0 -> full 12pt before applies.
    // Page 3 opens via pageBreakBefore under compatMode=15 -> 12pt before is suppressed.
    assert!(
        (y_s2 - y_p3 - 12.0).abs() < 1.5,
        "expected ~12pt difference between empty-carrier section start ({y_s2:.2}) and compat15 pageBreakBefore ({y_p3:.2})"
    );
}

#[test]
fn compat15_exact_row_height_absorbs_top_tcmar_and_adds_bottom_tcmar_while_compat14_adds_both() {
    let make_docx = |compat: u32, tc_mar_xml: &str| {
        let settings_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="{compat}"/>
  </w:compat>
</w:settings>"#
        );
        let doc_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr><w:tblW w:w="5000" w:type="pct"/><w:tblLayout w:type="fixed"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="7200"/></w:tblGrid>
      <w:tr>
        <w:trPr><w:trHeight w:hRule="exact" w:val="1200"/></w:trPr>
        <w:tc>
          <w:tcPr><w:tcW w:w="7200" w:type="dxa"/><w:tcMar>{tc_mar_xml}</w:tcMar></w:tcPr>
          <w:p><w:r><w:t>Row1</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="7200" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Row2</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="720" w:right="1440" w:bottom="720" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#
        );
        build_test_docx(&[
            ("word/document.xml", &doc_xml),
            ("word/settings.xml", &settings_xml),
        ])
    };
    let row2_y = |bytes: &[u8]| -> f64 {
        let ir = extract_docx_bytes_to_ir(bytes, &CompileOptions::default()).expect("ir");
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let pag = paginate_document(&ir, &mut pool, &mut mb);
        pag.pages[0]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("Row2") => {
                    Some(*baseline_y)
                }
                _ => None,
            })
            .expect("Row 2 text")
    };

    let y_c15_top_only = row2_y(&make_docx(15, r#"<w:top w:w="360" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/>"#));
    let y_c15_bot_only = row2_y(&make_docx(15, r#"<w:top w:w="0" w:type="dxa"/><w:bottom w:w="240" w:type="dxa"/>"#));
    let y_c14_top_only = row2_y(&make_docx(14, r#"<w:top w:w="360" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/>"#));

    // Under compatMode=15, top=18pt is absorbed into the 60pt exact row, while bottom=12pt extends it.
    assert!(
        (y_c15_bot_only - y_c15_top_only - 12.0).abs() < 1.5,
        "compat15 exact row must add bottom tcMar (12pt) but not top tcMar: top_only={y_c15_top_only:.2}, bot_only={y_c15_bot_only:.2}"
    );
    // Under compatMode=14, top=18pt extends the 60pt exact row by 18pt.
    assert!(
        (y_c14_top_only - y_c15_top_only - 18.0).abs() < 1.5,
        "compat14 exact row must add top tcMar (18pt): c14={y_c14_top_only:.2}, c15={y_c15_top_only:.2}"
    );
}

#[test]
fn keep_next_splittable_middle_paragraph_splits_in_compat15_and_stays_grouped_in_compat14() {
    let long_para = "The empirical evaluation of paginated document layout requires exact correspondence across page boundaries. ".repeat(5);
    let make_docx = |compat: u32| {
        let settings_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="{compat}"/>
  </w:compat>
</w:settings>"#
        );
        // Compact 320pt page height with 36pt top/bottom margins -> 248pt body height.
        // Filler takes ~80pt; Heading (18pt) + Block 1 (keepLines, ~75pt) + Block 2 (splittable, ~75pt)
        // fit together (~168pt <= 168pt remaining), while Block 3 (keepLines, ~75pt) overflows.
        let doc_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:spacing w:after="2400"/></w:pPr><w:r><w:t>Spacer</w:t></w:r></w:p>
    <w:p><w:pPr><w:keepNext/><w:keepLines/><w:spacing w:after="60"/></w:pPr><w:r><w:t>Heading</w:t></w:r></w:p>
    <w:p><w:pPr><w:keepNext/><w:keepLines/><w:spacing w:after="60"/></w:pPr><w:r><w:t>B1: {long_para}</w:t></w:r></w:p>
    <w:p><w:pPr><w:keepNext/><w:spacing w:after="60"/></w:pPr><w:r><w:t>B2: {long_para}</w:t></w:r></w:p>
    <w:p><w:pPr><w:keepLines/><w:spacing w:after="60"/></w:pPr><w:r><w:t>B3: {long_para}</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="7200"/><w:pgMar w:top="720" w:right="1440" w:bottom="720" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#
        );
        build_test_docx(&[
            ("word/document.xml", &doc_xml),
            ("word/settings.xml", &settings_xml),
        ])
    };

    let heading_on_page = |bytes: &[u8]| -> usize {
        let ir = extract_docx_bytes_to_ir(bytes, &CompileOptions::default()).expect("ir");
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let pag = paginate_document(&ir, &mut pool, &mut mb);
        pag.pages
            .iter()
            .position(|pg| {
                pg.ops.iter().any(|op| {
                    matches!(op, DrawCmd::TextSegment { seg, .. } if seg.text.contains("Heading"))
                })
            })
            .expect("Heading page")
    };

    assert_eq!(
        heading_on_page(&make_docx(14)),
        1,
        "compatMode=14 must keep Heading+B1+B2+B3 together on page 2 when B2 fits whole but B3 overflows"
    );
    assert_eq!(
        heading_on_page(&make_docx(15)),
        0,
        "compatMode=15 must allow splittable middle keepNext paragraph B2 to start on page 1 and carry its tail with B3"
    );
}

#[test]
fn oversized_table_keep_next_row_chain_does_not_split_after_first_row() {
    // 6 table rows each ~60pt tall (total ~360pt) on a 300pt body column, all with `keepNext`.
    // Row 0..5 exceeds a full page height, so after placing Row 0 at page top, Row 1..5 must NOT
    // jump to page 2 leaving ~220pt blank space on page 1.
    let mut rows_xml = String::new();
    for i in 0..6 {
        rows_xml.push_str(&format!(
            r#"<w:tr><w:trPr><w:trHeight w:val="1200"/></w:trPr><w:tc><w:tcPr><w:tcW w:w="7200" w:type="dxa"/></w:tcPr><w:p><w:pPr><w:keepNext/></w:pPr><w:r><w:t>Row{i}</w:t></w:r></w:p></w:tc></w:tr>"#
        ));
    }
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr><w:tblW w:w="7200" w:type="dxa"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="7200"/></w:tblGrid>
      {rows_xml}
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="7200"/><w:pgMar w:top="720" w:right="1440" w:bottom="720" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#
    );
    let bytes = build_test_docx(&[("word/document.xml", &doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 2, "6x60pt rows on 288pt body must fit cleanly in 2 pages");
    let row1_on_p1 = pag.pages[0].ops.iter().any(|op| {
        matches!(op, DrawCmd::TextSegment { seg, .. } if seg.text.contains("Row1"))
    });
    assert!(
        row1_on_p1,
        "Row 1 in an oversized keepNext row chain must stay on page 1 after Row 0"
    );
}

#[test]
fn autofit_table_preserves_unbreakable_word_floor_and_overwide_tbl_grid() {
    // AutoFit table with explicit tblW matching tcW sum (2000+2000=4000 dxa = 200pt), while Word
    // expanded tblGrid (3000+2000=5000 dxa = 250pt) to fit an unbreakable token in col 0.
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr><w:tblW w:w="4000" w:type="dxa"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="2000"/></w:tblGrid>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>UnbreakableLongIdentifierToken</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Val</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Table(tbl) = &ir.sections[0].blocks[0] else {
        panic!("expected table");
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let widths = super::table_layout::resolve_table_grid(
        tbl,
        451.0,
        false,
        &ir.settings,
        &mut pool,
        &mut mb,
        None,
    )
    .col_widths_pt;
    assert!(
        widths[0] >= 145.0,
        "AutoFit table must keep Word-expanded gridCol width (~150pt) instead of shrinking back to tcW (100pt), got {:.2}",
        widths[0]
    );
}

#[test]
fn suppress_top_and_bottom_spacing_reduces_first_line_lead_and_bottom_overflow() {
    let make_docx = |suppress: bool| {
        let compat = if suppress {
            "<w:suppressTopSpacing/><w:suppressBottomSpacing/><w:useFELayout/>"
        } else {
            "<w:useFELayout/>"
        };
        let settings_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat>{compat}</w:compat>
</w:settings>"#
        );
        let mut paras = String::new();
        for i in 0..8 {
            paras.push_str(&format!(
                r#"<w:p><w:pPr><w:spacing w:after="0" w:line="480" w:lineRule="atLeast"/></w:pPr><w:r><w:rPr><w:sz w:val="22"/></w:rPr><w:t>Line{i}</w:t></w:r></w:p>"#
            ));
        }
        let doc_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    {paras}
    <w:sectPr><w:pgSz w:w="11906" w:h="4600"/><w:pgMar w:top="720" w:right="1440" w:bottom="720" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#
        );
        build_test_docx(&[
            ("word/document.xml", &doc_xml),
            ("word/settings.xml", &settings_xml),
        ])
    };
    let first_baseline = |bytes: &[u8]| -> (f64, bool, bool) {
        let ir = extract_docx_bytes_to_ir(bytes, &CompileOptions::default()).expect("ir");
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let pag = paginate_document(&ir, &mut pool, &mut mb);
        let y0 = pag.pages[0]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { baseline_y, .. } => Some(*baseline_y),
                _ => None,
            })
            .expect("first baseline");
        (y0, ir.settings.suppress_top_spacing, ir.settings.suppress_bottom_spacing)
    };

    let (y_plain, st_p, sb_p) = first_baseline(&make_docx(false));
    let (y_sup, st_s, sb_s) = first_baseline(&make_docx(true));
    assert!(!st_p && !sb_p && st_s && sb_s);
    assert!(
        y_sup < y_plain - 1.5,
        "suppressTopSpacing must pull first line baseline up by top extra leading: plain={y_plain:.2}, sup={y_sup:.2}"
    );
}

#[test]
fn cjk_kern_compresses_adjacent_punct_pairs_under_do_not_compress_and_respects_no_punctuation_kerning() {
    let make_width = |kern_val: u32, no_punct_kern: bool| -> f64 {
        let npk = if no_punct_kern { "<w:noPunctuationKerning/>" } else { "" };
        let settings_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:characterSpacingControl w:val="doNotCompress"/>
  {npk}
  <w:compat><w:useFELayout/></w:compat>
</w:settings>"#
        );
        let doc_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:jc w:val="both"/></w:pPr>
      <w:r>
        <w:rPr><w:rFonts w:eastAsia="SimSun"/><w:kern w:val="{kern_val}"/><w:sz w:val="22"/></w:rPr>
        <w:t>测试（一）、测试（二）、测试（三）。</w:t>
      </w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#
        );
        let bytes = build_test_docx(&[
            ("word/document.xml", &doc_xml),
            ("word/settings.xml", &settings_xml),
        ]);
        let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
        let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
            panic!("expected paragraph");
        };
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let lines = super::linebreak::layout_paragraph_lines(p, 400.0, &ir.settings, &mut pool, &mut mb, None);
        lines[0]
            .items
            .iter()
            .map(|(x, it)| match it {
                super::linebreak::PlacedInline::Text(s) => x + s.width_pt,
                _ => *x,
            })
            .fold(0.0_f64, f64::max)
    };

    let w_kern_on = make_width(14, false);
    let w_kern_off = make_width(0, false);
    let w_kern_high_thresh = make_width(32, false);
    let w_no_punct_kern = make_width(14, true);

    assert!(
        w_kern_on + 8.0 < w_kern_off,
        "enabled <w:kern w:val=\"14\"/> under useFELayout must compress adjacent CJK punctuation pairs even with doNotCompress: on={w_kern_on:.2}, off={w_kern_off:.2}"
    );
    assert!(
        (w_kern_high_thresh - w_kern_off).abs() < 0.5,
        "kern threshold above font size must not compress pairs: thresh={w_kern_high_thresh:.2}, off={w_kern_off:.2}"
    );
    assert!(
        (w_no_punct_kern - w_kern_off).abs() < 0.5,
        "<w:noPunctuationKerning/> must disable CJK punctuation pair compression: npk={w_no_punct_kern:.2}, off={w_kern_off:.2}"
    );
}

#[test]
fn endnote_separator_explicit_spacing_and_inline_composite_under_exact_line_spacing() {
    let endnotes_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:endnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:endnote w:type="separator" w:id="-1">
    <w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:separator/></w:r></w:p>
  </w:endnote>
  <w:endnote w:id="1">
    <w:p><w:r><w:t>Endnote body</w:t></w:r></w:p>
  </w:endnote>
</w:endnotes>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:wpg="http://schemas.microsoft.com/office/word/2010/wordprocessingGroup"
            xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
  <w:body>
    <w:p>
      <w:pPr><w:spacing w:line="480" w:lineRule="exact"/></w:pPr>
      <w:r>
        <w:drawing>
          <wp:inline>
            <wp:extent cx="1828800" cy="914400"/>
            <a:graphic>
              <a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingGroup">
                <wpg:wgp>
                  <wpg:cNvGrpSpPr/>
                  <wpg:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="1828800" cy="914400"/><a:chOff x="0" y="0"/><a:chExt cx="1828800" cy="914400"/></a:xfrm></wpg:grpSpPr>
                  <wps:wsp>
                    <wps:cNvSpPr/>
                    <wps:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="1828800" cy="914400"/></a:xfrm><a:prstGeom prst="rect"/></wps:spPr>
                    <wps:txbx><w:txbxContent><w:p><w:r><w:t>Box</w:t></w:r></w:p></w:txbxContent></wps:txbx>
                  </wps:wsp>
                </wpg:wgp>
              </a:graphicData>
            </a:graphic>
          </wp:inline>
        </w:drawing>
      </w:r>
    </w:p>
    <w:p><w:r><w:t>Ref</w:t><w:endnoteReference w:id="1"/></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/endnotes.xml", endnotes_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let lines = super::linebreak::layout_paragraph_lines(p0, 400.0, &ir.settings, &mut pool, &mut mb, None);
    // 914400 EMU = 72pt inline composite must not be clipped to 24pt exact line spacing.
    assert!(
        lines[0].height_pt >= 70.0,
        "standalone inline composite under exact lineSpacing must preserve full box height (~72pt), got {:.2}",
        lines[0].height_pt
    );
    // Explicit `<w:spacing>` on `<w:endnote w:type="separator">` must yield compact separator (~6pt, not 7.5pt fallback).
    let sep_half = ir.sections[0]
        .blocks
        .iter()
        .find_map(|b| match b {
            BlockIR::Paragraph(p) => p.endnote_separator.map(|(h, _)| h),
            _ => None,
        })
        .expect("endnote separator paragraph");
    assert!(
        sep_half < 7.2,
        "explicit <w:spacing> on endnote separator must compute compact half-slot (<7.2pt), got {sep_half:.2}"
    );
    let pag = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(pag.pages.len(), 1);
}

#[test]
fn single_column_equal_width_zero_without_col_defs_expands_column_width() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Expanded single column layout verification text.</w:t></w:r></w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1800" w:bottom="1440" w:left="1800"/>
      <w:cols w:equalWidth="0" w:space="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    assert_eq!(ir.sections[0].cols_num, 1);
    assert_eq!(ir.sections[0].col_widths_pt.len(), 1);
    let cw = ir.sections[0].col_widths_pt[0].0;
    // A4 = 595.3pt, margin-bounded = 415.3pt, expanded = 595.3 - 72 - 36 = 487.3pt.
    assert!(
        (cw - 487.3).abs() < 0.5,
        "expected expanded column width ~487.3pt when equalWidth=0 omits <w:col>, got {cw:.2}"
    );
}

#[test]
fn explicit_right_tab_past_right_indent_and_trailing_tab_after_leader_wrap() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr>
        <w:ind w:right="1440"/>
        <w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9000"/></w:tabs>
      </w:pPr>
      <w:r><w:t>Section entry title</w:t><w:tab/><w:t>42</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:tabs><w:tab w:val="right" w:leader="dot" w:pos="9000"/></w:tabs>
      </w:pPr>
      <w:r><w:t>Duplicated TOC field entry</w:t><w:tab/><w:t>12</w:t><w:tab/></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);

    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected p0");
    };
    let lines0 = super::linebreak::layout_paragraph_lines(p0, 451.3, &ir.settings, &mut pool, &mut mb, None);
    assert_eq!(lines0.len(), 1);
    let page_num_end = lines0[0]
        .items
        .iter()
        .find_map(|(x, it)| match it {
            super::linebreak::PlacedInline::Text(s) if s.text.contains("42") => Some(x + s.width_pt),
            _ => None,
        })
        .expect("page number 42");
    // Column is 451.3pt, right indent is 72pt (text wraps at 379.3pt), explicit right tab at 450pt.
    assert!(
        page_num_end > 440.0,
        "explicit right tab past right_indent must place page number near 450pt, got {page_num_end:.2}"
    );

    let BlockIR::Paragraph(p1) = &ir.sections[0].blocks[1] else {
        panic!("expected p1");
    };
    let lines1 = super::linebreak::layout_paragraph_lines(p1, 451.3, &ir.settings, &mut pool, &mut mb, None);
    assert_eq!(
        lines1.len(),
        2,
        "trailing tab after a closed leader right tab must wrap to a continuation line"
    );
}

#[test]
fn direct_num_id_zero_clears_style_hanging_component_of_left_indent() {
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="ListItem">
    <w:name w:val="ListItem"/>
    <w:pPr>
      <w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr>
      <w:ind w:left="720" w:hanging="360"/>
    </w:pPr>
  </w:style>
</w:styles>"#;
    let numbering_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="0">
    <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr></w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
</w:numbering>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:pStyle w:val="ListItem"/><w:numPr><w:numId w:val="0"/></w:numPr></w:pPr>
      <w:r><w:t>Suppressed numbering paragraph</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/styles.xml", styles_xml),
        ("word/numbering.xml", numbering_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    assert!(p.list_marker.is_none());
    assert!(
        (p.ind_left_pt - 18.0).abs() < 0.5 && p.ind_first_line_pt.abs() < 0.5,
        "numId=0 on numbered style must subtract hanging (18pt) from left (36pt -> 18pt) and clear hanging: left={:.2}, first={:.2}",
        p.ind_left_pt,
        p.ind_first_line_pt
    );
}

#[test]
fn rtl_arabic_delegating_face_uses_ascii_font_with_cs_size_while_hebrew_keeps_cs_face() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:bidi/></w:pPr>
      <w:r>
        <w:rPr>
          <w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:cs="Simplified Arabic"/>
          <w:sz w:val="20"/><w:szCs w:val="28"/>
          <w:rtl/>
        </w:rPr>
        <w:t>البند 2025 نص</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:pPr><w:bidi/></w:pPr>
      <w:r>
        <w:rPr>
          <w:rFonts w:ascii="Arial" w:hAnsi="Arial" w:cs="David"/>
          <w:sz w:val="24"/><w:szCs w:val="24"/>
          <w:rtl/>
        </w:rPr>
        <w:t>סעיף 66 בחוק</w:t>
      </w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");

    let BlockIR::Paragraph(p_ar) = &ir.sections[0].blocks[0] else {
        panic!("expected Arabic paragraph");
    };
    let ar_digits = p_ar
        .inlines
        .iter()
        .find_map(|inl| match inl {
            InlineIR::Text(r) if r.text == "2025" => Some(r),
            _ => None,
        })
        .expect("split ASCII digit run inside Arabic RTL run");
    assert_eq!(ar_digits.style.requested_family, "Times New Roman");
    assert!(
        (ar_digits.style.size_pt - 14.0).abs() < 0.05,
        "Arabic delegated digits must retain szCs (14pt), got {:.2}",
        ar_digits.style.size_pt
    );
    assert!(ar_digits.style.rtl);

    let BlockIR::Paragraph(p_he) = &ir.sections[0].blocks[1] else {
        panic!("expected Hebrew paragraph");
    };
    assert_eq!(
        p_he.inlines.len(),
        1,
        "Hebrew David RTL run must keep digits on the CS face without splitting to Arial"
    );
}

#[test]
fn continuous_section_with_restarted_num_fmt_respects_even_and_odd_headers_parity() {
    let make_docx = |even_odd: bool| {
        let eo = if even_odd { "<w:evenAndOddHeaders/>" } else { "" };
        let settings_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{eo}</w:settings>"#
        );
        let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Front matter page 1</w:t></w:r></w:p>
    <w:p><w:pPr><w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/><w:pgNumType w:fmt="lowerRoman" w:start="1"/></w:sectPr></w:pPr></w:p>
    <w:p><w:r><w:t>Body chapter start</w:t></w:r></w:p>
    <w:sectPr><w:type w:val="continuous"/><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/><w:pgNumType w:fmt="decimal" w:start="1"/></w:sectPr>
  </w:body>
</w:document>"#;
        build_test_docx(&[
            ("word/document.xml", doc_xml),
            ("word/settings.xml", &settings_xml),
        ])
    };
    let page_count = |bytes: &[u8]| -> usize {
        let ir = extract_docx_bytes_to_ir(bytes, &CompileOptions::default()).expect("ir");
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        paginate_document(&ir, &mut pool, &mut mb).pages.len()
    };
    assert_eq!(
        page_count(&make_docx(false)),
        1,
        "without evenAndOddHeaders/mirrorMargins, continuous section stays on the same page"
    );
    assert_eq!(
        page_count(&make_docx(true)),
        3,
        "under evenAndOddHeaders, continuous section restarting odd page 1 in decimal inserts parity break"
    );
}

#[test]
fn compat14_vs_compat15_double_spaced_line_reserve_above_footnote_separator() {
    let fn_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:footnote>
  <w:footnote w:id="1"><w:p><w:r><w:t>Footnote body text.</w:t></w:r></w:p></w:footnote>
</w:footnotes>"#;
    let make_pages = |compat: u32| -> usize {
        let settings_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="{compat}"/></w:compat>
</w:settings>"#
        );
        // 5 double-spaced 12pt lines (~27.6pt each) + 1 footnote (~24pt) on a 164pt body:
        // full 5*27.6 + 24 = 162pt vs 4*27.6 + 21.4 + 24 = 155.8pt (tightly separates compat14 vs compat15).
        let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:pPr><w:spacing w:after="0" w:line="480" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>L1</w:t><w:footnoteReference w:id="1"/></w:r></w:p>
    <w:p><w:pPr><w:spacing w:after="0" w:line="480" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>L2</w:t></w:r></w:p>
    <w:p><w:pPr><w:spacing w:after="0" w:line="480" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>L3</w:t></w:r></w:p>
    <w:p><w:pPr><w:spacing w:after="0" w:line="480" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>L4</w:t></w:r></w:p>
    <w:p><w:pPr><w:spacing w:after="0" w:line="480" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>L5</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="4660"/><w:pgMar w:top="720" w:right="1440" w:bottom="720" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
        let bytes = build_test_docx(&[
            ("word/document.xml", doc_xml),
            ("word/footnotes.xml", fn_xml),
            ("word/settings.xml", &settings_xml),
        ]);
        let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        paginate_document(&ir, &mut pool, &mut mb).pages.len()
    };
    let p14 = make_pages(14);
    let p15 = make_pages(15);
    assert!(
        p14 <= p15,
        "compat14 must reserve no more trailing leading above footnotes than compat15: p14={p14}, p15={p15}"
    );
}

#[test]
fn thai_text_keeps_whitespace_word_grouping_and_splits_oversized_runs_at_clusters() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>ภาษาไทยทดสอบ การตัดบรรทัดมาตรฐาน</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
        panic!("expected Thai paragraph");
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    // Width comfortably fits first whitespace-delimited Thai word across Windows and open fallback fonts,
    // while still wrapping before the second word.
    let lines = super::linebreak::layout_paragraph_lines(p, 125.0, &ir.settings, &mut pool, &mut mb, None);
    assert!(
        lines.len() >= 2,
        "Thai paragraph must wrap at whitespace boundary on narrow column"
    );
    let line0_text: String = lines[0]
        .items
        .iter()
        .filter_map(|(_, it)| match it {
            super::linebreak::PlacedInline::Text(s) => Some(s.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        line0_text.trim(),
        "ภาษาไทยทดสอบ",
        "Thai words must break at whitespace rather than mid-word when first word fits"
    );
}

#[test]
fn auto_space_dn_becomes_shrinkable_under_do_not_compress_for_justified_cjk() {
    let make_lines = |compress_punct: bool| -> usize {
        let ctrl = if compress_punct {
            "compressPunctuation"
        } else {
            "doNotCompress"
        };
        let settings_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:characterSpacingControl w:val="{ctrl}"/>
  <w:compat>
    <w:useFELayout/>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/>
  </w:compat>
</w:settings>"#
        );
        let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:jc w:val="both"/><w:autoSpaceDN w:val="1"/></w:pPr>
      <w:r><w:rPr><w:rFonts w:eastAsia="SimSun"/><w:sz w:val="20"/></w:rPr><w:t>测试2024年11月20日第67号决议与2025年12月21日第77号</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
        let bytes = build_test_docx(&[
            ("word/document.xml", doc_xml),
            ("word/settings.xml", &settings_xml),
        ]);
        let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
        let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
            panic!("expected CJK paragraph");
        };
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        // Tight line width where compressing autoSpaceDN gaps lets the whole line fit in 1 row.
        super::linebreak::layout_paragraph_lines(p, 212.0, &ir.settings, &mut pool, &mut mb, None)
            .len()
    };
    let lines_dnc = make_lines(false);
    let lines_cp = make_lines(true);
    assert!(
        lines_dnc <= lines_cp,
        "doNotCompress must allow autoSpaceDN shrinkability at least as compactly as compressPunctuation: dnc={lines_dnc}, cp={lines_cp}"
    );
}

#[test]
fn nonword_vml_background_display_flag_bar_tab_inside_borders_math_cell_and_default_lvltext() {
    let numbering_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="1">
    <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/></w:lvl>
    <w:lvl w:ilvl="1"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:null="1"/></w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>
</w:numbering>"#;
    let doc_xml = r##"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:v="urn:schemas-microsoft-com:vml"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:background w:color="FFFFFF"><v:background fillcolor="#EAEAEA"/></w:background>
  <w:body>
    <w:p>
      <w:pPr>
        <w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr>
        <w:tabs>
          <w:tab w:val="bar" w:pos="1440"/>
          <w:tab w:val="right" w:pos="7200"/>
        </w:tabs>
      </w:pPr>
      <w:r><w:t>Item one</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="1"/></w:numPr></w:pPr>
      <w:r><w:t>Null marker item</w:t></w:r>
    </w:p>
    <w:tbl>
      <w:tblPr><w:tblW w:w="6000" w:type="dxa"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="3000"/><w:gridCol w:w="3000"/></w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcBorders><w:insideV w:val="single" w:sz="8" w:color="333333"/></w:tcBorders></w:tcPr>
          <w:p><m:oMath><m:r><m:t>x+y</m:t></m:r></m:oMath></w:p>
        </w:tc>
        <w:tc><w:p><w:r><w:t>Right cell</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"##;

    let bytes_show = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/numbering.xml", numbering_xml),
    ]);
    let ir_show = extract_docx_bytes_to_ir(&bytes_show, &CompileOptions::default()).expect("ir");
    assert_eq!(
        ir_show.paper_fill,
        RgbColor::parse_hex("EAEAEA"),
        "VML background fillcolor must populate paper_fill when displayBackgroundShape is not disabled"
    );

    let settings_hide = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:displayBackgroundShape w:val="0"/>
</w:settings>"#;
    let bytes_hide = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/numbering.xml", numbering_xml),
        ("word/settings.xml", settings_hide),
    ]);
    let ir_hide = extract_docx_bytes_to_ir(&bytes_hide, &CompileOptions::default()).expect("ir");
    assert_eq!(
        ir_hide.paper_fill, None,
        "displayBackgroundShape val=0 must suppress page background fill"
    );

    let BlockIR::Paragraph(p0) = &ir_show.sections[0].blocks[0] else {
        panic!("expected list paragraph 0");
    };
    assert_eq!(
        p0.list_marker.as_ref().map(|m| m.text.as_str()),
        Some("1."),
        "missing w:lvlText on decimal level must default to %1."
    );
    assert_eq!(
        p0.tabs.len(),
        1,
        "w:tab val=bar must not act as a horizontal tab stop"
    );
    assert_eq!(p0.tabs[0].align, TabAlignKind::Right);

    let BlockIR::Paragraph(p1) = &ir_show.sections[0].blocks[1] else {
        panic!("expected list paragraph 1");
    };
    assert!(
        p1.list_marker
            .as_ref()
            .is_none_or(|m| m.text.is_empty()),
        "explicit w:lvlText w:null=1 must keep marker text empty"
    );

    let BlockIR::Table(tbl) = &ir_show.sections[0].blocks[2] else {
        panic!("expected table block");
    };
    assert!(
        tbl.rows[0].cells[0].borders.right.is_some(),
        "direct tcBorders insideV must apply to interior right border of left cell"
    );
    let mut pool = FontPool::new(&ir_show.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir_show.settings.compatibility_mode);
    let grid = super::table_layout::resolve_table_grid(
        tbl,
        468.0,
        false,
        &ir_show.settings,
        &mut pool,
        &mut mb,
        None,
    );
    assert!(
        grid.col_widths_pt[0] > 40.0,
        "table cell containing only native OMML math must not collapse as empty: {:?}",
        grid.col_widths_pt
    );
}

#[test]
fn variable_font_fvar_named_instance_resolves_weight_and_optical_or_width_axes() {
    // Build a minimal valid SFNT containing head, maxp, hhea, name (id1="DemoVF", id256="Condensed",
    // id257="Bold Condensed"), and fvar (wght 300..400..700, wdth 75..100..100).
    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // magic
    head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // upem
    let mut maxp = vec![0u8; 6];
    maxp[0..4].copy_from_slice(&0x0000_5000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&1u16.to_be_bytes());
    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[34..36].copy_from_slice(&1u16.to_be_bytes());

    let name_entries: &[(u16, &str)] = &[(1, "DemoVF"), (256, "Condensed"), (257, "Bold Condensed")];
    let mut str_storage = Vec::new();
    let mut recs = Vec::new();
    for &(nid, s) in name_entries {
        let off = str_storage.len() as u16;
        let utf16: Vec<u8> = s.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let len = utf16.len() as u16;
        str_storage.extend_from_slice(&utf16);
        recs.push((3u16, 1u16, 0x0409u16, nid, len, off));
    }
    let str_off = (6 + recs.len() * 12) as u16;
    let mut name_tbl = Vec::new();
    name_tbl.extend_from_slice(&0u16.to_be_bytes());
    name_tbl.extend_from_slice(&(recs.len() as u16).to_be_bytes());
    name_tbl.extend_from_slice(&str_off.to_be_bytes());
    for (p, e, l, nid, ln, off) in recs {
        for v in [p, e, l, nid, ln, off] {
            name_tbl.extend_from_slice(&v.to_be_bytes());
        }
    }
    name_tbl.extend_from_slice(&str_storage);

    let mut fvar = Vec::new();
    fvar.extend_from_slice(&1u16.to_be_bytes()); // major
    fvar.extend_from_slice(&0u16.to_be_bytes()); // minor
    fvar.extend_from_slice(&16u16.to_be_bytes()); // axesArrayOffset
    fvar.extend_from_slice(&2u16.to_be_bytes()); // reserved
    fvar.extend_from_slice(&2u16.to_be_bytes()); // axisCount
    fvar.extend_from_slice(&20u16.to_be_bytes()); // axisSize
    fvar.extend_from_slice(&2u16.to_be_bytes()); // instanceCount
    fvar.extend_from_slice(&12u16.to_be_bytes()); // instanceSize (4 + 2*4)
    let push_axis = |buf: &mut Vec<u8>, tag: &[u8; 4], mn: i32, df: i32, mx: i32| {
        buf.extend_from_slice(tag);
        buf.extend_from_slice(&(mn << 16).to_be_bytes());
        buf.extend_from_slice(&(df << 16).to_be_bytes());
        buf.extend_from_slice(&(mx << 16).to_be_bytes());
        buf.extend_from_slice(&0u16.to_be_bytes());
        buf.extend_from_slice(&256u16.to_be_bytes());
    };
    push_axis(&mut fvar, b"wght", 300, 400, 700);
    push_axis(&mut fvar, b"wdth", 75, 100, 100);
    let push_inst = |buf: &mut Vec<u8>, sub_id: u16, wght: i32, wdth: i32| {
        buf.extend_from_slice(&sub_id.to_be_bytes());
        buf.extend_from_slice(&0u16.to_be_bytes());
        buf.extend_from_slice(&(wght << 16).to_be_bytes());
        buf.extend_from_slice(&(wdth << 16).to_be_bytes());
    };
    push_inst(&mut fvar, 256, 400, 75);
    push_inst(&mut fvar, 257, 700, 75);

    let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"fvar", fvar),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"maxp", maxp),
        (*b"name", name_tbl),
    ];
    tables.sort_by_key(|t| t.0);
    let mut sfnt = Vec::new();
    sfnt.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    sfnt.extend_from_slice(&(tables.len() as u16).to_be_bytes());
    sfnt.extend_from_slice(&0u16.to_be_bytes());
    sfnt.extend_from_slice(&0u16.to_be_bytes());
    sfnt.extend_from_slice(&0u16.to_be_bytes());
    let mut cur_off = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        sfnt.extend_from_slice(tag);
        sfnt.extend_from_slice(&0u32.to_be_bytes());
        sfnt.extend_from_slice(&(cur_off as u32).to_be_bytes());
        sfnt.extend_from_slice(&(data.len() as u32).to_be_bytes());
        cur_off += (data.len() + 3) & !3;
    }
    for (_, data) in &tables {
        sfnt.extend_from_slice(data);
        while sfnt.len() % 4 != 0 {
            sfnt.push(0);
        }
    }

    let (reg_coords, reg_sub) =
        super::font_pool::resolve_variable_coords_for_request(&sfnt, 0, "DemoVF", false, false);
    assert!(reg_coords.is_empty() && !reg_sub);

    let (bold_coords, _) =
        super::font_pool::resolve_variable_coords_for_request(&sfnt, 0, "DemoVF", true, false);
    assert_eq!(bold_coords, vec![(*b"wght", 700.0)]);

    let (cond_coords, cond_sub) = super::font_pool::resolve_variable_coords_for_request(
        &sfnt,
        0,
        "DemoVF Condensed",
        false,
        false,
    );
    assert!(cond_sub);
    assert_eq!(cond_coords, vec![(*b"wdth", 75.0)]);

    let (cond_b_coords, cond_b_sub) = super::font_pool::resolve_variable_coords_for_request(
        &sfnt,
        0,
        "DemoVF Condensed",
        true,
        false,
    );
    assert!(cond_b_sub);
    assert_eq!(cond_b_coords, vec![(*b"wght", 700.0), (*b"wdth", 75.0)]);
}

#[test]
fn display_background_shape_defaults_off_when_settings_omits_flag() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:background w:color="DDEEFF"/>
  <w:body>
    <w:p><w:r><w:t>Body text</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let settings_off = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"/>"#;
    let settings_on = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:displayBackgroundShape/>
</w:settings>"#;

    let bytes_off = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/settings.xml", settings_off),
    ]);
    let ir_off = extract_docx_bytes_to_ir(&bytes_off, &CompileOptions::default()).expect("ir");
    assert_eq!(ir_off.paper_fill, None);

    let bytes_on = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/settings.xml", settings_on),
    ]);
    let ir_on = extract_docx_bytes_to_ir(&bytes_on, &CompileOptions::default()).expect("ir");
    assert_eq!(ir_on.paper_fill, RgbColor::parse_hex("DDEEFF"));
}

#[test]
fn rtl_consecutive_empty_tabs_do_not_spawn_extra_line() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr>
        <w:bidi/>
        <w:tabs>
          <w:tab w:val="right" w:leader="dot" w:pos="9000"/>
        </w:tabs>
      </w:pPr>
      <w:r><w:rPr><w:rtl/></w:rPr><w:t>الفصل</w:t></w:r>
      <w:r><w:tab/></w:r>
      <w:r><w:tab/></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let lines = super::linebreak::layout_paragraph_lines(p, 451.0, &ir.settings, &mut pool, &mut mb, None);
    assert_eq!(lines.len(), 1, "consecutive empty RTL tabs must stay on a single line");
}

#[test]
fn left_wrap_square_float_keeps_first_line_indent_and_full_width_uses_visual_band() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:ind w:firstLine="432"/></w:pPr>
      <w:r><w:t>Paragraph text wrapping beside a left float keeps its first-line indent relative to the float right edge.</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let left_float = super::linebreak::FloatExclusion {
        x_left_pt: 72.0,
        x_right_pt: 158.0,
        y_top_pt: 72.0,
        y_bottom_pt: 150.0,
        wrap_mode: WrapMode::Square(WrapSide::BothSides),
    };
    let lines = super::linebreak::layout_paragraph_lines_with_floats(
        p,
        468.0,
        72.0,
        72.0,
        720.0,
        &[left_float],
        &ir.settings,
        &mut pool,
        &mut mb,
        None,
    );
    assert!(lines.len() >= 2);
    let x0 = lines[0].items[0].0;
    let x1 = lines[1].items[0].0;
    assert!(
        (x0 - (x1 + 21.6)).abs() < 1.0,
        "first line x={x0:.2} must preserve +21.6pt firstLine relative to continuation x={x1:.2}"
    );

    // Full-width wrapSquare float below visual line box but inside double line spacing must not push line down.
    let full_float = super::linebreak::FloatExclusion {
        x_left_pt: 70.0,
        x_right_pt: 542.0,
        y_top_pt: 127.0,
        y_bottom_pt: 380.0,
        wrap_mode: WrapMode::Square(WrapSide::BothSides),
    };
    let slot_res = super::linebreak::compute_line_horizontal_slots(
        72.0,
        0.0,
        468.0,
        113.0,
        31.2,
        13.3,
        &[full_float],
    );
    assert!(
        matches!(slot_res, super::linebreak::LineSlotResult::Slots(_)),
        "full-width wrapSquare below visual band (126.3 < 127.0) must not push line down"
    );
}

#[test]
fn all_tbl_header_table_advances_to_next_page_when_exceeding_remaining_space() {
    let mut rows_xml = String::new();
    for i in 0..40 {
        rows_xml.push_str(&format!(
            r#"<w:tr><w:trPr><w:trHeight w:val="360"/><w:tblHeader/></w:trPr><w:tc><w:tcPr><w:tcW w:w="9000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Row {i}</w:t></w:r></w:p></w:tc></w:tr>"#
        ));
    }
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Introductory heading before all-header table.</w:t></w:r></w:p>
    <w:tbl>
      <w:tblPr><w:tblW w:w="9000" w:type="dxa"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="9000"/></w:tblGrid>
      {rows_xml}
    </w:tbl>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#
    );
    let bytes = build_test_docx(&[("word/document.xml", &doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paged = super::paginator::paginate_document(&ir, &mut pool, &mut mb);
    assert!(
        paged.pages.len() >= 3,
        "all-tblHeader table overflowing page 1 must advance to page 2 before splitting, got {} pages",
        paged.pages.len()
    );
    // Page 1 must hold only the intro paragraph (no Row 0 text drawn on page 1).
    let p1_text: String = paged.pages[0]
        .ops
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCmd::TextSegment { seg, .. } => Some(seg.text.as_str()),
            _ => None,
        })
        .collect();
    assert!(!p1_text.contains("Row 0"), "Row 0 must start on page 2, p1 had: {p1_text:?}");
}

#[test]
fn autofit_dxa_table_preserves_expanded_overwide_grid_and_pct_fixed_border_tolerance() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr><w:tblW w:w="10000" w:type="dxa"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="900"/><w:gridCol w:w="3100"/><w:gridCol w:w="6500"/></w:tblGrid>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="1100" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>01</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="2900" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Column B</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="6000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Column C</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="5000" w:type="pct"/>
        <w:tblLayout w:type="fixed"/>
        <w:tblBorders>
          <w:left w:val="single" w:sz="8" w:space="0" w:color="000000"/>
          <w:right w:val="single" w:sz="8" w:space="0" w:color="000000"/>
        </w:tblBorders>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="4660"/><w:gridCol w:w="4660"/></w:tblGrid>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="2500" w:type="pct"/></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="2500" w:type="pct"/></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/></w:compat>
</w:settings>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/settings.xml", settings_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);

    let BlockIR::Table(t0) = &ir.sections[0].blocks[0] else {
        panic!("expected table 0");
    };
    let g0 = super::table_layout::resolve_table_grid(t0, 468.0, false, &ir.settings, &mut pool, &mut mb, None);
    assert!(
        (g0.total_width_pt - 525.0).abs() < 1.0,
        "expanded overwide AutoFit tblGrid (525pt > tblW 500pt > avail 468pt) must be preserved, got {:.2}",
        g0.total_width_pt
    );

    let BlockIR::Table(t1) = &ir.sections[0].blocks[1] else {
        panic!("expected table 1");
    };
    let g1 = super::table_layout::resolve_table_grid(t1, 468.0, false, &ir.settings, &mut pool, &mut mb, None);
    assert!(
        (g1.total_width_pt - 466.0).abs() < 0.2,
        "fixed pct table complete tblGrid within border tolerance (466pt vs 468pt) must not stretch, got {:.2}",
        g1.total_width_pt
    );
}

#[test]
fn consecutive_footnotes_collapse_spacing_and_suppress_top_space_before_under_separator() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r><w:t>First</w:t></w:r><w:r><w:footnoteReference w:id="1"/></w:r>
      <w:r><w:t> and second</w:t></w:r><w:r><w:footnoteReference w:id="2"/></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let footnotes_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:footnote>
  <w:footnote w:id="1">
    <w:p><w:pPr><w:spacing w:before="200" w:after="160"/></w:pPr><w:r><w:footnoteRef/></w:r><w:r><w:t> NoteOne</w:t></w:r></w:p>
  </w:footnote>
  <w:footnote w:id="2">
    <w:p><w:pPr><w:spacing w:before="120" w:after="160"/></w:pPr><w:r><w:footnoteRef/></w:r><w:r><w:t> NoteTwo</w:t></w:r></w:p>
  </w:footnote>
</w:footnotes>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/footnotes.xml", footnotes_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paged = super::paginator::paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(paged.pages.len(), 1);
    let mut y1 = None;
    let mut y2 = None;
    for cmd in &paged.pages[0].ops {
        if let DrawCmd::TextSegment { baseline_y, seg, .. } = cmd {
            if seg.text.contains("NoteOne") {
                y1 = Some(*baseline_y);
            } else if seg.text.contains("NoteTwo") {
                y2 = Some(*baseline_y);
            }
        }
    }
    let (y1, y2) = (y1.expect("NoteOne"), y2.expect("NoteTwo"));
    let dy = y2 - y1;
    // Collapsed gap = max(after1=8pt, before2=6pt) = 8pt (not 8 + 6 = 14pt).
    assert!(
        dy < 22.0,
        "consecutive footnotes must collapse after/before spacing (expected dy ~19.5pt, got {dy:.2})"
    );
}

#[test]
fn page_anchored_wrapping_float_defers_to_next_page_when_retro_overflows() {
    // Construct a 1x1 PNG in memory for a tall page-anchored wrapping image.
    let png_1x1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let mut prior_paras = String::new();
    for i in 0..14 {
        prior_paras.push_str(&format!(
            r#"<w:p><w:r><w:t>Preceding content line {i} occupying upper body space before the tall figure.</w:t></w:r></w:p>"#
        ));
    }
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
  <w:body>
    {prior_paras}
    <w:p>
      <w:r>
        <w:drawing>
          <wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="1" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
            <wp:simplePos x="0" y="0"/>
            <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
            <wp:positionV relativeFrom="page"><wp:posOffset>1094740</wp:posOffset></wp:positionV>
            <wp:extent cx="5253355" cy="7443470"/>
            <wp:wrapTopAndBottom/>
            <wp:docPr id="1" name="TallFig"/>
            <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <pic:pic><pic:nvPicPr><pic:cNvPr id="0" name="a.png"/><pic:cNvPicPr/></pic:nvPicPr>
                <pic:blipFill><a:blip r:embed="rId1"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>
                <pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="5253355" cy="7443470"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>
              </pic:pic>
            </a:graphicData></a:graphic>
          </wp:anchor>
        </w:drawing>
      </w:r>
      <w:r><w:t>Caption below tall page-anchored figure</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#
    );
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/>
</Relationships>"#;
    let bytes = build_test_docx_bytes(&[
        ("word/document.xml", doc_xml.as_bytes()),
        ("word/_rels/document.xml.rels", rels_xml.as_bytes()),
        ("word/media/image1.png", png_1x1),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paged = super::paginator::paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(
        paged.pages.len(),
        2,
        "tall page-anchored wrapping figure overflowing prior body lines must defer to page 2"
    );
}

#[test]
fn display_math_followed_by_line_break_no_extra_blank_line() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:body>
    <w:p>
      <m:oMathPara><m:oMath><m:r><m:t>x=1</m:t></m:r></m:oMath></m:oMathPara>
      <w:r><w:br/></w:r>
      <m:oMathPara><m:oMath><m:r><m:t>y=2</m:t></m:r></m:oMath></m:oMathPara>
    </w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let BlockIR::Paragraph(para) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    let lines = super::linebreak::layout_paragraph_lines(para, 468.0, &ir.settings, &mut pool, &mut mb, None);
    assert_eq!(
        lines.len(),
        2,
        "display math immediately followed by <w:br/> must emit 2 lines without an extra blank line"
    );
}

#[test]
fn emoji_vertical_floor_excludes_dingbat_arrow_bullets() {
    let doc_xml = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
<w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
  <w:body>\
    <w:p><w:r><w:rPr><w:rFonts w:ascii=\"Times New Roman\" w:hAnsi=\"Times New Roman\"/><w:sz w:val=\"20\"/></w:rPr><w:t>Plain text</w:t></w:r></w:p>\
    <w:p><w:r><w:rPr><w:rFonts w:ascii=\"Times New Roman\" w:hAnsi=\"Times New Roman\"/><w:sz w:val=\"20\"/></w:rPr><w:t>Status \u{2705}</w:t></w:r></w:p>\
    <w:p><w:r><w:rPr><w:rFonts w:ascii=\"Times New Roman\" w:hAnsi=\"Times New Roman\"/><w:sz w:val=\"20\"/></w:rPr><w:t>\u{27A2} Arrow item</w:t></w:r></w:p>\
    <w:sectPr><w:pgSz w:w=\"12240\" w:h=\"15840\"/><w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\"/></w:sectPr>\
  </w:body>\
</w:document>";
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let heights: Vec<f64> = ir.sections[0]
        .blocks
        .iter()
        .map(|b| match b {
            BlockIR::Paragraph(p) => {
                super::linebreak::layout_paragraph_lines(p, 468.0, &ir.settings, &mut pool, &mut mb, None)[0].height_pt
            }
            _ => unreachable!(),
        })
        .collect();
    assert!(
        heights[1] > heights[0] + 1.0,
        "emoji check mark should apply Segoe UI Emoji vertical floor (plain={}, emoji={})",
        heights[0],
        heights[1]
    );
    assert!(
        (heights[2] - heights[0]).abs() < 0.5,
        "dingbat arrow U+27A2 must not inflate line height via emoji floor (plain={}, arrow={})",
        heights[0],
        heights[2]
    );
}

#[test]
fn explicit_tab_stop_uses_one_twip_tolerance() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr>
        <w:tabs>
          <w:tab w:val="left" w:pos="720"/>
          <w:tab w:val="left" w:pos="2880"/>
        </w:tabs>
        <w:ind w:left="720" w:hanging="720"/>
      </w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Courier New" w:hAnsi="Courier New"/><w:sz w:val="20"/></w:rPr><w:t>123456</w:t><w:tab/><w:t>B</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let BlockIR::Paragraph(para) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    // Courier New 10pt = 6.0pt/char -> 6 chars = 36.0pt == explicit tab stop at 720 twips (36.0pt).
    // With a 1-twip tolerance, a cursor sitting ~0.3pt before 36.0pt must snap to 36.0pt instead of jumping to 144.0pt.
    let mut p_close = para.clone();
    p_close.tabs = vec![
        TabStopIR { pos_pt: 36.3, align: TabAlignKind::Left, leader: TabLeaderKind::None, is_num_tab: false },
        TabStopIR { pos_pt: 144.0, align: TabAlignKind::Left, leader: TabLeaderKind::None, is_num_tab: false },
    ];
    let lines = super::linebreak::layout_paragraph_lines(&p_close, 468.0, &ir.settings, &mut pool, &mut mb, None);
    let b_x = lines[0]
        .items
        .iter()
        .find_map(|(x, it)| match it {
            super::linebreak::PlacedInline::Text(seg) if seg.text == "B" => Some(*x),
            _ => None,
        })
        .expect("B segment");
    assert!(
        (b_x - 36.3).abs() < 0.5,
        "tab stop 0.3pt ahead of cursor should match the 36.3pt stop rather than skipping to 144pt (got x={b_x})"
    );
}

#[test]
fn styled_line_break_run_size_expands_empty_line_height() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="18"/></w:rPr></w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="36"/></w:rPr><w:br/></w:r>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="18"/></w:rPr><w:t>Second line</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let BlockIR::Paragraph(para) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    let lines = super::linebreak::layout_paragraph_lines(para, 468.0, &ir.settings, &mut pool, &mut mb, None);
    assert_eq!(lines.len(), 2);
    assert!(
        lines[0].height_pt > lines[1].height_pt + 7.0,
        "18pt <w:br/> run on empty line must expand first line above 9pt pMark height (l0={}, l1={})",
        lines[0].height_pt,
        lines[1].height_pt
    );
}

#[test]
fn header_table_compound_outer_border_expands_extent_unlike_single() {
    let make_docx = |border_val: &str| {
        let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:p><w:r><w:t>Body text</w:t></w:r></w:p>
    <w:sectPr>
      <w:headerReference w:type="default" r:id="rId1"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="720" w:right="1440" w:bottom="1440" w:left="1440" w:header="540" w:footer="540"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
        let hdr_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:tbl>
    <w:tblPr>
      <w:tblW w:w="5000" w:type="pct"/>
      <w:tblBorders>
        <w:top w:val="{border_val}" w:sz="18" w:color="000000"/>
        <w:bottom w:val="{border_val}" w:sz="18" w:color="000000"/>
      </w:tblBorders>
    </w:tblPr>
    <w:tblGrid><w:gridCol w:w="9360"/></w:tblGrid>
    <w:tr><w:tc><w:p><w:r><w:t>Header row</w:t></w:r></w:p></w:tc></w:tr>
  </w:tbl>
</w:hdr>"#
        );
        let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
</Relationships>"#;
        build_test_docx(&[
            ("word/document.xml", doc_xml),
            ("word/header1.xml", &hdr_xml),
            ("word/_rels/document.xml.rels", rels_xml),
        ])
    };
    let measure_body_y = |bytes: &[u8]| -> f64 {
        let ir = extract_docx_bytes_to_ir(bytes, &CompileOptions::default()).expect("ir");
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let paged = super::paginator::paginate_document(&ir, &mut pool, &mut mb);
        paged.pages[0]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("Body") => Some(*baseline_y),
                _ => None,
            })
            .expect("body text")
    };
    let y_single = measure_body_y(&make_docx("single"));
    let y_double = measure_body_y(&make_docx("double"));
    assert!(
        y_double > y_single + 2.0,
        "compound double outer border on header table should push body lower than single border (single={y_single}, double={y_double})"
    );
}

#[test]
fn compat12_exact_table_row_adds_explicit_bottom_cell_margin() {
    let make_docx = |compat: u32| {
        let settings_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="{compat}"/>
  </w:compat>
</w:settings>"#
        );
        let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="5000" w:type="pct"/>
        <w:tblCellMar><w:top w:w="100" w:type="dxa"/><w:bottom w:w="160" w:type="dxa"/></w:tblCellMar>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="9360"/></w:tblGrid>
      <w:tr>
        <w:trPr><w:trHeight w:val="400" w:hRule="exact"/></w:trPr>
        <w:tc>
          <w:p><w:r><w:t>Exact row</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:p><w:r><w:t>After table</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
        let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
</Relationships>"#;
        build_test_docx(&[
            ("word/document.xml", doc_xml),
            ("word/settings.xml", &settings_xml),
            ("word/_rels/document.xml.rels", rels_xml),
        ])
    };
    let after_y = |bytes: &[u8]| -> f64 {
        let ir = extract_docx_bytes_to_ir(bytes, &CompileOptions::default()).expect("ir");
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let paged = super::paginator::paginate_document(&ir, &mut pool, &mut mb);
        paged.pages[0]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("After") => Some(*baseline_y),
                _ => None,
            })
            .expect("after table")
    };
    let y12 = after_y(&make_docx(12));
    let y15 = after_y(&make_docx(15));
    assert!(
        (y12 - y15 - 8.0).abs() < 1.0,
        "compat<=12 exact row with explicit tcMar bottom=8pt must expand by ~8pt over compat15 (y12={y12}, y15={y15})"
    );
}

#[test]
fn noto_sans_arabic_ui_resolves_to_times_new_roman_on_windows() {
    if !crate::metrics::is_pure_rust() {
        assert_eq!(
            crate::metrics::canonical_ms_family(Some("Noto Sans Arabic UI")),
            "Times New Roman"
        );
    }
}

#[test]
fn colliding_paragraph_top_and_bottom_floats_advance_to_next_page() {
    let png_1x1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
  <w:body>
    <w:p>
      <w:r><w:drawing>
        <wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="1" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
          <wp:simplePos x="0" y="0"/>
          <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
          <wp:positionV relativeFrom="paragraph"><wp:posOffset>300990</wp:posOffset></wp:positionV>
          <wp:extent cx="5200000" cy="8775700"/>
          <wp:wrapTopAndBottom/>
          <wp:docPr id="1" name="PageImg1"/>
          <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
            <pic:pic><pic:nvPicPr><pic:cNvPr id="0" name="a.png"/><pic:cNvPicPr/></pic:nvPicPr>
              <pic:blipFill><a:blip r:embed="rId1"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>
              <pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="5200000" cy="8775700"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>
            </pic:pic>
          </a:graphicData></a:graphic>
        </wp:anchor>
      </w:drawing></w:r>
    </w:p>
    <w:p>
      <w:r><w:drawing>
        <wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="2" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
          <wp:simplePos x="0" y="0"/>
          <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
          <wp:positionV relativeFrom="paragraph"><wp:posOffset>58420</wp:posOffset></wp:positionV>
          <wp:extent cx="5200000" cy="8915400"/>
          <wp:wrapTopAndBottom/>
          <wp:docPr id="2" name="PageImg2"/>
          <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
            <pic:pic><pic:nvPicPr><pic:cNvPr id="0" name="a.png"/><pic:cNvPicPr/></pic:nvPicPr>
              <pic:blipFill><a:blip r:embed="rId1"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>
              <pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="5200000" cy="8915400"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>
            </pic:pic>
          </a:graphicData></a:graphic>
        </wp:anchor>
      </w:drawing></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="907" w:right="1418" w:bottom="1418" w:left="992" w:header="539" w:footer="975"/></w:sectPr>
  </w:body>
</w:document>"#;
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/>
</Relationships>"#;
    let bytes = build_test_docx_bytes(&[
        ("word/document.xml", doc_xml.as_bytes()),
        ("word/_rels/document.xml.rels", rels_xml.as_bytes()),
        ("word/media/image1.png", png_1x1),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paged = super::paginator::paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(
        paged.pages.len(),
        2,
        "second tall paragraph-anchored TopAndBottom float colliding with existing full-page float must move to page 2"
    );
}

#[test]
fn defined_table_style_without_cell_margins_uses_zero_default_side_insets() {
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="table" w:styleId="BareGrid">
    <w:name w:val="Bare Grid"/>
    <w:tblPr>
      <w:tblBorders><w:top w:val="single" w:sz="4" w:color="000000"/></w:tblBorders>
    </w:tblPr>
  </w:style>
</w:styles>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr><w:tblStyle w:val="BareGrid"/><w:tblW w:w="4000" w:type="dxa"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
      <w:tr><w:tc><w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/styles.xml", styles_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Table(tbl) = &ir.sections[0].blocks[0] else {
        panic!("expected table");
    };
    let m = tbl.rows[0].cells[0].margins;
    assert!(
        m.left_pt.abs() < 1e-3 && m.right_pt.abs() < 1e-3,
        "standalone defined table style without tblCellMar must default to 0pt side insets, got L={} R={}",
        m.left_pt,
        m.right_pt
    );
}

#[test]
fn direct_tc_borders_nil_inside_does_not_erase_inherited_table_borders() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="4000" w:type="dxa"/>
        <w:tblBorders>
          <w:top w:val="single" w:sz="4" w:color="000000"/>
          <w:left w:val="single" w:sz="4" w:color="000000"/>
          <w:bottom w:val="single" w:sz="4" w:color="000000"/>
          <w:right w:val="single" w:sz="4" w:color="000000"/>
          <w:insideH w:val="single" w:sz="4" w:color="000000"/>
          <w:insideV w:val="single" w:sz="4" w:color="000000"/>
        </w:tblBorders>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="2000"/></w:tblGrid>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/><w:tcBorders><w:insideH w:val="nil"/><w:insideV w:val="nil"/></w:tcBorders></w:tcPr><w:p><w:r><w:t>A</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>B</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>C</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>D</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Table(tbl) = &ir.sections[0].blocks[0] else {
        panic!("expected table");
    };
    let b = tbl.rows[0].cells[0].borders;
    assert!(b.bottom.is_some(), "nil tcBorders insideH must not erase inherited insideH border");
    assert!(b.right.is_some(), "nil tcBorders insideV must not erase inherited insideV border");
}

#[test]
fn compat14_centered_exact_row_absorbs_top_tcmar_and_tiny_inline_icon_uses_host_run_floor() {
    let png_1x1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
        0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
        0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
        0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
        0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="14"/>
  </w:compat>
</w:settings>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:tbl>
      <w:tblPr><w:tblW w:w="5000" w:type="pct"/><w:tblLayout w:type="fixed"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="7200"/></w:tblGrid>
      <w:tr>
        <w:trPr><w:trHeight w:hRule="exact" w:val="800"/></w:trPr>
        <w:tc>
          <w:tcPr>
            <w:tcW w:w="7200" w:type="dxa"/>
            <w:tcMar><w:top w:w="200" w:type="dxa"/><w:bottom w:w="100" w:type="dxa"/></w:tcMar>
            <w:vAlign w:val="center"/>
          </w:tcPr>
          <w:p><w:r><w:t>Centered</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="7200" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>AfterExact</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/><w:rPr><w:sz w:val="16"/></w:rPr></w:pPr>
      <w:r>
        <w:rPr><w:sz w:val="36"/></w:rPr>
        <w:drawing>
          <wp:inline distT="0" distB="0" distL="0" distR="0">
            <wp:extent cx="101600" cy="101600"/>
            <wp:docPr id="1" name="Icon"/>
            <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <pic:pic><pic:nvPicPr><pic:cNvPr id="0" name="a.png"/><pic:cNvPicPr/></pic:nvPicPr>
                <pic:blipFill><a:blip r:embed="rId1"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>
                <pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="101600" cy="101600"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>
              </pic:pic>
            </a:graphicData></a:graphic>
          </wp:inline>
        </w:drawing>
      </w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="720" w:right="1440" w:bottom="720" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/image1.png"/>
</Relationships>"#;
    let bytes = build_test_docx_bytes(&[
        ("word/document.xml", doc_xml.as_bytes()),
        ("word/settings.xml", settings_xml.as_bytes()),
        ("word/_rels/document.xml.rels", rels_xml.as_bytes()),
        ("word/media/image1.png", png_1x1),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paged = super::paginator::paginate_document(&ir, &mut pool, &mut mb);
    let after_y = paged.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("AfterExact") => {
                Some(*baseline_y)
            }
            _ => None,
        })
        .expect("AfterExact");
    // top margin 36pt + exact 40pt + bottom tcMar 5pt = 81pt row2 start (not 91pt with top tcMar 10pt).
    assert!(
        after_y < 95.0,
        "compat14 centered exact row must absorb top tcMar (10pt) and add only bottom tcMar (5pt), got AfterExact baseline_y={after_y:.2}"
    );
    let BlockIR::Paragraph(icon_p) = &ir.sections[0].blocks[1] else {
        panic!("expected icon paragraph");
    };
    let lines = super::linebreak::layout_paragraph_lines(icon_p, 451.3, &ir.settings, &mut pool, &mut mb, None);
    assert!(
        lines[0].height_pt >= 18.0,
        "tiny 8pt inline icon inside an 18pt run must respect host run line height, got {:.2}",
        lines[0].height_pt
    );
}

#[test]
fn ext_leading_exact_baseline_and_sub_unit_auto_spacing_follow_word_metrics() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="300" w:lineRule="exact"/></w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="20"/></w:rPr><w:t>ExactLine</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="204" w:lineRule="auto"/></w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>TightAuto</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>SingleAuto</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx_bytes(&[("word/document.xml", doc_xml.as_bytes())]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);

    let BlockIR::Paragraph(p_exact) = &ir.sections[0].blocks[0] else {
        panic!("expected exact paragraph");
    };
    let l_exact = super::linebreak::layout_paragraph_lines(p_exact, 451.3, &ir.settings, &mut pool, &mut mb, None);
    assert!((l_exact[0].height_pt - 15.0).abs() < 0.05);
    assert!(
        (l_exact[0].baseline_offset_pt - 12.0).abs() < 0.5,
        "15pt exact line baseline must sit near 80% (12.0pt), got {:.2}",
        l_exact[0].baseline_offset_pt
    );

    let BlockIR::Paragraph(p_tight) = &ir.sections[0].blocks[1] else {
        panic!("expected tight auto paragraph");
    };
    let BlockIR::Paragraph(p_single) = &ir.sections[0].blocks[2] else {
        panic!("expected single auto paragraph");
    };
    let l_tight = super::linebreak::layout_paragraph_lines(p_tight, 451.3, &ir.settings, &mut pool, &mut mb, None);
    let l_single = super::linebreak::layout_paragraph_lines(p_single, 451.3, &ir.settings, &mut pool, &mut mb, None);
    assert!(
        l_tight[0].height_pt < l_single[0].height_pt - 1.0,
        "sub-1.0 auto line spacing (0.85x) must compress below 1.0x ({:.2} vs {:.2})",
        l_tight[0].height_pt,
        l_single[0].height_pt
    );
}

#[test]
fn dark_shading_auto_color_switches_to_white_while_light_shading_stays_black() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:shd w:val="clear" w:color="auto" w:fill="1F4E79"/></w:pPr>
      <w:r><w:rPr><w:color w:val="auto"/></w:rPr><w:t>DarkPara</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:shd w:val="clear" w:color="auto" w:fill="D9E1F2"/></w:pPr>
      <w:r><w:rPr><w:color w:val="auto"/></w:rPr><w:t>LightPara</w:t></w:r>
    </w:p>
    <w:p>
      <w:r><w:rPr><w:highlight w:val="darkBlue"/><w:color w:val="auto"/></w:rPr><w:t>DarkHl</w:t></w:r>
    </w:p>
    <w:tbl>
      <w:tblPr><w:tblW w:w="5000" w:type="pct"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr><w:shd w:val="clear" w:color="auto" w:fill="000000"/></w:tcPr>
          <w:p><w:r><w:t>DarkCell</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx_bytes(&[("word/document.xml", doc_xml.as_bytes())]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");

    let run_color = |block: &BlockIR| -> RgbColor {
        match block {
            BlockIR::Paragraph(p) => match &p.inlines[0] {
                InlineIR::Text(tr) => tr.style.color,
                _ => panic!("expected text"),
            },
            BlockIR::Table(t) => match &t.rows[0].cells[0].blocks[0] {
                BlockIR::Paragraph(p) => match &p.inlines[0] {
                    InlineIR::Text(tr) => tr.style.color,
                    _ => panic!("expected text"),
                },
                _ => panic!("expected cell paragraph"),
            },
        }
    };

    assert_eq!(run_color(&ir.sections[0].blocks[0]), RgbColor::WHITE);
    assert_eq!(run_color(&ir.sections[0].blocks[1]), RgbColor::BLACK);
    assert_eq!(run_color(&ir.sections[0].blocks[2]), RgbColor::WHITE);
    assert_eq!(run_color(&ir.sections[0].blocks[3]), RgbColor::WHITE);
}

#[test]
fn high_ansi_slot_and_dot_tab_leader_and_centered_tab_render_cleanly() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:r>
        <w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Courier New"/></w:rPr>
        <w:t>Caf&#233;</w:t>
      </w:r>
    </w:p>
    <w:p>
      <w:pPr><w:tabs><w:tab w:val="right" w:leader="dot" w:pos="5000"/></w:tabs></w:pPr>
      <w:r><w:t>Chapter</w:t><w:tab/><w:t>12</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:jc w:val="center"/></w:pPr>
      <w:r><w:t>Left</w:t><w:tab/><w:t>Right</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx_bytes(&[("word/document.xml", doc_xml.as_bytes())]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);

    let BlockIR::Paragraph(p_hansi) = &ir.sections[0].blocks[0] else {
        panic!("expected hAnsi paragraph");
    };
    let InlineIR::Text(tr) = &p_hansi.inlines[0] else {
        panic!("expected text run");
    };
    assert_eq!(tr.style.high_ansi_family.as_deref(), Some("Courier New"));

    let BlockIR::Paragraph(p_dot) = &ir.sections[0].blocks[1] else {
        panic!("expected dot leader paragraph");
    };
    let dot_lines = super::linebreak::layout_paragraph_lines(p_dot, 451.3, &ir.settings, &mut pool, &mut mb, None);
    let dot_texts: Vec<(f64, &str, f64)> = dot_lines[0]
        .items
        .iter()
        .filter_map(|(x, it)| match it {
            super::linebreak::PlacedInline::Text(seg) => Some((*x, seg.text.as_str(), seg.width_pt)),
            _ => None,
        })
        .collect();
    let chap = dot_texts.iter().find(|t| t.1 == "Chapter").expect("Chapter");
    let dots = dot_texts.iter().find(|t| t.1.contains('.')).expect("dot leader");
    let page = dot_texts.iter().find(|t| t.1 == "12").expect("page number");
    assert!(
        dots.0 >= chap.0 + chap.2 + 1.0 && dots.0 + dots.2 <= page.0 - 1.0,
        "dot leader must leave a dot-width gap on both sides: chap={chap:?} dots={dots:?} page={page:?}"
    );

    let BlockIR::Paragraph(p_ctr) = &ir.sections[0].blocks[2] else {
        panic!("expected centered tab paragraph");
    };
    let ctr_lines = super::linebreak::layout_paragraph_lines(p_ctr, 451.3, &ir.settings, &mut pool, &mut mb, None);
    let first_x = ctr_lines[0].items.first().map(|(x, _)| *x).unwrap_or(0.0);
    assert!(
        first_x > 100.0,
        "centered paragraph with default tab must stay centered rather than left-anchored, got x={first_x:.2}"
    );
}

#[test]
fn shared_row_horizontal_borders_and_nested_floating_table_and_omml_spacing() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math">
  <w:body>
    <w:p>
      <m:oMath>
        <m:f><m:num><m:r><m:t>a</m:t></m:r></m:num><m:den><m:r><m:t>b</m:t></m:r></m:den></m:f>
        <m:d><m:e><m:r><m:t>x&#x2026;y</m:t></m:r></m:e></m:d>
      </m:oMath>
    </w:p>
    <w:tbl>
      <w:tblPr><w:tblW w:w="7200" w:type="dxa"/><w:tblLayout w:type="fixed"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="3600"/><w:gridCol w:w="3600"/></w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr>
            <w:tcW w:w="3600" w:type="dxa"/>
            <w:tcBorders>
              <w:top w:val="single" w:sz="48" w:color="000000"/>
              <w:bottom w:val="single" w:sz="48" w:color="000000"/>
            </w:tcBorders>
          </w:tcPr>
          <w:p><w:r><w:t>Bordered</w:t></w:r></w:p>
        </w:tc>
        <w:tc>
          <w:tcPr><w:tcW w:w="3600" w:type="dxa"/></w:tcPr>
          <w:p><w:r><w:t>PlainLine1</w:t></w:r></w:p>
          <w:p><w:r><w:t>PlainLine2</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="3600" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>NextRow</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="3600" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>NextRight</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx_bytes(&[("word/document.xml", doc_xml.as_bytes())]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paged = super::paginator::paginate_document(&ir, &mut pool, &mut mb);

    assert_eq!(paged.pages.len(), 1);
    let mut p1_y = None;
    let mut p2_y = None;
    let mut next_y = None;
    for op in &paged.pages[0].ops {
        if let DrawCmd::TextSegment { baseline_y, seg, .. } = op {
            if seg.text.contains("PlainLine1") {
                p1_y = Some(*baseline_y);
            } else if seg.text.contains("PlainLine2") {
                p2_y = Some(*baseline_y);
            } else if seg.text.contains("NextRow") {
                next_y = Some(*baseline_y);
            }
        }
    }
    let (p1_y, p2_y, next_y) = (p1_y.expect("PlainLine1"), p2_y.expect("PlainLine2"), next_y.expect("NextRow"));
    let line_step = p2_y - p1_y;
    let row_gap = next_y - p2_y;
    assert!(
        row_gap >= line_step + 4.5,
        "shared 6pt top+bottom sibling borders must expand taller plain cell row height: step={line_step:.2} row_gap={row_gap:.2}"
    );
}

#[test]
fn centered_and_right_list_headers_align_marker_with_text_on_single_line() {
    let numbering_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="1">
    <w:lvl w:ilvl="0">
      <w:start w:val="1"/>
      <w:numFmt w:val="decimal"/>
      <w:lvlText w:val="%1."/>
      <w:suff w:val="tab"/>
      <w:pPr>
        <w:tabs><w:tab w:val="num" w:pos="720"/></w:tabs>
        <w:ind w:left="720" w:hanging="360"/>
      </w:pPr>
    </w:lvl>
    <w:lvl w:ilvl="1">
      <w:start w:val="1"/>
      <w:numFmt w:val="decimal"/>
      <w:lvlText w:val="%1.%2."/>
      <w:suff w:val="space"/>
      <w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>
</w:numbering>"#;

    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr>
        <w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr>
        <w:jc w:val="center"/>
      </w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>Centered Tab Header</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:numPr><w:ilvl w:val="1"/><w:numId w:val="1"/></w:numPr>
        <w:ind w:left="0" w:firstLine="709"/>
        <w:jc w:val="center"/>
      </w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>Centered Space FirstLine</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr>
        <w:tabs><w:tab w:val="clear" w:pos="720"/><w:tab w:val="right" w:pos="9000"/></w:tabs>
        <w:ind w:left="0" w:firstLine="709"/>
        <w:jc w:val="center"/>
      </w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>Centered Tab Overridden</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr>
        <w:ind w:left="360" w:hanging="360"/>
        <w:jc w:val="right"/>
      </w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>Right Tab Header</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:numPr><w:ilvl w:val="1"/><w:numId w:val="1"/></w:numPr>
        <w:jc w:val="right"/>
      </w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>Right Space Header</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr>
        <w:jc w:val="center"/>
      </w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>Left</w:t><w:tab/><w:t>Part</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;

    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/numbering.xml", numbering_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let avail_w = 11906.0 / 20.0 - 144.0;

    let line_bounds = |p: &ParagraphIR, pool: &mut FontPool, mb: &mut MathFallbackBank| -> (usize, f64, f64, f64) {
        let lines = super::linebreak::layout_paragraph_lines(p, avail_w, &ir.settings, pool, mb, None);
        let texts: Vec<(f64, f64)> = lines[0]
            .items
            .iter()
            .filter_map(|(x, it)| match it {
                super::linebreak::PlacedInline::Text(seg) => Some((*x, *x + seg.width_pt)),
                _ => None,
            })
            .collect();
        let marker_x = texts.first().map(|t| t.0).unwrap_or(0.0);
        let first_body_x = texts.get(1).map(|t| t.0).unwrap_or(marker_x);
        let end_x = texts.last().map(|t| t.1).unwrap_or(0.0);
        (lines.len(), marker_x, first_body_x, end_x)
    };

    // 0: centered + suff=tab + level left=36pt hanging=18pt => line_left=18pt, gap=18pt
    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else { panic!("p0") };
    let (n0, mx0, bx0, ex0) = line_bounds(p0, &mut pool, &mut mb);
    assert_eq!(n0, 1, "centered tab list heading must stay on 1 line");
    assert!((bx0 - mx0 - 18.0).abs() < 0.25, "marker-to-text gap must equal hanging tab (18pt), got {}", bx0 - mx0);
    assert!((((mx0 + ex0) * 0.5) - ((18.0 + avail_w) * 0.5)).abs() < 0.5, "marker+text must center as one line: mx={mx0:.2} ex={ex0:.2}");

    // 1: centered + suff=space + direct left=0 firstLine=35.45pt
    let BlockIR::Paragraph(p1) = &ir.sections[0].blocks[1] else { panic!("p1") };
    let (n1, mx1, bx1, ex1) = line_bounds(p1, &mut pool, &mut mb);
    assert_eq!(n1, 1, "centered space firstLine list heading must stay on 1 line");
    assert!(mx1 > 100.0 && bx1 - mx1 < 35.0, "marker must move with centered text: mx={mx1:.2} bx={bx1:.2}");
    assert!((((mx1 + ex1) * 0.5) - ((35.45 + avail_w) * 0.5)).abs() < 0.5, "space-suffixed heading must center as one line: mx={mx1:.2} ex={ex1:.2}");

    // 2: centered + suff=tab + direct firstLine + right tab at 9000 dxa (must not break to 2 lines)
    let BlockIR::Paragraph(p2) = &ir.sections[0].blocks[2] else { panic!("p2") };
    let (n2, mx2, bx2, ex2) = line_bounds(p2, &mut pool, &mut mb);
    assert_eq!(n2, 1, "centered list heading with unrelated right tab must stay on 1 line");
    assert!(mx2 > 100.0 && bx2 > mx2, "marker and text must move together into center: mx={mx2:.2} bx={bx2:.2}");
    assert!((((mx2 + ex2) * 0.5) - ((35.45 + avail_w) * 0.5)).abs() < 0.5, "overridden tab heading must center as one line");

    // 3: right + suff=tab + direct left=18pt hanging=18pt
    let BlockIR::Paragraph(p3) = &ir.sections[0].blocks[3] else { panic!("p3") };
    let (n3, mx3, bx3, ex3) = line_bounds(p3, &mut pool, &mut mb);
    assert_eq!(n3, 1, "right-aligned tab list heading must stay on 1 line");
    assert!((ex3 - avail_w).abs() < 0.5, "right-aligned heading must end at right margin: ex={ex3:.2} avail={avail_w:.2}");
    assert!((bx3 - mx3 - 18.0).abs() < 0.25, "right-aligned marker must stay attached to heading: mx={mx3:.2} bx={bx3:.2}");

    // 4: right + suff=space + level indents
    let BlockIR::Paragraph(p4) = &ir.sections[0].blocks[4] else { panic!("p4") };
    let (n4, mx4, bx4, ex4) = line_bounds(p4, &mut pool, &mut mb);
    assert_eq!(n4, 1, "right-aligned space list heading must stay on 1 line");
    assert!((ex4 - avail_w).abs() < 0.5, "right-aligned space heading must end at right margin: ex={ex4:.2}");
    assert!(mx4 > 250.0 && bx4 - mx4 < 35.0, "right-aligned space marker must sit immediately before text: mx={mx4:.2} bx={bx4:.2}");

    // 5: centered + suff=tab + inline <w:tab/> (only num tab in para.tabs)
    let BlockIR::Paragraph(p5) = &ir.sections[0].blocks[5] else { panic!("p5") };
    let (n5, mx5, _bx5, ex5) = line_bounds(p5, &mut pool, &mut mb);
    assert_eq!(n5, 1, "centered list paragraph with inline tab must stay on 1 line");
    assert!(mx5 > 100.0 && ex5 < avail_w - 50.0, "centered list paragraph with inline tab must center marker+text: mx={mx5:.2} ex={ex5:.2}");

    // Verify paginated DrawCmds share identical baseline_y between marker and heading text.
    let paged = paginate_document(&ir, &mut pool, &mut mb);
    let mut y_marker = None;
    let mut y_heading = None;
    for op in &paged.pages[0].ops {
        if let DrawCmd::TextSegment { baseline_y, seg, .. } = op {
            if seg.text == "1." && y_marker.is_none() {
                y_marker = Some(*baseline_y);
            } else if seg.text.contains("Centered") && y_heading.is_none() {
                y_heading = Some(*baseline_y);
            }
        }
    }
    assert!(
        (y_marker.expect("marker") - y_heading.expect("heading")).abs() < 0.05,
        "marker and centered heading text must share the same baseline_y"
    );
}

#[test]
fn multilevel_list_cleared_num_tab_with_first_line_uses_default_tab_stop() {
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:defaultTabStop w:val="708"/>
</w:settings>"#;
    let numbering_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="2">
    <w:lvl w:ilvl="0">
      <w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/><w:suff w:val="tab"/>
      <w:pPr>
        <w:tabs><w:tab w:val="num" w:pos="1080"/></w:tabs>
        <w:ind w:left="1080" w:hanging="540"/>
      </w:pPr>
    </w:lvl>
    <w:lvl w:ilvl="1">
      <w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1.%2."/><w:suff w:val="tab"/>
      <w:pPr>
        <w:tabs><w:tab w:val="num" w:pos="1800"/></w:tabs>
        <w:ind w:left="1800" w:hanging="720"/>
      </w:pPr>
    </w:lvl>
    <w:lvl w:ilvl="2">
      <w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1.%2.%3."/><w:suff w:val="tab"/>
      <w:pPr>
        <w:tabs><w:tab w:val="num" w:pos="2160"/></w:tabs>
        <w:ind w:left="2160" w:hanging="720"/>
      </w:pPr>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="5"><w:abstractNumId w:val="2"/></w:num>
</w:numbering>"#;
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:name w:val="Normal"/>
  </w:style>
  <w:style w:type="paragraph" w:styleId="ParentCleared">
    <w:name w:val="Parent Cleared"/>
    <w:basedOn w:val="Normal"/>
    <w:pPr>
      <w:tabs><w:tab w:val="clear" w:pos="1800"/></w:tabs>
    </w:pPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="ChildList">
    <w:name w:val="Child List"/>
    <w:basedOn w:val="ParentCleared"/>
    <w:pPr>
      <w:numPr><w:ilvl w:val="1"/><w:numId w:val="5"/></w:numPr>
    </w:pPr>
  </w:style>
</w:styles>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr>
        <w:numPr><w:ilvl w:val="0"/><w:numId w:val="5"/></w:numPr>
      </w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>Section</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:numPr><w:ilvl w:val="1"/><w:numId w:val="5"/></w:numPr>
        <w:tabs><w:tab w:val="clear" w:pos="1800"/></w:tabs>
        <w:ind w:left="0" w:firstLine="709"/>
        <w:jc w:val="both"/>
      </w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>Clause body text with cleared numbering tab stop.</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:numPr><w:ilvl w:val="2"/><w:numId w:val="5"/></w:numPr>
        <w:tabs><w:tab w:val="clear" w:pos="2160"/></w:tabs>
        <w:ind w:left="0" w:firstLine="709"/>
        <w:jc w:val="both"/>
      </w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>Subclause body text with cleared numbering tab stop.</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:numPr><w:ilvl w:val="1"/><w:numId w:val="5"/></w:numPr>
        <w:jc w:val="both"/>
      </w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>Uncleared clause retains level num tab at 90pt.</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:pStyle w:val="ChildList"/>
        <w:jc w:val="both"/>
      </w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>Child style list keeps num tab despite ancestor style clear.</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;

    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/styles.xml", styles_xml),
        ("word/numbering.xml", numbering_xml),
        ("word/settings.xml", settings_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);

    let first_marker_and_text_x = |p: &ParagraphIR, pool: &mut FontPool, mb: &mut MathFallbackBank| -> (f64, f64) {
        let lines = super::linebreak::layout_paragraph_lines(p, 451.3, &ir.settings, pool, mb, None);
        let texts: Vec<(f64, &str)> = lines[0]
            .items
            .iter()
            .filter_map(|(x, it)| match it {
                super::linebreak::PlacedInline::Text(seg) => Some((*x, seg.text.as_str())),
                _ => None,
            })
            .collect();
        (texts[0].0, texts[1].0)
    };

    // Level 1 (%1.%2.) with clear@1800 and left=0 firstLine=709 (35.45pt):
    // marker "1.1." starts at 35.45pt, ends ~53.45pt; next defaultTabStop = 2 * 35.4 = 70.8pt (NOT 90pt!).
    let BlockIR::Paragraph(p1) = &ir.sections[0].blocks[1] else { panic!("p1") };
    assert!(p1.tabs.is_empty(), "direct <w:tab w:val=\"clear\" w:pos=\"1800\"/> must clear level num tab: {:?}", p1.tabs);
    assert!((p1.ind_left_pt - 0.0).abs() < 1e-3 && (p1.ind_first_line_pt - 35.45).abs() < 0.05);
    let (mx1, tx1) = first_marker_and_text_x(p1, &mut pool, &mut mb);
    assert!((mx1 - 35.45).abs() < 0.1, "marker must start at firstLine=35.45pt, got {mx1:.2}");
    assert!((tx1 - 70.8).abs() < 0.2, "text after cleared num tab must land on 2*defaultTabStop (70.8pt), got {tx1:.2}");

    // Level 2 (%1.%2.%3.) with clear@2160 and left=0 firstLine=709 (35.45pt):
    // marker "1.1.1." starts at 35.45pt, ends ~62.45pt; next defaultTabStop = 70.8pt (NOT 108pt!).
    let BlockIR::Paragraph(p2) = &ir.sections[0].blocks[2] else { panic!("p2") };
    assert!(p2.tabs.is_empty(), "direct clear@2160 must clear level num tab: {:?}", p2.tabs);
    let (mx2, tx2) = first_marker_and_text_x(p2, &mut pool, &mut mb);
    assert!((mx2 - 35.45).abs() < 0.1, "level-2 marker must start at 35.45pt, got {mx2:.2}");
    assert!((tx2 - 70.8).abs() < 0.2, "level-2 text after cleared num tab must land on 70.8pt, got {tx2:.2}");

    // Control: level 1 WITHOUT clear/override still lands on the 90.0pt num/hanging tab.
    let BlockIR::Paragraph(p3) = &ir.sections[0].blocks[3] else { panic!("p3") };
    let (mx3, tx3) = first_marker_and_text_x(p3, &mut pool, &mut mb);
    assert!((mx3 - 54.0).abs() < 0.1, "uncleared level-1 marker starts at left-hanging=54pt, got {mx3:.2}");
    assert!((tx3 - 90.0).abs() < 0.2, "uncleared level-1 text must still land on 90pt num tab, got {tx3:.2}");

    // Control: `<w:tab w:val="clear"/>` on an ancestor style BEFORE a child style attaches `numPr`
    // must NOT strip the child style's `<w:tab w:val="num"/>`.
    let BlockIR::Paragraph(p4) = &ir.sections[0].blocks[4] else { panic!("p4") };
    let (mx4, tx4) = first_marker_and_text_x(p4, &mut pool, &mut mb);
    assert!((mx4 - 54.0).abs() < 0.1, "child style marker starts at 54pt, got {mx4:.2}");
    assert!((tx4 - 90.0).abs() < 0.2, "ancestor clear before numPr must preserve 90pt num tab, got {tx4:.2}");
}

#[test]
fn narrow_fixed_table_cell_clamps_excessive_first_line_across_adjacent_runs() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="4388" w:type="dxa"/>
        <w:tblLayout w:type="fixed"/>
        <w:tblCellMar>
          <w:left w:w="0" w:type="dxa"/>
          <w:right w:w="0" w:type="dxa"/>
        </w:tblCellMar>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="388"/><w:gridCol w:w="4000"/></w:tblGrid>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcW w:w="388" w:type="dxa"/></w:tcPr>
          <w:p>
            <w:pPr><w:ind w:firstLine="567"/><w:jc w:val="center"/></w:pPr>
            <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="20"/></w:rPr><w:t>&#x2116;</w:t></w:r>
            <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="20"/></w:rPr><w:t>1</w:t></w:r>
          </w:p>
        </w:tc>
        <w:tc>
          <w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr>
          <w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="20"/></w:rPr><w:t>RowWithFirstLine</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcW w:w="388" w:type="dxa"/></w:tcPr>
          <w:p>
            <w:pPr><w:ind w:firstLine="567"/></w:pPr>
            <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="20"/></w:rPr><w:t>&#x0410;</w:t></w:r>
            <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="20"/></w:rPr><w:t>&#x0411;</w:t></w:r>
          </w:p>
        </w:tc>
        <w:tc>
          <w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr>
          <w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="20"/></w:rPr><w:t>RowTwoRunsAB</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:tc>
          <w:tcPr>
            <w:tcW w:w="388" w:type="dxa"/>
            <w:tcMar><w:left w:w="108" w:type="dxa"/><w:right w:w="108" w:type="dxa"/></w:tcMar>
          </w:tcPr>
          <w:p>
            <w:pPr><w:ind w:firstLine="567"/></w:pPr>
            <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>1</w:t></w:r>
            <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>.</w:t></w:r>
          </w:p>
        </w:tc>
        <w:tc>
          <w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr>
          <w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="20"/></w:rPr><w:t>RowPaddedDot</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:tc>
          <w:tcPr>
            <w:tcW w:w="388" w:type="dxa"/>
            <w:tcMar><w:left w:w="108" w:type="dxa"/><w:right w:w="108" w:type="dxa"/></w:tcMar>
          </w:tcPr>
          <w:p>
            <w:pPr><w:ind w:firstLine="567"/></w:pPr>
            <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>&#x2116;</w:t></w:r>
            <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="24"/></w:rPr><w:t>1</w:t></w:r>
          </w:p>
        </w:tc>
        <w:tc>
          <w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr>
          <w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="20"/></w:rPr><w:t>RowPaddedNo1</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
      <w:tr>
        <w:tc>
          <w:tcPr><w:tcW w:w="388" w:type="dxa"/></w:tcPr>
          <w:p>
            <w:pPr><w:jc w:val="center"/></w:pPr>
            <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="20"/></w:rPr><w:t>&#x2116;</w:t></w:r>
            <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="20"/></w:rPr><w:t>1</w:t></w:r>
          </w:p>
        </w:tc>
        <w:tc>
          <w:tcPr><w:tcW w:w="4000" w:type="dxa"/></w:tcPr>
          <w:p><w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:sz w:val="20"/></w:rPr><w:t>RowBaselineNoFirstLine</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;

    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);

    let BlockIR::Table(tbl) = &ir.sections[0].blocks[0] else {
        panic!("expected table");
    };
    for (row_idx, avail_cell_w) in [(0usize, 19.4f64), (1, 19.4), (2, 8.6), (3, 8.6)] {
        let BlockIR::Paragraph(p) = &tbl.rows[row_idx].cells[0].blocks[0] else {
            panic!("expected paragraph in row {row_idx}");
        };
        let lines = super::linebreak::layout_paragraph_lines(p, avail_cell_w, &ir.settings, &mut pool, &mut mb, None);
        assert_eq!(
            lines.len(),
            1,
            "narrow fixed cell row {row_idx} with firstLine=28.35pt > cell width must keep adjacent runs on 1 line"
        );
        let first_x = lines[0].items.first().map(|(x, _)| *x).unwrap_or(99.0);
        assert!(
            first_x < avail_cell_w,
            "clamped firstLine text must start inside cell width {avail_cell_w:.1}pt, got x={first_x:.2}"
        );
    }

    // Verify full table pagination: rows with excessive firstLine must match the single-line height
    // of the baseline row (no 2-line inflation).
    let paged = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(paged.pages.len(), 1);
    let find_y = |needle: &str| -> f64 {
        paged.pages[0]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains(needle) => Some(*baseline_y),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing {needle}"))
    };
    let y0 = find_y("RowWithFirstLine");
    let y1 = find_y("RowTwoRunsAB");
    let y2 = find_y("RowPaddedDot");
    let y3 = find_y("RowPaddedNo1");
    let y4 = find_y("RowBaselineNoFirstLine");
    let h0 = y1 - y0;
    let h1 = y2 - y1;
    let h2 = y3 - y2;
    let h3 = y4 - y3;
    assert!(
        h0 < 16.0 && h1 < 16.0 && h2 < 18.0 && h3 < 18.0,
        "narrow cells with firstLine=567 dxa must not inflate table row heights to 2 lines: h0={h0:.2} h1={h1:.2} h2={h2:.2} h3={h3:.2}"
    );
}

#[test]
fn revised_paragraph_final_line_change_bar_extends_across_space_after() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:spacing w:after="160" w:line="240" w:lineRule="auto"/></w:pPr>
      <w:ins w:id="1" w:author="Reviewer"><w:r><w:t>Tracked paragraph with post spacing.</w:t></w:r></w:ins>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>
      <w:r><w:t>Unrevised following paragraph.</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let opts = CompileOptions {
        revisions: crate::RevisionsMode::Markup,
        comments: crate::CommentsMode::Hide,
        ..Default::default()
    };
    let ir = extract_docx_bytes_to_ir(&bytes, &opts).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paged = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(paged.pages.len(), 1);
    let bar_h = paged.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::FillRect { w, h, color, .. }
                if *color == RgbColor::BLACK && (*w - 0.75).abs() < 0.01 =>
            {
                Some(*h)
            }
            _ => None,
        })
        .expect("change bar FillRect");
    // Single 10pt line (~11.5pt) plus 8pt space_after (160 dxa) => >= 19pt.
    assert!(
        bar_h >= 19.0,
        "final revised line change bar must extend across eff_after (8pt), got h={bar_h:.2}"
    );
}

#[test]
fn mirrored_margins_place_change_bar_on_outside_margin_of_odd_pages() {
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:mirrorMargins/>
</w:settings>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:ins w:id="1" w:author="Editor"><w:r><w:t>Odd page revision.</w:t></w:r></w:ins></w:p>
    <w:p><w:r><w:br w:type="page"/></w:r></w:p>
    <w:p><w:ins w:id="2" w:author="Editor"><w:r><w:t>Even page revision.</w:t></w:r></w:ins></w:p>
    <w:sectPr><w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1224" w:right="1022" w:bottom="1224" w:left="1613"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/settings.xml", settings_xml),
    ]);
    let opts = CompileOptions {
        revisions: crate::RevisionsMode::Markup,
        comments: crate::CommentsMode::Hide,
        ..Default::default()
    };
    let ir = extract_docx_bytes_to_ir(&bytes, &opts).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paged = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(paged.pages.len(), 2);
    let find_bar_x = |page_idx: usize| -> f64 {
        paged.pages[page_idx]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::FillRect { x, w, color, .. }
                    if *color == RgbColor::BLACK && (*w - 0.75).abs() < 0.01 =>
                {
                    Some(*x)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing change bar on page {page_idx}"))
    };
    let odd_x = find_bar_x(0);
    let even_x = find_bar_x(1);
    // Page width 612pt, outside margin 51.1pt: odd page bar near 612 - 51.1 + 25.55 = 586.45pt;
    // even page outside margin is on the left near 51.1 - 25.55 = 25.55pt.
    assert!(
        odd_x > 570.0 && odd_x < 600.0,
        "odd mirrored page change bar must sit on right outside margin (~586pt), got {odd_x:.2}"
    );
    assert!(
        even_x > 15.0 && even_x < 40.0,
        "even mirrored page change bar must sit on left outside margin (~25pt), got {even_x:.2}"
    );
}

#[test]
fn centered_paragraph_with_explicit_left_tab_centers_full_line_extent() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr>
        <w:tabs><w:tab w:val="left" w:pos="5206"/></w:tabs>
        <w:jc w:val="center"/>
      </w:pPr>
      <w:r><w:t>(Place)</w:t><w:tab/><w:t>(Date)</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr>
        <w:tabs><w:tab w:val="right" w:pos="9000"/></w:tabs>
        <w:jc w:val="center"/>
      </w:pPr>
      <w:r><w:t>LeftText</w:t><w:tab/><w:t>RightText</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11910" w:h="16840"/><w:pgMar w:top="1040" w:right="708" w:bottom="280" w:left="850"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);

    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected p0");
    };
    let lines0 = super::linebreak::layout_paragraph_lines(p0, 517.6, &ir.settings, &mut pool, &mut mb, None);
    let place_x = lines0[0]
        .items
        .iter()
        .find_map(|(x, it)| match it {
            super::linebreak::PlacedInline::Text(s) if s.text.contains("Place") => Some(*x),
            _ => None,
        })
        .expect("Place");
    let date_x = lines0[0]
        .items
        .iter()
        .find_map(|(x, it)| match it {
            super::linebreak::PlacedInline::Text(s) if s.text.contains("Date") => Some(*x),
            _ => None,
        })
        .expect("Date");
    assert!(
        place_x > 80.0 && ((date_x - place_x) - 260.3).abs() < 1.0,
        "centered line with leaderless explicit left tab must shift whole extent while keeping 260.3pt tab span: place_x={place_x:.2}, date_x={date_x:.2}"
    );

    let BlockIR::Paragraph(p1) = &ir.sections[0].blocks[1] else {
        panic!("expected p1");
    };
    let lines1 = super::linebreak::layout_paragraph_lines(p1, 517.6, &ir.settings, &mut pool, &mut mb, None);
    let left_x = lines1[0]
        .items
        .iter()
        .find_map(|(x, it)| match it {
            super::linebreak::PlacedInline::Text(s) if s.text.contains("LeftText") => Some(*x),
            _ => None,
        })
        .expect("LeftText");
    assert!(
        left_x < 5.0,
        "centered paragraph using explicit right tab must remain anchored at left margin, got left_x={left_x:.2}"
    );
}

#[test]
fn header_wrapping_anchor_exclusions_shift_following_header_paragraph() {
    let rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
</Relationships>"#;
    let hdr_rels_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/img1.png"/>
</Relationships>"#;
    let header_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
       xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
       xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
       xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
       xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
  <w:p>
    <w:r>
      <w:drawing>
        <wp:anchor distT="0" distB="0" distL="0" distR="114300" simplePos="0" relativeHeight="1" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1">
          <wp:simplePos x="0" y="0"/>
          <wp:positionH relativeFrom="column"><wp:posOffset>0</wp:posOffset></wp:positionH>
          <wp:positionV relativeFrom="paragraph"><wp:posOffset>0</wp:posOffset></wp:positionV>
          <wp:extent cx="1905000" cy="635000"/>
          <wp:wrapThrough wrapText="bothSides"/>
          <wp:docPr id="1" name="Logo"/>
          <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
            <pic:pic>
              <pic:nvPicPr><pic:cNvPr id="1" name="Logo"/><pic:cNvPicPr/></pic:nvPicPr>
              <pic:blipFill><a:blip r:embed="rId1"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>
              <pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="1905000" cy="635000"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>
            </pic:pic>
          </a:graphicData></a:graphic>
        </wp:anchor>
      </w:drawing>
    </w:r>
  </w:p>
  <w:p><w:r><w:t>HEADER_LABEL</w:t></w:r></w:p>
</w:hdr>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:p><w:r><w:t>Body text.</w:t></w:r></w:p>
    <w:sectPr>
      <w:headerReference w:type="default" r:id="rId1"/>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx_bytes(&[
        ("word/document.xml", doc_xml.as_bytes()),
        ("word/_rels/document.xml.rels", rels_xml.as_bytes()),
        ("word/header1.xml", header_xml.as_bytes()),
        ("word/_rels/header1.xml.rels", hdr_rels_xml.as_bytes()),
        ("word/media/img1.png", TINY_1X1_PNG),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paged = paginate_document(&ir, &mut pool, &mut mb);
    assert_eq!(paged.pages.len(), 1);
    let lbl_x = paged.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { x, seg, .. } if seg.text.contains("HEADER_LABEL") => Some(*x),
            _ => None,
        })
        .expect("HEADER_LABEL");
    // Left margin 72pt + image 150pt + distR 9pt = 231pt.
    assert!(
        lbl_x > 220.0,
        "header paragraph beside wrapThrough logo (150pt + 9pt) must wrap right of logo, got x={lbl_x:.2}"
    );
}

#[test]
fn num_id_zero_preserves_non_list_ancestor_hanging_indent() {
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="HangingBase">
    <w:name w:val="HangingBase"/>
    <w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="NumberedChild">
    <w:name w:val="NumberedChild"/>
    <w:basedOn w:val="HangingBase"/>
    <w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>
  </w:style>
</w:styles>"#;
    let numbering_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="0">
    <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="0"/></w:num>
</w:numbering>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:pStyle w:val="NumberedChild"/><w:numPr><w:numId w:val="0"/></w:numPr></w:pPr>
      <w:r><w:t>Paragraph keeping non-list ancestor hanging indent.</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/styles.xml", styles_xml),
        ("word/numbering.xml", numbering_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    assert!(p.list_marker.is_none());
    assert!(
        (p.ind_left_pt - 36.0).abs() < 0.5 && (p.ind_first_line_pt + 18.0).abs() < 0.5,
        "non-list ancestor hanging indent must be preserved when numId=0 cancels child numbering: left={:.2}, first={:.2}",
        p.ind_left_pt,
        p.ind_first_line_pt
    );
}

#[test]
fn rotated_anchor_aligns_by_visual_bounding_box() {
    let png_1x1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
        0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
        0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78,
        0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
        0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdImg" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/rot.png"/>
</Relationships>"#;
    // Unrotated 200pt x 40pt (2540000 x 508000 EMU), rotated 90 deg (5400000).
    // Visual AABB is 40pt x 200pt; page width 600pt (12000 dxa), right margin 72pt (1440 dxa),
    // so right margin edge is 528pt and visual left edge is 488pt -> unrotated center X = 508pt -> ax = 408pt.
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
  <w:body>
    <w:p>
      <w:r>
        <w:drawing>
          <wp:anchor behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1" relativeHeight="1">
            <wp:simplePos x="0" y="0"/>
            <wp:positionH relativeFrom="margin"><wp:align>right</wp:align></wp:positionH>
            <wp:positionV relativeFrom="margin"><wp:align>top</wp:align></wp:positionV>
            <wp:extent cx="2540000" cy="508000"/>
            <wp:wrapNone/>
            <wp:docPr id="1" name="Rotated"/>
            <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
              <pic:pic>
                <pic:nvPicPr><pic:cNvPr id="1" name="Rotated"/><pic:cNvPicPr/></pic:nvPicPr>
                <pic:blipFill><a:blip r:embed="rIdImg"/></pic:blipFill>
                <pic:spPr><a:xfrm rot="5400000"><a:off x="0" y="0"/><a:ext cx="2540000" cy="508000"/></a:xfrm></pic:spPr>
              </pic:pic>
            </a:graphicData></a:graphic>
          </wp:anchor>
        </w:drawing>
      </w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="12000" w:h="16000"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx_raw(&[
        ("_rels/.rels", root_rels.as_bytes()),
        ("word/_rels/document.xml.rels", doc_rels.as_bytes()),
        ("word/document.xml", doc_xml.as_bytes()),
        ("word/media/rot.png", png_1x1),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut math_bank);
    let (cx, cy) = pag.pages[0]
        .ops
        .iter()
        .chain(&pag.pages[0].fg_ops)
        .find_map(|op| match op {
            DrawCmd::RotatedGroup { pivot_x, pivot_y, .. } => Some((*pivot_x, *pivot_y)),
            _ => None,
        })
        .expect("rotated image draw cmd");
    assert!(
        (cx - 508.0).abs() < 1.5,
        "rotated right-aligned anchor center X must align visual right edge to 528pt (cx=508pt), got cx={cx:.2}"
    );
    assert!(
        (cy - 172.0).abs() < 1.5,
        "rotated top-aligned anchor center Y must align visual top edge to 72pt (cy=172pt), got cy={cy:.2}"
    );
}

#[test]
fn tbl_pr_ex_row_jc_and_sub_four_pt_auto_spacer_row() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr><w:tblW w:w="8000" w:type="dxa"/><w:jc w:val="left"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="2000"/><w:gridCol w:w="6000"/></w:tblGrid>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:pPr><w:spacing w:before="0" w:after="0"/><w:rPr><w:sz w:val="2"/></w:rPr></w:pPr></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="6000" w:type="dxa"/></w:tcPr><w:p><w:pPr><w:spacing w:before="0" w:after="0"/><w:rPr><w:sz w:val="2"/></w:rPr></w:pPr></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tblPrEx><w:jc w:val="right"/></w:tblPrEx>
        <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>RIGHT_ROW</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut math_bank);
    let (rx, ry) = pag.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { x, baseline_y, seg, .. } if seg.text.contains("RIGHT_ROW") => {
                Some((*x, *baseline_y))
            }
            _ => None,
        })
        .expect("RIGHT_ROW");
    // Body width = 595.3 - 144 = 451.3pt; right edge = 523.3pt; 100pt cell starts near 423.3pt.
    assert!(
        rx > 410.0,
        "row with tblPrEx jc=right must shift narrow cell to right edge (~423pt), got x={rx:.2}"
    );
    // First row has 1pt font -> height ~1.2pt (well below 4pt), so row 2 baseline is below 72 + 1.2 + 11.
    assert!(
        ry < 86.0,
        "1pt Auto spacer row must not be inflated to 4pt floor, got row 2 baseline y={ry:.2}"
    );
}

#[test]
fn split_center_aligned_atleast_row_retains_min_height_on_continuation() {
    let mut paras = String::new();
    for i in 1..=8 {
        paras.push_str(&format!(
            r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>Line {i}</w:t></w:r></w:p>"#
        ));
    }
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr><w:tblW w:w="6000" w:type="dxa"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
      <w:tr>
        <w:trPr><w:trHeight w:val="1200" w:hRule="atLeast"/></w:trPr>
        <w:tc><w:tcPr><w:tcW w:w="6000" w:type="dxa"/><w:vAlign w:val="center"/></w:tcPr>{paras}</w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="6000" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>FOLLOW_ROW</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="3600"/><w:pgMar w:top="720" w:right="1440" w:bottom="720" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#
    );
    let bytes = build_test_docx(&[("word/document.xml", &doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut math_bank);
    assert!(pag.pages.len() >= 2, "row must split onto page 2");
    let follow_y = pag.pages[1]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("FOLLOW_ROW") => {
                Some(*baseline_y)
            }
            _ => None,
        })
        .expect("FOLLOW_ROW on page 2");
    // Top margin 36pt + continued row atLeast floor 60pt (1200 twips) -> FOLLOW_ROW starts >= 96pt.
    assert!(
        follow_y >= 96.0,
        "center-aligned atLeast split row must preserve 60pt floor on continuation page, got FOLLOW_ROW y={follow_y:.2}"
    );
}

#[test]
fn continuous_section_overflow_collapses_first_block_before_against_carried_after() {
    let mut filler = String::new();
    for i in 1..=9 {
        filler.push_str(&format!(
            r#"<w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>Filler {i}</w:t></w:r></w:p>"#
        ));
    }
    let doc_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    {filler}
    <w:p>
      <w:pPr>
        <w:spacing w:before="0" w:after="240" w:line="240" w:lineRule="auto"/>
        <w:sectPr><w:pgSz w:w="11906" w:h="4300"/><w:pgMar w:top="720" w:right="1440" w:bottom="720" w:left="1440"/></w:sectPr>
      </w:pPr>
      <w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>Outgoing carrier</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:spacing w:before="480" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>
      <w:r><w:rPr><w:sz w:val="24"/></w:rPr><w:t>NEXT_SEC_OPEN</w:t></w:r>
    </w:p>
    <w:sectPr><w:type w:val="continuous"/><w:pgSz w:w="11906" w:h="4300"/><w:pgMar w:top="720" w:right="1440" w:bottom="720" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#
    );
    let bytes = build_test_docx(&[("word/document.xml", &doc_xml)]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let pag = paginate_document(&ir, &mut pool, &mut math_bank);
    assert_eq!(pag.pages.len(), 2, "opening paragraph of continuous section must overflow to page 2");
    let open_y = pag.pages[1]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("NEXT_SEC_OPEN") => {
                Some(*baseline_y)
            }
            _ => None,
        })
        .expect("NEXT_SEC_OPEN on page 2");
    // Top margin 36pt + collapsed space_before (24pt - 12pt carried_after = 12pt) + ~11pt ascent = ~59pt (not ~71pt).
    assert!(
        open_y < 64.0,
        "overflowing opening block of continuous section must collapse before against outgoing carried_after, got y={open_y:.2}"
    );
}

#[test]
fn grid_character_indents_use_normal_font_size_and_cancel_negative_hanging_chars() {
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults>
    <w:rPrDefault><w:rPr><w:sz w:val="21"/><w:szCs w:val="21"/></w:rPr></w:rPrDefault>
  </w:docDefaults>
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:name w:val="Normal"/>
    <w:rPr><w:sz w:val="24"/><w:szCs w:val="24"/></w:rPr>
  </w:style>
</w:styles>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:ind w:leftChars="200"/></w:pPr>
      <w:r><w:t>Normal-based leftChars</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:ind w:leftChars="-200" w:hangingChars="200" w:hanging="480"/></w:pPr>
      <w:r><w:t>Negative leftChars matching hangingChars</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
      <w:docGrid w:type="lines" w:linePitch="312"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/styles.xml", styles_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected p0");
    };
    let BlockIR::Paragraph(p1) = &ir.sections[0].blocks[1] else {
        panic!("expected p1");
    };
    assert!(
        (p0.ind_left_pt - 24.0).abs() < 0.25,
        "leftChars=200 must resolve against Normal 12pt (24pt), not docDefaults 10.5pt (21pt), got {:.2}",
        p0.ind_left_pt
    );
    assert!(
        p1.ind_left_pt.abs() < 0.25,
        "leftChars=-200 paired with hangingChars=200 and no explicit w:left must clamp left indent to 0pt, got {:.2}",
        p1.ind_left_pt
    );
}

#[test]
fn dengxian_12pt_on_standard_docgrid_advances_two_grid_rows() {
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat><w:useFELayout/></w:compat>
</w:settings>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:rPr><w:rFonts w:eastAsia="DengXian"/><w:sz w:val="21"/></w:rPr></w:pPr>
      <w:r><w:rPr><w:rFonts w:eastAsia="DengXian"/><w:sz w:val="21"/></w:rPr><w:t>十点五磅等线</w:t></w:r>
    </w:p>
    <w:p>
      <w:pPr><w:rPr><w:rFonts w:eastAsia="DengXian"/><w:sz w:val="24"/></w:rPr></w:pPr>
      <w:r><w:rPr><w:rFonts w:eastAsia="DengXian"/><w:sz w:val="24"/></w:rPr><w:t>十二磅等线</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
      <w:docGrid w:type="lines" w:linePitch="312"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/settings.xml", settings_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let BlockIR::Paragraph(p105) = &ir.sections[0].blocks[0] else {
        panic!("expected p105");
    };
    let BlockIR::Paragraph(p12) = &ir.sections[0].blocks[1] else {
        panic!("expected p12");
    };
    let l105 = super::linebreak::layout_paragraph_lines(p105, 400.0, &ir.settings, &mut pool, &mut math_bank, None);
    let l12 = super::linebreak::layout_paragraph_lines(p12, 400.0, &ir.settings, &mut pool, &mut math_bank, None);
    assert!(
        (l105[0].height_pt - 15.6).abs() < 0.25,
        "DengXian 10.5pt on 15.6pt docGrid must stay 1 grid row (15.6pt), got {:.2}",
        l105[0].height_pt
    );
    assert!(
        (l12[0].height_pt - 31.2).abs() < 0.25,
        "DengXian 12pt on 15.6pt docGrid must advance to 2 grid rows (31.2pt), got {:.2}",
        l12[0].height_pt
    );
}

#[test]
fn table_vmerge_continue_direct_tc_mar_shares_row_padding() {
    let make_doc = |cont_tcmar: &str| {
        let body = format!(
            r#"<w:tbl>
  <w:tblPr>
    <w:tblW w:w="8000" w:type="dxa"/>
    <w:tblCellMar>
      <w:top w:w="0" w:type="dxa"/>
      <w:bottom w:w="0" w:type="dxa"/>
    </w:tblCellMar>
  </w:tblPr>
  <w:tblGrid><w:gridCol w:w="4000"/><w:gridCol w:w="4000"/></w:tblGrid>
  <w:tr>
    <w:tc>
      <w:tcPr><w:vMerge w:val="restart"/></w:tcPr>
      <w:p><w:r><w:t>SpanTop</w:t></w:r></w:p>
    </w:tc>
    <w:tc>
      <w:p><w:r><w:t>RowZero</w:t></w:r></w:p>
    </w:tc>
  </w:tr>
  <w:tr>
    <w:tc>
      <w:tcPr><w:vMerge/>{cont_tcmar}</w:tcPr>
      <w:p/>
    </w:tc>
    <w:tc>
      <w:p><w:r><w:t>RowOne</w:t></w:r></w:p>
    </w:tc>
  </w:tr>
  <w:tr>
    <w:tc><w:p><w:r><w:t>LeftTwo</w:t></w:r></w:p></w:tc>
    <w:tc><w:p><w:r><w:t>RowTwo</w:t></w:r></w:p></w:tc>
  </w:tr>
</w:tbl>"#
        );
        let bytes = minimal_docx(&body);
        let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let paginated = paginate_document(&ir, &mut pool, &mut math_bank);
        paginated.pages[0]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("RowTwo") => {
                    Some(*baseline_y)
                }
                _ => None,
            })
            .expect("RowTwo baseline")
    };

    let y_plain = make_doc("");
    let y_padded = make_doc(
        r#"<w:tcMar><w:top w:w="144" w:type="dxa"/><w:bottom w:w="144" w:type="dxa"/></w:tcMar>"#,
    );
    let delta = y_padded - y_plain;
    assert!(
        (delta - 14.4).abs() < 0.75,
        "vMerge=continue direct top+bottom tcMar (14.4pt) must expand shared row height, got delta={delta:.2} (plain={y_plain:.2}, padded={y_padded:.2})"
    );
}

#[test]
fn polygon_through_wrap_preserves_concave_pocket_while_tight_uses_envelope() {
    // U-shaped concave polygon in normalized [0..1] coordinates:
    // left arm x in [0.0, 0.25], right arm x in [0.75, 1.0], bottom bridge y in [0.6, 1.0].
    let u_poly: Vec<(f64, f64)> = vec![
        (0.0, 0.0),
        (0.25, 0.0),
        (0.25, 0.6),
        (0.75, 0.6),
        (0.75, 0.0),
        (1.0, 0.0),
        (1.0, 1.0),
        (0.0, 1.0),
    ];

    let mut through_out = Vec::new();
    super::paginator::push_polygon_float_exclusions(
        &mut through_out,
        100.0,
        50.0,
        100.0,
        100.0,
        0.0,
        0.0,
        0.0,
        0.0,
        WrapMode::Through(WrapSide::BothSides),
        &u_poly,
        None,
        None,
    );
    let upper_through: Vec<_> = through_out
        .iter()
        .filter(|e| e.y_top_pt < 95.0 && e.y_bottom_pt > 65.0)
        .collect();
    assert!(
        upper_through.iter().any(|e| e.x_left_pt <= 101.0 && e.x_right_pt <= 126.0)
            && upper_through.iter().any(|e| e.x_left_pt >= 174.0 && e.x_right_pt >= 199.0),
        "WrapMode::Through must emit separate left/right exclusion arms around the concave pocket: {upper_through:?}"
    );
    assert!(
        !upper_through.iter().any(|e| e.x_left_pt < 130.0 && e.x_right_pt > 170.0),
        "WrapMode::Through must not seal the concave interior pocket: {upper_through:?}"
    );

    let mut tight_out = Vec::new();
    super::paginator::push_polygon_float_exclusions(
        &mut tight_out,
        100.0,
        50.0,
        100.0,
        100.0,
        0.0,
        0.0,
        0.0,
        0.0,
        WrapMode::Tight(WrapSide::BothSides),
        &u_poly,
        None,
        None,
    );
    let upper_tight: Vec<_> = tight_out
        .iter()
        .filter(|e| e.y_top_pt < 95.0 && e.y_bottom_pt > 65.0)
        .collect();
    assert!(
        !upper_tight.is_empty()
            && upper_tight.iter().all(|e| e.x_left_pt <= 101.0 && e.x_right_pt >= 199.0),
        "WrapMode::Tight must enclose the outer contour across the concave top: {upper_tight:?}"
    );
}

#[test]
fn inline_zero_height_connector_preserves_zero_height_without_double_descent() {
    let body = r#"
<w:p>
  <w:pPr><w:rPr><w:rFonts w:ascii="Georgia" w:hAnsi="Georgia"/><w:sz w:val="16"/></w:rPr></w:pPr>
  <w:r>
    <w:rPr><w:rFonts w:ascii="Georgia" w:hAnsi="Georgia"/><w:sz w:val="16"/></w:rPr>
    <w:drawing>
      <wp:inline distT="0" distB="0" distL="0" distR="0"
        xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
        xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
        xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
        <wp:extent cx="4572000" cy="0"/>
        <wp:docPr id="1" name="RuleConnector"/>
        <a:graphic>
          <a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
            <wps:wsp>
              <wps:spPr>
                <a:xfrm><a:off x="0" y="0"/><a:ext cx="4572000" cy="0"/></a:xfrm>
                <a:prstGeom prst="line"><a:avLst/></a:prstGeom>
                <a:noFill/>
                <a:ln w="9525"><a:solidFill><a:srgbClr val="333333"/></a:solidFill></a:ln>
              </wps:spPr>
            </wps:wsp>
          </a:graphicData>
        </a:graphic>
      </wp:inline>
    </w:drawing>
  </w:r>
</w:p>
<w:p><w:r><w:t>AfterRule</w:t></w:r></w:p>"#;
    let bytes = minimal_docx(body);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let para = match &ir.sections[0].blocks[0] {
        BlockIR::Paragraph(p) => p,
        _ => unreachable!(),
    };
    assert!(
        para.space_after_pt.abs() < 0.05,
        "direct-layout must subtract inline rule descent pad instead of doubling space_after_pt (got {})",
        para.space_after_pt
    );
    let has_compact_rule = para.inlines.iter().any(|inl| match inl {
        InlineIR::InlineImage(im) => im.height_pt <= 4.0,
        InlineIR::InlineComposite(c) => c.height_pt <= 4.0,
        _ => false,
    });
    assert!(
        has_compact_rule,
        "explicit cy=0 inline connector must not fall back to 24pt default height: {:?}",
        para.inlines
    );
}

#[test]
fn inline_table_picture_keeps_compact_visual_effect_extent() {
    let png_1x1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00,
        0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdImg" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/pixel.png"/>
</Relationships>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
            xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture">
  <w:body>
    <w:tbl>
      <w:tblGrid><w:gridCol w:w="3600"/></w:tblGrid>
      <w:tr><w:tc><w:p><w:r><w:drawing>
        <wp:inline distT="0" distB="0" distL="0" distR="0">
          <wp:extent cx="635000" cy="635000"/>
          <wp:effectExtent l="6350" t="6350" r="6350" b="6350"/>
          <wp:docPr id="1" name="CellPic"/>
          <a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture">
            <pic:pic>
              <pic:nvPicPr><pic:cNvPr id="1" name="CellPic"/><pic:cNvPicPr/></pic:nvPicPr>
              <pic:blipFill><a:blip r:embed="rIdImg"/><a:stretch/></pic:blipFill>
              <pic:spPr>
                <a:xfrm><a:off x="0" y="0"/><a:ext cx="635000" cy="635000"/></a:xfrm>
                <a:prstGeom prst="rect"><a:avLst/></a:prstGeom>
                <a:ln w="12700"><a:noFill/><a:prstDash val="solid"/></a:ln>
              </pic:spPr>
            </pic:pic>
          </a:graphicData></a:graphic>
        </wp:inline>
      </w:drawing></w:r></w:p></w:tc></w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx_raw(&[
        ("_rels/.rels", root_rels.as_bytes()),
        ("word/_rels/document.xml.rels", doc_rels.as_bytes()),
        ("word/document.xml", doc_xml.as_bytes()),
        ("word/media/pixel.png", png_1x1),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let tbl = match &ir.sections[0].blocks[0] {
        BlockIR::Table(t) => t,
        _ => unreachable!(),
    };
    let para = match &tbl.rows[0].cells[0].blocks[0] {
        BlockIR::Paragraph(p) => p,
        _ => unreachable!(),
    };
    let img = para.inlines.iter().find_map(|inl| match inl {
        InlineIR::InlineImage(im) => Some(im),
        _ => None,
    }).expect("inline image in table cell");
    assert!(
        (img.effect_top_pt - 0.5).abs() < 0.05 && (img.effect_bottom_pt - 0.5).abs() < 0.05,
        "compact 0.5pt effectExtent on bordered table inline image must be preserved (got t={}, b={})",
        img.effect_top_pt,
        img.effect_bottom_pt
    );
}

#[test]
fn textbox_no_autofit_without_overflow_hides_second_overflow_line() {
    let body = r#"
<w:p>
  <w:r>
    <w:drawing>
      <wp:anchor distT="0" distB="0" distL="0" distR="0" simplePos="0" relativeHeight="1" behindDoc="0" locked="0" layoutInCell="1" allowOverlap="1"
        xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
        xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
        xmlns:wps="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
        <wp:simplePos x="0" y="0"/>
        <wp:positionH relativeFrom="page"><wp:posOffset>914400</wp:posOffset></wp:positionH>
        <wp:positionV relativeFrom="page"><wp:posOffset>914400</wp:posOffset></wp:positionV>
        <wp:extent cx="914400" cy="228600"/>
        <wp:wrapNone/>
        <wp:docPr id="1" name="ClippedBox"/>
        <a:graphic>
          <a:graphicData uri="http://schemas.microsoft.com/office/word/2010/wordprocessingShape">
            <wps:wsp>
              <wps:spPr><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></wps:spPr>
              <wps:txbx>
                <w:txbxContent>
                  <w:p><w:r><w:rPr><w:sz w:val="28"/></w:rPr><w:t>FirstVisibleLine</w:t></w:r></w:p>
                  <w:p><w:r><w:rPr><w:sz w:val="28"/></w:rPr><w:t>HiddenOverflowLine</w:t></w:r></w:p>
                </w:txbxContent>
              </wps:txbx>
              <wps:bodyPr lIns="0" tIns="0" rIns="0" bIns="0" anchor="t"><a:noAutofit/></wps:bodyPr>
            </wps:wsp>
          </a:graphicData>
        </a:graphic>
      </wp:anchor>
    </w:drawing>
  </w:r>
</w:p>"#;
    let bytes = minimal_docx(body);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paginated = paginate_document(&ir, &mut pool, &mut math_bank);
    let all_text: String = paginated.pages[0]
        .fg_ops
        .iter()
        .chain(paginated.pages[0].ops.iter())
        .filter_map(|op| match op {
            DrawCmd::TextSegment { seg, .. } => Some(seg.text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        all_text.contains("FirstVisibleLine"),
        "first line of noAutofit textbox must stay visible: {all_text:?}"
    );
    assert!(
        !all_text.contains("HiddenOverflowLine"),
        "second line beyond fixed box height without vertOverflow=overflow must be hidden: {all_text:?}"
    );
}

#[test]
fn vmerge_continue_shared_margins_expand_at_least_row_height() {
    let make_doc = |continue_tc_mar: &str| -> f64 {
        let body = format!(
            r#"
<w:tbl>
  <w:tblGrid><w:gridCol w:w="2400"/><w:gridCol w:w="4800"/></w:tblGrid>
  <w:tr>
    <w:tc><w:tcPr><w:vMerge w:val="restart"/></w:tcPr><w:p><w:r><w:t>Span</w:t></w:r></w:p></w:tc>
    <w:tc><w:p><w:r><w:t>Top</w:t></w:r></w:p></w:tc>
  </w:tr>
  <w:tr>
    <w:trPr><w:cantSplit/><w:trHeight w:val="600" w:hRule="atLeast"/></w:trPr>
    <w:tc><w:tcPr><w:vMerge/>{continue_tc_mar}</w:tcPr><w:p/></w:tc>
    <w:tc><w:p><w:r><w:t>RowTwo</w:t></w:r></w:p></w:tc>
  </w:tr>
  <w:tr>
    <w:tc><w:p><w:r><w:t>After</w:t></w:r></w:p></w:tc>
    <w:tc><w:p><w:r><w:t>RowThree</w:t></w:r></w:p></w:tc>
  </w:tr>
</w:tbl>"#
        );
        let bytes = minimal_docx(&body);
        let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let paginated = paginate_document(&ir, &mut pool, &mut math_bank);
        paginated.pages[0]
            .ops
            .iter()
            .find_map(|op| match op {
                DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("RowThree") => {
                    Some(*baseline_y)
                }
                _ => None,
            })
            .expect("RowThree baseline")
    };

    let y_plain = make_doc("");
    let y_padded = make_doc(
        r#"<w:tcMar><w:top w:w="144" w:type="dxa"/><w:bottom w:w="144" w:type="dxa"/></w:tcMar>"#,
    );
    assert!(
        y_padded - y_plain > 10.0,
        "shared row tcMar from sibling vMerge=continue cell must add to atLeast row floor (plain={y_plain:.2}, padded={y_padded:.2})"
    );
}

#[test]
fn mirrored_margin_review_pane_places_odd_change_bar_between_body_and_pane() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdSettings" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings" Target="settings.xml"/>
  <Relationship Id="rIdComments" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/comments" Target="comments.xml"/>
</Relationships>"#;
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:mirrorMargins/>
</w:settings>"#;
    let comments_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:comments xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:comment w:id="0" w:author="Reviewer" w:date="2026-01-01T00:00:00Z">
    <w:p><w:r><w:t>Margin note</w:t></w:r></w:p>
  </w:comment>
</w:comments>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:commentRangeStart w:id="0"/>
      <w:ins w:id="1" w:author="Editor" w:date="2026-01-01T00:00:00Z">
        <w:r><w:t>Inserted mirrored line</w:t></w:r>
      </w:ins>
      <w:commentRangeEnd w:id="0"/>
      <w:r><w:commentReference w:id="0"/></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1080" w:bottom="1440" w:left="2160"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/settings.xml", settings_xml),
        ("word/comments.xml", comments_xml),
        ("word/document.xml", doc_xml),
    ]);
    let opts = CompileOptions {
        revisions: crate::RevisionsMode::Markup,
        comments: crate::CommentsMode::Margin,
        ..CompileOptions::default()
    };
    let ir = extract_docx_bytes_to_ir(&bytes, &opts).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut math_bank = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paginated = paginate_document(&ir, &mut pool, &mut math_bank);
    let page = &paginated.pages[0];
    // On odd page with mirrorMargins and open review pane, change bar sits just past body right
    // (`page_w - eff_mr + 3.0`) rather than deep inside the right comment strip.
    let expected_x = page.width_pt - 54.0 + 3.0;
    let has_strip_bar = page.ops.iter().chain(page.fg_ops.iter()).any(|op| {
        matches!(
            op,
            DrawCmd::FillRect { x, w, h, .. }
                if *w <= 1.5 && *h >= 4.0 && ((*x + *w * 0.5) - expected_x).abs() < 2.0
        )
    });
    assert!(
        has_strip_bar,
        "odd mirrored page with open review pane must place change bar near x={expected_x:.2}"
    );
}

#[test]
fn implicit_hanging_list_tab_beats_style_tab_stop_right_of_left() {
    let numbering_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="1">
    <w:lvl w:ilvl="0">
      <w:start w:val="1"/>
      <w:numFmt w:val="decimal"/>
      <w:lvlText w:val="%1."/>
      <w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>
</w:numbering>"#;
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:name w:val="Normal"/>
  </w:style>
  <w:style w:type="paragraph" w:styleId="ListWithUserTab">
    <w:basedOn w:val="Normal"/>
    <w:pPr>
      <w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr>
      <w:tabs>
        <w:tab w:val="clear" w:pos="720"/>
        <w:tab w:val="left" w:pos="993"/>
      </w:tabs>
    </w:pPr>
  </w:style>
</w:styles>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:pStyle w:val="ListWithUserTab"/></w:pPr>
      <w:r><w:t>Item text</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/styles.xml", styles_xml),
        ("word/numbering.xml", numbering_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    let lines = super::linebreak::layout_paragraph_lines(p0, 451.3, &ir.settings, &mut pool, &mut mb, None);
    let texts: Vec<(f64, &str)> = lines[0]
        .items
        .iter()
        .filter_map(|(x, it)| match it {
            super::linebreak::PlacedInline::Text(seg) => Some((*x, seg.text.as_str())),
            _ => None,
        })
        .collect();
    assert!(texts.len() >= 2, "expected marker + text, got {texts:?}");
    assert!(
        (texts[0].0 - 18.0).abs() < 0.2,
        "marker must start at left-hanging=18.0pt, got {:.2}",
        texts[0].0
    );
    assert!(
        (texts[1].0 - 36.0).abs() < 0.2,
        "implicit hanging list tab at 36.0pt must beat style tab at 49.65pt, got {:.2}",
        texts[1].0
    );
}

#[test]
fn contextual_spacing_suppresses_top_before_across_consecutive_table_rows() {
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/>
  </w:compat>
</w:settings>"#;
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:name w:val="Normal"/>
  </w:style>
  <w:style w:type="paragraph" w:styleId="CellCtx">
    <w:basedOn w:val="Normal"/>
    <w:pPr>
      <w:spacing w:before="240" w:after="120"/>
      <w:contextualSpacing/>
    </w:pPr>
  </w:style>
</w:styles>"#;
    let make_tbl_doc = |row0_style: &str| {
        let doc_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="5000" w:type="dxa"/>
        <w:tblLayout w:type="fixed"/>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="5000"/></w:tblGrid>
      <w:tr><w:tc><w:tcPr><w:tcW w:w="5000" w:type="dxa"/></w:tcPr>
        <w:p><w:pPr>{row0_style}</w:pPr><w:r><w:t>RowAlpha</w:t></w:r></w:p>
      </w:tc></w:tr>
      <w:tr><w:tc><w:tcPr><w:tcW w:w="5000" w:type="dxa"/></w:tcPr>
        <w:p><w:pPr><w:pStyle w:val="CellCtx"/></w:pPr><w:r><w:t>RowBeta</w:t></w:r></w:p>
      </w:tc></w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#
        );
        build_test_docx(&[
            ("word/document.xml", &doc_xml),
            ("word/styles.xml", styles_xml),
            ("word/settings.xml", settings_xml),
        ])
    };
    let row_gap = |bytes: &[u8]| -> f64 {
        let ir = extract_docx_bytes_to_ir(bytes, &CompileOptions::default()).expect("ir");
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let paginated = paginate_document(&ir, &mut pool, &mut mb);
        let mut y_a = None;
        let mut y_b = None;
        for op in &paginated.pages[0].ops {
            if let super::paginator::DrawCmd::TextSegment { baseline_y, seg, .. } = op {
                if seg.text.contains("RowAlpha") {
                    y_a = Some(*baseline_y);
                } else if seg.text.contains("RowBeta") {
                    y_b = Some(*baseline_y);
                }
            }
        }
        y_b.expect("RowBeta") - y_a.expect("RowAlpha")
    };
    let gap_same = row_gap(&make_tbl_doc(r#"<w:pStyle w:val="CellCtx"/>"#));
    let gap_diff = row_gap(&make_tbl_doc(""));
    assert!(
        gap_diff - gap_same >= 10.0,
        "contextualSpacing must suppress 12pt space_before on row 2 when row 1 has the same style: same={gap_same:.2}, diff={gap_diff:.2}"
    );
}

#[test]
fn transitional_start_end_hanging_list_with_zero_num_tab_aligns_at_zero() {
    let numbering_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="1">
    <w:lvl w:ilvl="0">
      <w:start w:val="1"/>
      <w:numFmt w:val="decimal"/>
      <w:lvlText w:val="%1."/>
      <w:pPr><w:tabs><w:tab w:val="num" w:pos="0"/></w:tabs><w:ind w:start="432" w:hanging="432"/></w:pPr>
    </w:lvl>
    <w:lvl w:ilvl="1">
      <w:start w:val="1"/>
      <w:numFmt w:val="decimal"/>
      <w:lvlText w:val="%1.%2."/>
      <w:pPr>
        <w:tabs><w:tab w:val="num" w:pos="0"/></w:tabs>
        <w:ind w:start="574" w:hanging="432"/>
      </w:pPr>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>
</w:numbering>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr>
        <w:numPr><w:ilvl w:val="1"/><w:numId w:val="1"/></w:numPr>
        <w:tabs>
          <w:tab w:val="clear" w:pos="708"/>
          <w:tab w:val="left" w:pos="142"/>
          <w:tab w:val="left" w:pos="567"/>
        </w:tabs>
        <w:ind w:hanging="432" w:start="567" w:end="0"/>
        <w:jc w:val="both"/>
      </w:pPr>
      <w:r><w:t>Long clause text that wraps onto a second continuation line to verify hanging indent alignment in numbered paragraphs exported with start and end attributes.</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/numbering.xml", numbering_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected paragraph");
    };
    let lines = super::linebreak::layout_paragraph_lines(p0, 320.0, &ir.settings, &mut pool, &mut mb, None);
    assert!(lines.len() >= 2, "paragraph must wrap to >= 2 lines");
    let first_x = lines[0]
        .items
        .iter()
        .find_map(|(x, it)| matches!(it, super::linebreak::PlacedInline::Text(_)).then_some(*x))
        .expect("marker x");
    let cont_x = lines[1]
        .items
        .iter()
        .find_map(|(x, it)| matches!(it, super::linebreak::PlacedInline::Text(_)).then_some(*x))
        .expect("continuation x");
    assert!(
        first_x.abs() < 0.2,
        "number marker must sit at 0.0pt without +6.75pt shift, got {first_x:.2}"
    );
    assert!(
        (cont_x - 21.6).abs() < 0.2,
        "continuation line must align at +21.6pt (432 dxa), got {cont_x:.2}"
    );
}

#[test]
fn missing_swiss_face_only_changes_empty_table_marks_in_fe_headers() {
    let ns = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    let rs = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let rels = format!(r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
        <Relationship Id="h" Type="{rs}/header" Target="header1.xml"/></Relationships>"#);
    let xml = format!(r#"<w:document xmlns:w="{ns}" xmlns:r="{rs}"><w:body><w:p/>
        <w:sectPr><w:headerReference w:type="default" r:id="h"/></w:sectPr></w:body></w:document>"#);
    let fonts = format!(r#"<w:fonts xmlns:w="{ns}"><w:font w:name="Missing Swiss Test Face">
        <w:altName w:val="Calibri"/><w:family w:val="swiss"/></w:font></w:fonts>"#);
    let props = r#"<w:pPr><w:rPr><w:rFonts w:ascii="Missing Swiss Test Face"/></w:rPr></w:pPr>"#;
    let header = format!(r#"<w:hdr xmlns:w="{ns}">
        <w:p>{props}</w:p>
        <w:tbl><w:tblGrid><w:gridCol w:w="2000"/></w:tblGrid><w:tr><w:tc>
            <w:p>{props}<w:r><w:t>Title</w:t></w:r></w:p><w:p>{props}</w:p>
        </w:tc></w:tr></w:tbl><w:p>{props}</w:p></w:hdr>"#);
    for enabled in [false, true] {
        let flag = if enabled { "<w:useFELayout/>" } else { "" };
        let settings = format!(r#"<w:settings xmlns:w="{ns}"><w:compat>{flag}</w:compat></w:settings>"#);
        let bytes = build_test_docx(&[
            ("word/document.xml", &xml),
            ("word/settings.xml", &settings),
            ("word/fontTable.xml", &fonts),
            ("word/header1.xml", &header),
            ("word/_rels/document.xml.rels", &rels),
        ]);
        let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).unwrap();
        let hdr = ir.sections[0].headers_footers.default_header.as_ref().unwrap();
        let BlockIR::Table(table) = &hdr.blocks[1] else { panic!() };
        let cell = &table.rows[0].cells[0].blocks;
        let uses_fe = |block: &BlockIR| matches!(block, BlockIR::Paragraph(p)
            if p.p_mark_style.requested_family == "Malgun Gothic");
        assert!(!uses_fe(&hdr.blocks[0]));
        assert!(!uses_fe(&cell[0]));
        assert_eq!(uses_fe(&cell[1]), enabled);
        assert_eq!(uses_fe(&hdr.blocks[2]), enabled);
    }
}

#[test]
fn footnote_clearance_preserves_final_pair_and_empty_rtl_spacer() {
    let ns = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    let notes = format!(r#"<w:footnotes xmlns:w="{ns}"><w:footnote w:id="1"><w:p>
        <w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="exact"/></w:pPr>
        <w:r><w:t>Note</w:t></w:r></w:p></w:footnote></w:footnotes>"#);
    let settings = format!(r#"<w:settings xmlns:w="{ns}"><w:compat><w:useFELayout/></w:compat></w:settings>"#);
    let make = |body: &str| {
        let xml = format!(r#"<w:document xmlns:w="{ns}"><w:body>
          <w:p><w:pPr><w:spacing w:before="0" w:after="0" w:line="400" w:lineRule="exact"/></w:pPr>
            <w:r><w:t>Reference</w:t><w:footnoteReference w:id="1"/></w:r></w:p>
          {body}<w:sectPr><w:pgSz w:w="10000" w:h="3760"/>
            <w:pgMar w:top="720" w:right="720" w:bottom="720" w:left="720"/>
          </w:sectPr></w:body></w:document>"#);
        let bytes = build_test_docx(&[
            ("word/document.xml", &xml),
            ("word/settings.xml", &settings),
            ("word/footnotes.xml", &notes),
        ]);
        let mut ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).unwrap();
        ir.footnote_sep_height_pt = 16.0;
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        paginate_document(&ir, &mut pool, &mut mb)
    };
    // The body holds 88pt after reserving the note. The last line ends at 84pt.
    for (after, expected) in [(0, 0), (160, 1)] {
        let pag = make(&format!(r#"<w:p><w:pPr><w:widowControl/>
            <w:spacing w:before="0" w:after="{after}" w:line="320" w:lineRule="exact"/></w:pPr>
            <w:r><w:t>First</w:t><w:br/><w:t>Second</w:t><w:br/><w:t>Third</w:t><w:br/><w:t>Last</w:t></w:r></w:p>"#));
        for word in ["Third", "Last"] {
            let page = pag.pages.iter().position(|pg| pg.ops.iter().any(|op|
                matches!(op, DrawCmd::TextSegment { seg, .. } if seg.text == word)));
            assert_eq!(page, Some(expected), "{word} after={after}");
        }
    }
    let mut positions = Vec::new();
    for after in [0, 360] {
        let pag = make(&format!(r#"<w:p><w:pPr><w:spacing w:after="0" w:line="800" w:lineRule="exact"/></w:pPr>
            <w:r><w:t>Filler</w:t></w:r></w:p>
            <w:p><w:pPr><w:bidi/><w:spacing w:after="{after}" w:line="360" w:lineRule="auto"/></w:pPr></w:p>
            <w:p><w:r><w:t>Next</w:t></w:r></w:p>"#));
        let op = pag.pages[1].ops.iter().find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text == "Next" => Some(*baseline_y),
            _ => None,
        });
        positions.push(op.unwrap());
    }
    assert!(positions[1] > positions[0] + 18.0, "{positions:?}");
}

#[test]
fn logical_list_indents_respect_suffix_nesting_and_compatibility() {
    for (mode, level, suffix, start, hanging, expected) in [
        (11, 1, "tab", 567, 432, 432),
        (14, 1, "tab", 567, 432, 432),
        (15, 1, "tab", 567, 432, 567),
        (11, 1, "space", 567, 432, 567),
        (11, 2, "space", 851, 504, 851),
        (11, 2, "tab", 851, 504, 851),
        (14, 3, "nothing", 1080, 540, 1080),
    ] {
        let ns = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        let settings = format!(r#"<w:settings xmlns:w="{ns}"><w:compat>
            <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="{mode}"/>
            </w:compat></w:settings>"#);
        let numbering = format!(r#"<w:numbering xmlns:w="{ns}">
            <w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="{level}">
              <w:numFmt w:val="decimal"/><w:suff w:val="{suffix}"/><w:lvlText w:val="%1."/>
              <w:pPr><w:tabs><w:tab w:val="num" w:pos="0"/></w:tabs></w:pPr>
            </w:lvl></w:abstractNum><w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>
            </w:numbering>"#);
        let xml = format!(r#"<w:document xmlns:w="{ns}"><w:body><w:p><w:pPr>
            <w:numPr><w:ilvl w:val="{level}"/><w:numId w:val="1"/></w:numPr>
            <w:ind w:hanging="{hanging}" w:start="{start}" w:end="180"/>
            </w:pPr><w:r><w:t>Nested clause</w:t></w:r></w:p></w:body></w:document>"#);
        let bytes = build_test_docx(&[
            ("word/document.xml", &xml),
            ("word/numbering.xml", &numbering),
            ("word/settings.xml", &settings),
        ]);
        let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).unwrap();
        let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else { panic!() };
        assert!(p.list_marker.is_some());
        assert_eq!(p.ind_left_pt, f64::from(expected) / 20.0, "{mode} {level} {suffix}");
        assert_eq!(p.ind_first_line_pt, -f64::from(hanging) / 20.0);
        assert_eq!(p.ind_right_pt, 9.0);
    }
}

#[test]
fn page_float_respects_caption_anchor_and_clearance_across_fragments() {
    let ns = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    let numbering = format!(r#"<w:numbering xmlns:w="{ns}">
        <w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0">
        <w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl></w:abstractNum>
        <w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num></w:numbering>"#);
    for (caption_height, count) in [(170, 1), (22, 4), (22, 6), (170, 6)] {
        let rows: String = (0..count).map(|i| format!(r#"<w:tr>
            <w:trPr><w:trHeight w:val="1200" w:hRule="exact"/></w:trPr>
            <w:tc><w:p><w:r><w:t>Cell{i}</w:t></w:r></w:p></w:tc></w:tr>"#)).collect();
        let line = caption_height * 20;
        let xml = format!(r#"<w:document xmlns:w="{ns}"><w:body>
          <w:p><w:pPr><w:spacing w:line="{line}" w:lineRule="exact"/></w:pPr><w:r><w:t>Caption</w:t></w:r></w:p>
          <w:tbl><w:tblPr>
            <w:tblpPr w:vertAnchor="page" w:horzAnchor="margin" w:tblpXSpec="center"
              w:leftFromText="180" w:rightFromText="180" w:bottomFromText="240" w:tblpY="3901"/>
            <w:tblW w:w="8000" w:type="dxa"/>
          </w:tblPr><w:tblGrid><w:gridCol w:w="8000"/></w:tblGrid>{rows}</w:tbl>
          <w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>
          <w:r><w:t>Clause</w:t></w:r></w:p>
          <w:sectPr><w:pgSz w:w="10000" w:h="8000"/>
            <w:pgMar w:top="1000" w:right="1000" w:bottom="1000" w:left="1000"/></w:sectPr>
          </w:body></w:document>"#);
        let bytes = build_test_docx(&[("word/document.xml", &xml), ("word/numbering.xml", &numbering)]);
        let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).unwrap();
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let pag = paginate_document(&ir, &mut pool, &mut mb);
        let position = |name: &str| {
            let mut hits = Vec::new();
            for (index, page) in pag.pages.iter().enumerate() {
                for op in &page.ops {
                    if let super::paginator::DrawCmd::TextSegment { baseline_y, seg, .. } = op
                        && seg.text == name
                    {
                        hits.push((index, *baseline_y));
                    }
                }
            }
            assert_eq!(hits.len(), 1, "{name} in {count} rows: {hits:?}");
            hits[0]
        };
        let first = position("Cell0");
        assert_eq!(first.0, 0);
        assert!(first.1 > 195.0_f64.max(50.0 + f64::from(caption_height)),
            "first cell overlaps caption or ignores anchor: {first:?}");
        let last = position(&format!("Cell{}", count - 1));
        assert!(last.1 < 350.0, "row clipped below page: {last:?}");
        assert_eq!(last.0 > 0, count > 1);
        let clause = position("Clause");
        assert!(clause.0 > last.0 || (clause.0 == last.0 && clause.1 >= last.1 + 71.5),
            "missing clearance after {count} rows: {last:?}, {clause:?}");
    }
}

#[test]
fn full_width_page_anchored_floating_table_pushes_following_list_below() {
    let numbering_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="1">
    <w:lvl w:ilvl="0">
      <w:start w:val="1"/>
      <w:numFmt w:val="decimal"/>
      <w:lvlText w:val="%1."/>
      <w:pPr><w:ind w:left="720" w:hanging="360"/></w:pPr>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>
</w:numbering>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Table caption at top</w:t></w:r></w:p>
    <w:tbl>
      <w:tblPr>
        <w:tblpPr w:vertAnchor="page" w:horzAnchor="margin" w:tblpXSpec="center" w:leftFromText="180" w:rightFromText="180" w:tblpY="3901"/>
        <w:tblW w:w="9026" w:type="dxa"/>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="4513"/><w:gridCol w:w="4513"/></w:tblGrid>
      <w:tr>
        <w:tc><w:p><w:r><w:t>FloatCellLeft</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:t>FloatCellRight</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:p>
      <w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>
      <w:r><w:t>FollowingClauseItem</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/numbering.xml", numbering_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paginated = paginate_document(&ir, &mut pool, &mut mb);
    let mut tbl_y = None;
    let mut clause_y = None;
    for op in &paginated.pages[0].ops {
        if let super::paginator::DrawCmd::TextSegment { baseline_y, seg, .. } = op {
            if seg.text.contains("FloatCellLeft") {
                tbl_y = Some(*baseline_y);
            } else if seg.text.contains("FollowingClauseItem") {
                clause_y = Some(*baseline_y);
            }
        }
    }
    let ty = tbl_y.expect("table cell y");
    let cy = clause_y.expect("following clause y");
    assert!(
        cy > ty + 10.0,
        "numbered paragraph after full-width page-anchored floating table must sit below table: tbl_y={ty:.2}, clause_y={cy:.2}"
    );
}

#[test]
fn zero_num_tab_marker_at_left_indent_does_not_jump_to_default_tab() {
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:defaultTabStop w:val="708"/>
</w:settings>"#;
    let numbering_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:abstractNum w:abstractNumId="2">
    <w:lvl w:ilvl="0">
      <w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/>
      <w:pPr><w:tabs><w:tab w:val="num" w:pos="0"/></w:tabs><w:ind w:start="720" w:hanging="360"/></w:pPr>
    </w:lvl>
    <w:lvl w:ilvl="1">
      <w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1.%2."/>
      <w:pPr><w:tabs><w:tab w:val="num" w:pos="0"/></w:tabs><w:ind w:start="1080" w:hanging="360"/></w:pPr>
    </w:lvl>
  </w:abstractNum>
  <w:num w:numId="2"><w:abstractNumId w:val="2"/></w:num>
</w:numbering>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr><w:numPr><w:ilvl w:val="1"/><w:numId w:val="2"/></w:numPr></w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman"/><w:b/><w:sz w:val="24"/></w:rPr><w:t>Heading</w:t></w:r>
    </w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/document.xml", doc_xml),
        ("word/numbering.xml", numbering_xml),
        ("word/settings.xml", settings_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let BlockIR::Paragraph(p0) = &ir.sections[0].blocks[0] else {
        panic!("expected p0");
    };
    let lines = super::linebreak::layout_paragraph_lines(p0, 451.3, &ir.settings, &mut pool, &mut mb, None);
    let texts: Vec<(f64, &str)> = lines[0]
        .items
        .iter()
        .filter_map(|(x, it)| match it {
            super::linebreak::PlacedInline::Text(seg) => Some((*x, seg.text.as_str())),
            _ => None,
        })
        .collect();
    assert!(texts.len() >= 2, "expected marker + heading, got {texts:?}");
    assert!(
        texts[1].0 < 56.0,
        "text after 1.1. with num tab @ 0 must stay near left indent 54pt (not jump to 70.8pt), got {:.2}",
        texts[1].0
    );
}

#[test]
fn simhei_falls_back_to_sc_sans_chain_before_serif_simsun() {
    let chain = super::font_pool::script_fallback_for_family("SimHei")
        .expect("SimHei fallback chain");
    let yahei_pos = chain.iter().position(|f| *f == "Microsoft YaHei");
    let simsun_pos = chain.iter().position(|f| *f == "SimSun");
    assert!(
        matches!((yahei_pos, simsun_pos), (Some(y), Some(s)) if y < s),
        "SimHei fallback chain must prefer Microsoft YaHei before SimSun, got {chain:?}"
    );
    if !["SimHei", "Microsoft YaHei", "Noto Sans SC", "Noto Sans CJK SC"]
        .iter()
        .any(|f| crate::metrics::has_exact_font(f))
    {
        return;
    }
    let mut pool = FontPool::new(&[]);
    let (_, actual, _) = pool
        .resolve_for_char("SimHei", Some("SimHei"), Some("zh-CN"), false, false, '中')
        .expect("resolved SimHei or fallback");
    let low = actual.to_ascii_lowercase();
    assert!(
        low.contains("simhei") || low.contains("yahei") || low.contains("noto sans"),
        "SimHei must resolve either directly or via SC sans-serif fallback (not serif SimSun), got {actual}"
    );
}

#[test]
fn table_level_tbl_pr_change_emits_row_change_bar() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr>
        <w:tblW w:w="5000" w:type="dxa"/>
        <w:tblPrChange w:id="1" w:author="Editor" w:date="2026-01-01T00:00:00Z">
          <w:tblPr><w:tblW w:w="4500" w:type="dxa"/></w:tblPr>
        </w:tblPrChange>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="5000"/></w:tblGrid>
      <w:tr><w:tc><w:p><w:r><w:t>Tracked table row</w:t></w:r></w:p></w:tc></w:tr>
    </w:tbl>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/></w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let opts = CompileOptions {
        revisions: crate::RevisionsMode::Markup,
        comments: crate::CommentsMode::Margin,
        ..CompileOptions::default()
    };
    let ir = extract_docx_bytes_to_ir(&bytes, &opts).expect("ir");
    let BlockIR::Table(tbl) = &ir.sections[0].blocks[0] else {
        panic!("expected table");
    };
    assert!(
        tbl.rows[0].has_change_bar,
        "table with <w:tblPrChange> must mark its rows with a revision change bar"
    );
}

#[test]
fn cell_keep_next_chain_moves_split_table_row_to_next_page() {
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:compat>
    <w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/>
  </w:compat>
</w:settings>"#;
    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal">
    <w:name w:val="Normal"/>
    <w:pPr><w:spacing w:before="0" w:after="0" w:line="240" w:lineRule="auto"/></w:pPr>
    <w:rPr><w:sz w:val="22"/></w:rPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Heading4">
    <w:name w:val="heading 4"/>
    <w:basedOn w:val="Normal"/>
    <w:pPr><w:keepNext/><w:spacing w:before="0" w:after="0" w:line="280" w:lineRule="exact"/></w:pPr>
    <w:rPr><w:b/><w:sz w:val="24"/></w:rPr>
  </w:style>
</w:styles>"#;
    // Page body height = 400pt - 72pt - 72pt = 256pt.
    // Row 0 takes 232pt leaving ~24pt (enough for 1 empty 14pt Heading4 paragraph, NOT enough for Heading4 + title).
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:tbl>
      <w:tblPr><w:tblW w:w="6000" w:type="dxa"/></w:tblPr>
      <w:tblGrid><w:gridCol w:w="6000"/></w:tblGrid>
      <w:tr>
        <w:trPr><w:trHeight w:val="4640" w:hRule="atLeast"/></w:trPr>
        <w:tc><w:p><w:r><w:t>FillerRow</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc>
          <w:p><w:pPr><w:pStyle w:val="Heading4"/></w:pPr></w:p>
          <w:p><w:pPr><w:pStyle w:val="Heading4"/></w:pPr><w:r><w:t>SectionTitle</w:t></w:r></w:p>
          <w:p><w:r><w:t>BodyDetailLine</w:t></w:r></w:p>
        </w:tc>
      </w:tr>
    </w:tbl>
    <w:sectPr>
      <w:pgSz w:w="10000" w:h="8000"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/settings.xml", settings_xml),
        ("word/styles.xml", styles_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paginated = paginate_document(&ir, &mut pool, &mut mb);
    assert!(
        paginated.pages.len() >= 2,
        "expected table to span 2 pages, got {}",
        paginated.pages.len()
    );
    let title_y = paginated.pages[1]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. } if seg.text.contains("SectionTitle") => {
                Some(*baseline_y)
            }
            _ => None,
        })
        .expect("SectionTitle must appear on page 2");
    // Because the leading empty 14pt Heading4 paragraph moved together with SectionTitle to page 2,
    // SectionTitle baseline must sit ~14pt below top margin (72pt + 14pt + ascent ~ 96pt, not ~82pt).
    assert!(
        title_y >= 92.0,
        "leading empty keepNext paragraph must stay bound to SectionTitle on page 2 (got baseline_y={title_y:.2})"
    );
}

#[test]
fn collect_valid_bar_xs_includes_gutter_and_mirrored_tracks() {
    let settings_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:mirrorMargins/>
</w:settings>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Body</w:t></w:r></w:p>
    <w:sectPr>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1080" w:bottom="1440" w:left="1440" w:gutter="360"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[
        ("word/settings.xml", settings_xml),
        ("word/document.xml", doc_xml),
    ]);
    let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).expect("ir");
    let xs = super::review_margin::collect_valid_bar_xs(&ir);
    // ml=72, gutter=18 => ml_gutter=90 => bar_x = 90 - 42 - 0.375 = 47.625.
    let expected_gutter_left = 90.0 - 42.0 - 0.375;
    // mr=54, gutter=18 => mr_gutter=72 => mirrored right track = 612 - 72 + 36 - 0.375 = 575.625.
    let expected_gutter_right = 612.0 - 72.0 + 36.0 - 0.375;
    assert!(
        xs.iter().any(|&x| (x - expected_gutter_left).abs() < 0.05),
        "expected gutter left bar track {expected_gutter_left:.3} in {xs:?}"
    );
    assert!(
        xs.iter().any(|&x| (x - expected_gutter_right).abs() < 0.05),
        "expected gutter mirrored right bar track {expected_gutter_right:.3} in {xs:?}"
    );
}

#[test]
fn sect_pr_change_and_ppr_rpr_change_handled_in_markup_and_reject() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:pPr>
        <w:rPr>
          <w:b/>
          <w:rPrChange w:id="1" w:author="Reviewer" w:date="2026-01-01T00:00:00Z">
            <w:rPr/>
          </w:rPrChange>
        </w:rPr>
      </w:pPr>
      <w:r><w:t>Tracked paragraph mark</w:t></w:r>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="2160"/>
      <w:sectPrChange w:id="2" w:author="Reviewer" w:date="2026-01-01T00:00:00Z">
        <w:sectPr>
          <w:pgSz w:w="12240" w:h="15840"/>
          <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="720"/>
        </w:sectPr>
      </w:sectPrChange>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);

    let markup_ir = extract_docx_bytes_to_ir(
        &bytes,
        &CompileOptions {
            revisions: crate::RevisionsMode::Markup,
            ..CompileOptions::default()
        },
    )
    .expect("markup ir");
    assert!(
        (markup_ir.sections[0].margins.left_pt - 108.0).abs() < 0.1,
        "Markup must keep current body sectPr margin (108pt), got {}",
        markup_ir.sections[0].margins.left_pt
    );

    let reject_ir = extract_docx_bytes_to_ir(
        &bytes,
        &CompileOptions {
            revisions: crate::RevisionsMode::Reject,
            ..CompileOptions::default()
        },
    )
    .expect("reject ir");
    assert!(
        (reject_ir.sections[0].margins.left_pt - 36.0).abs() < 0.1,
        "Reject must restore previous body sectPrChange margin (36pt), got {}",
        reject_ir.sections[0].margins.left_pt
    );

    // Ensure Markup strips nested <w:rPrChange> inside <w:pPr><w:rPr> and <w:sectPrChange>.
    let mut parts = std::collections::HashMap::from([(
        "word/document.xml".to_owned(),
        doc_xml.as_bytes().to_vec(),
    )]);
    crate::revisions::prepare_parts(&mut parts, crate::RevisionsMode::Markup, crate::CommentsMode::Hide);
    let out_xml = String::from_utf8(parts["word/document.xml"].clone()).unwrap();
    assert!(!out_xml.contains("sectPrChange"), "Markup must strip sectPrChange: {out_xml}");
    assert!(!out_xml.contains("rPrChange"), "Markup must strip pPr/rPr/rPrChange: {out_xml}");
}

#[test]
fn move_to_no_break_hyphen_merges_continuous_double_underline_fill_rects() {
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p>
      <w:moveTo w:id="1" w:author="Editor" w:date="2026-01-01T00:00:00Z">
        <w:r>
          <w:rPr><w:rFonts w:ascii="Calibri" w:hAnsi="Calibri"/><w:sz w:val="22"/></w:rPr>
          <w:t>cross</w:t><w:noBreakHyphen/><w:t>section</w:t><w:noBreakHyphen/><w:t>clause</w:t>
        </w:r>
      </w:moveTo>
    </w:p>
    <w:sectPr>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx(&[("word/document.xml", doc_xml)]);
    let opts = CompileOptions {
        revisions: crate::RevisionsMode::Markup,
        comments: crate::CommentsMode::Margin,
        ..CompileOptions::default()
    };
    let ir = extract_docx_bytes_to_ir(&bytes, &opts).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paginated = paginate_document(&ir, &mut pool, &mut mb);

    let du_rects: Vec<(f64, f64, f64, f64)> = paginated.pages[0]
        .ops
        .iter()
        .filter_map(|op| match op {
            DrawCmd::FillRect { x, y, w, h, color }
                if *color != RgbColor::BLACK && *w > 20.0 && *h > 0.1 && *h < 1.5 =>
            {
                Some((*x, *y, *w, *h))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        du_rects.len(),
        2,
        "double underline across noBreakHyphen must merge into exactly 2 continuous FillRects, got {du_rects:?}"
    );
}

#[test]
fn footnote_and_header_revisions_emit_expected_change_bars() {
    let root_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;
    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rIdHdr" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
  <Relationship Id="rIdFn" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes" Target="footnotes.xml"/>
</Relationships>"#;
    let header_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:tbl>
    <w:tblPr><w:tblW w:w="5000" w:type="dxa"/></w:tblPr>
    <w:tblGrid><w:gridCol w:w="5000"/></w:tblGrid>
    <w:tr>
      <w:tc><w:p><w:ins w:id="1" w:author="Editor"><w:r><w:t>HeaderTableEdit</w:t></w:r></w:ins></w:p></w:tc>
    </w:tr>
  </w:tbl>
  <w:p><w:r><w:t>UnchangedHeaderMiddle</w:t></w:r></w:p>
  <w:p>
    <w:ins w:id="2" w:author="Editor"><w:r><w:t>FirstHeaderLineEdited</w:t></w:r></w:ins>
    <w:r><w:br/><w:t>SecondHeaderLineUnchanged</w:t></w:r>
  </w:p>
</w:hdr>"#;
    let footnotes_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:footnote w:type="separator" w:id="-1"><w:p><w:r><w:separator/></w:r></w:p></w:footnote>
  <w:footnote w:id="1">
    <w:p>
      <w:r><w:footnoteRef/></w:r>
      <w:ins w:id="3" w:author="Editor"><w:r><w:t>TrackedFootnoteText</w:t></w:r></w:ins>
    </w:p>
  </w:footnote>
</w:footnotes>"#;
    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:p>
      <w:r><w:t>Unchanged body paragraph</w:t></w:r>
      <w:r><w:footnoteReference w:id="1"/></w:r>
    </w:p>
    <w:sectPr>
      <w:headerReference w:type="default" r:id="rIdHdr"/>
      <w:pgSz w:w="12240" w:h="15840"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720"/>
    </w:sectPr>
  </w:body>
</w:document>"#;
    let bytes = build_test_docx_raw(&[
        ("_rels/.rels", root_rels.as_bytes()),
        ("word/_rels/document.xml.rels", doc_rels.as_bytes()),
        ("word/header1.xml", header_xml.as_bytes()),
        ("word/footnotes.xml", footnotes_xml.as_bytes()),
        ("word/document.xml", doc_xml.as_bytes()),
    ]);
    let opts = CompileOptions {
        revisions: crate::RevisionsMode::Markup,
        comments: crate::CommentsMode::Margin,
        ..CompileOptions::default()
    };
    let ir = extract_docx_bytes_to_ir(&bytes, &opts).expect("ir");
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paginated = paginate_document(&ir, &mut pool, &mut mb);
    let bars: Vec<(f64, f64, f64)> = paginated.pages[0]
        .ops
        .iter()
        .filter_map(|op| match op {
            DrawCmd::FillRect { x, y, w, h, color }
                if *color == RgbColor::BLACK && (*w - 0.75).abs() < 0.01 && *h > 2.0 =>
            {
                Some((*x, *y, *y + *h))
            }
            _ => None,
        })
        .collect();
    // Header table bar + header first-line bar (in top margin, y < 140), plus footnote bar (near bottom, y > 650).
    let header_bars: Vec<_> = bars.iter().filter(|b| b.1 < 140.0).collect();
    let footnote_bars: Vec<_> = bars.iter().filter(|b| b.1 > 650.0).collect();
    assert_eq!(
        header_bars.len(),
        2,
        "header table revision + first line of multi-line header paragraph separated by unchanged line must emit 2 bars, got {header_bars:?}"
    );
    let second_line_y = paginated.pages[0]
        .ops
        .iter()
        .find_map(|op| match op {
            DrawCmd::TextSegment { baseline_y, seg, .. }
                if seg.text.contains("SecondHeaderLineUnchanged") =>
            {
                Some(*baseline_y)
            }
            _ => None,
        })
        .expect("SecondHeaderLineUnchanged baseline");
    assert!(
        header_bars.iter().all(|b| b.2 < second_line_y - 2.0),
        "unchanged 2nd line of multi-line header paragraph (y={second_line_y:.2}) must not be covered by change bar: {header_bars:?}"
    );
    assert!(
        !footnote_bars.is_empty(),
        "tracked revision inside footnotes.xml must emit a change bar at footnote y, all bars={bars:?}"
    );
}

fn revised_list_package(body: &str, running: &str) -> Vec<u8> {
    let ns = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
    let rel = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    let xml = format!(
        r#"<w:document xmlns:w="{ns}" xmlns:r="{rel}"><w:body>{body}
          <w:sectPr><w:headerReference w:type="default" r:id="h"/>
            <w:footerReference w:type="default" r:id="f"/>
            <w:sectPrChange><w:sectPr><w:headerReference w:type="default" r:id="old"/></w:sectPr></w:sectPrChange>
          </w:sectPr></w:body></w:document>"#
    );
    let relationships = format!(
        r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
        <Relationship Id="h" Type="{rel}/header" Target="header1.xml"/>
        <Relationship Id="f" Type="{rel}/footer" Target="footer1.xml"/></Relationships>"#
    );
    let header = format!(r#"<w:hdr xmlns:w="{ns}">{running}</w:hdr>"#);
    let footer = format!(r#"<w:ftr xmlns:w="{ns}">{running}</w:ftr>"#);
    let notes = format!(
        r#"<w:footnotes xmlns:w="{ns}"><w:footnote w:id="1">{running}</w:footnote></w:footnotes>"#
    );
    let numbering = format!(
        r#"<w:numbering xmlns:w="{ns}"><w:abstractNum w:abstractNumId="3">
          <w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/><w:lvlText w:val="%1."/></w:lvl>
        </w:abstractNum><w:num w:numId="8"><w:abstractNumId w:val="3"/>
          <w:lvlOverride w:ilvl="0"><w:startOverride w:val="7"/></w:lvlOverride></w:num></w:numbering>"#
    );
    build_test_docx(&[
        ("word/document.xml", &xml),
        ("word/_rels/document.xml.rels", &relationships),
        ("word/numbering.xml", &numbering),
        ("word/header1.xml", &header),
        ("word/footer1.xml", &footer),
        ("word/footnotes.xml", &notes),
    ])
}

fn numbered_mark(edit: &str) -> String {
    format!(
        r#"<w:p><w:pPr><w:numPr><w:ilvl w:val="0"/><w:numId w:val="8"/></w:numPr>
        <w:rPr>{edit}</w:rPr></w:pPr><w:r><w:t>x</w:t></w:r></w:p>"#
    )
}

fn markup_labels(blocks: &[BlockIR]) -> Vec<&str> {
    blocks.iter().filter_map(|block| match block {
        BlockIR::Paragraph(p) => p.list_marker.as_ref().map(|m| m.text.as_str()),
        _ => None,
    }).collect()
}

#[test]
fn revised_story_keeps_original_and_current_list_sequences() {
    let body = ["", "<w:del/>", "<w:ins/>", "<w:ins/>", "", "<w:del/>", ""]
        .map(numbered_mark).join("");
    let opts = CompileOptions { revisions: crate::RevisionsMode::Markup, ..Default::default() };
    let bytes = revised_list_package(&body, "");
    let ir = extract_docx_bytes_to_ir(&bytes, &opts).unwrap();
    let blocks = &ir.sections[0].blocks;
    assert_eq!(markup_labels(blocks), ["7.", "8.", "8.", "9.", "10.", "10.", "11."]);
    assert_eq!(blocks.len(), 7);
}

#[test]
fn revised_story_separates_running_lists_and_table_row_history() {
    let plain = numbered_mark("");
    let row = |tag: &str| format!(
        r#"<w:tr><w:trPr><w:{tag}/></w:trPr><w:tc>{plain}</w:tc></w:tr>"#
    );
    let table = format!(
        r#"<w:tbl><w:tblGrid><w:gridCol w:w="4000"/></w:tblGrid>{}{}</w:tbl>"#,
        row("del"), row("ins")
    );
    let body = format!(
        r#"{plain}{table}{plain}<w:p><w:r><w:footnoteReference w:id="1"/></w:r></w:p>"#
    );
    let running = format!("{}{}{}", numbered_mark("<w:del/>"), numbered_mark("<w:ins/>"), plain);
    let opts = CompileOptions { revisions: crate::RevisionsMode::Markup, ..Default::default() };
    let bytes = revised_list_package(&body, &running);
    let ir = extract_docx_bytes_to_ir(&bytes, &opts).unwrap();
    let sec = &ir.sections[0];
    for story in [&sec.headers_footers.default_header, &sec.headers_footers.default_footer] {
        assert_eq!(markup_labels(&story.as_ref().unwrap().blocks), ["7.", "7.", "8."]);
    }
    assert_eq!(markup_labels(&sec.blocks), ["7.", "9."]);
    assert_eq!(markup_labels(&ir.footnotes[&1]), ["7.", "7.", "8."]);
    let BlockIR::Table(tbl) = &sec.blocks[1] else { panic!("table") };
    for row in &tbl.rows {
        assert_eq!(markup_labels(&row.cells[0].blocks), ["8."]);
    }
}

#[test]
fn revised_story_retains_prior_field_result_without_consuming_live_value() {
    let opts = CompileOptions {
        revisions: crate::RevisionsMode::Markup,
        comments: crate::CommentsMode::Margin,
        ..Default::default()
    };
    let old = r#"<w:del><w:r><w:delText>27</w:delText></w:r></w:del>"#;
    let live = r#"<w:ins><w:r><w:t>3</w:t></w:r></w:ins>"#;
    for simple in [false, true] {
        let field = if simple {
            format!(r#"<w:fldSimple w:instr="PAGE">{old}{live}</w:fldSimple>"#)
        } else {
            format!(r#"<w:r><w:fldChar w:fldCharType="begin"/><w:instrText>PAGE</w:instrText>
              <w:fldChar w:fldCharType="separate"/></w:r>{old}{live}
              <w:r><w:fldChar w:fldCharType="end"/></w:r>"#)
        };
        let bytes = revised_list_package("<w:p/>", &format!("<w:p>{field}</w:p>"));
        let ir = extract_docx_bytes_to_ir(&bytes, &opts).unwrap();
        let story = ir.sections[0].headers_footers.default_header.as_ref().unwrap();
        let BlockIR::Paragraph(p) = &story.blocks[0] else { panic!("paragraph") };
        assert_eq!(p.inlines.len(), 2);
        assert!(matches!(&p.inlines[0], InlineIR::Text(t) if t.text == "27" && t.style.strike));
        assert!(matches!(&p.inlines[1], InlineIR::Field { fallback_text, style, .. }
            if fallback_text == "3" && style.underline));
    }
}

#[test]
fn story_fit_sparse_deleted_column_uses_matching_prior_grid() {
    let body = r#"<w:tbl>
      <w:tblGrid><w:gridCol w:w="2400"/><w:gridCol w:w="1600"/>
        <w:tblGridChange w:id="1"><w:tblGrid>
          <w:gridCol w:w="2400"/><w:gridCol w:w="1200"/><w:gridCol w:w="1600"/>
        </w:tblGrid></w:tblGridChange>
      </w:tblGrid>
      <w:tr><w:trPr><w:gridAfter w:val="1"/><w:wAfter w:type="dxa" w:w="1600"/></w:trPr>
        <w:tc><w:p/></w:tc>
        <w:tc><w:tcPr><w:cellDel w:id="2"/></w:tcPr><w:p/></w:tc>
      </w:tr>
    </w:tbl>"#;
    let opts = CompileOptions {
        revisions: crate::revisions::RevisionsMode::Markup,
        ..CompileOptions::default()
    };
    for (markup, expected, skipped) in [
        (body.to_owned(), vec![120.0, 60.0, 80.0], 1),
        (body.replace(r#"<w:cellDel w:id="2"/>"#, ""), vec![120.0, 80.0], 0),
    ] {
        let ir = extract_docx_bytes_to_ir(&minimal_docx(&markup), &opts).unwrap();
        let BlockIR::Table(tbl) = &ir.sections[0].blocks[0] else { panic!() };
        assert_eq!(tbl.grid_cols_pt, expected);
        assert_eq!(tbl.rows[0].grid_after, skipped);
    }
}

#[test]
fn story_fit_decimal_tab_uses_shaped_prefix_in_each_run() {
    let doc = minimal_docx(r#"<w:p>
      <w:pPr><w:tabs><w:tab w:val="decimal" w:pos="3200"/></w:tabs></w:pPr>
      <w:r><w:tab/><w:t>12</w:t></w:r>
      <w:r><w:rPr><w:sz w:val="32"/></w:rPr><w:t>34.56</w:t></w:r>
    </w:p>"#);
    let ir = extract_docx_bytes_to_ir(&doc, &CompileOptions::default()).unwrap();
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else { panic!() };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let lines = super::linebreak::layout_paragraph_lines(p, 320.0, &ir.settings, &mut pool, &mut mb, None);
    let dot_x = lines[0].items.iter().find_map(|(x, item)| {
        let super::linebreak::PlacedInline::Text(seg) = item else { return None };
        let mut pen = *x;
        for glyph in &seg.glyphs {
            if seg.text.get(glyph.text_range.clone()) == Some(".") {
                return Some(pen);
            }
            pen += glyph.x_advance_em * seg.render_size_pt;
        }
        None
    }).unwrap();
    assert!((dot_x - 160.0).abs() < 0.01, "separator at {dot_x}");
}

#[test]
fn story_fit_rtl_decimal_tab_measures_from_right_edge() {
    let doc = minimal_docx(r#"<w:p><w:pPr><w:bidi/><w:tabs>
      <w:tab w:val="decimal" w:pos="2400"/>
      </w:tabs></w:pPr><w:r><w:tab/><w:t>45,67</w:t></w:r></w:p>"#);
    let ir = extract_docx_bytes_to_ir(&doc, &CompileOptions::default()).unwrap();
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else { panic!() };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let lines = super::linebreak::layout_paragraph_lines(p, 360.0, &ir.settings, &mut pool, &mut mb, None);
    let comma_x = lines[0].items.iter().find_map(|(x, item)| {
        let super::linebreak::PlacedInline::Text(seg) = item else { return None };
        let mut pen = *x;
        for glyph in &seg.glyphs {
            if seg.text.get(glyph.text_range.clone()) == Some(",") {
                return Some(pen);
            }
            pen += glyph.x_advance_em * seg.render_size_pt;
        }
        None
    }).unwrap();
    assert!((comma_x - 240.0).abs() < 0.01, "separator at {comma_x}");
}

#[test]
fn story_fit_rtl_tab_preserves_leader_and_run_decoration() {
    let doc = minimal_docx(r#"<w:p><w:pPr><w:bidi/><w:tabs>
      <w:tab w:val="left" w:leader="dot" w:pos="2000"/>
      <w:tab w:val="left" w:pos="4000"/>
      </w:tabs></w:pPr><w:r><w:tab/></w:r>
      <w:r><w:rPr><w:strike/></w:rPr><w:tab/></w:r><w:r><w:t>Z</w:t></w:r></w:p>"#);
    let ir = extract_docx_bytes_to_ir(&doc, &CompileOptions::default()).unwrap();
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else { panic!() };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let lines = super::linebreak::layout_paragraph_lines(p, 360.0, &ir.settings, &mut pool, &mut mb, None);
    let text: Vec<_> = lines[0].items.iter().filter_map(|(x, item)| match item {
        super::linebreak::PlacedInline::Text(seg) => Some((*x, seg)),
        _ => None,
    }).collect();
    assert!(text.iter().any(|(x, seg)| seg.leader_pitch_pt.is_some()
        && seg.text == "." && *x == 260.0 && seg.width_pt == 100.0));
    let paged = paginate_document(&ir, &mut pool, &mut mb);
    assert!(paged.pages[0].ops.iter().any(|op| match op {
        DrawCmd::TextSegment { x, seg, .. } if seg.text.contains("...") => {
            let pitch = seg.width_pt / seg.glyphs.len() as f64;
            let index = x / pitch;
            (index - index.round()).abs() < 1e-6 && seg.width_pt <= 100.0
        }
        _ => false,
    }));
    assert!(text.iter().any(|(x, seg)| seg.style.strike && seg.text.is_empty()
        && (*x - 160.0).abs() < 0.01 && (seg.width_pt - 100.0).abs() < 0.01));
}

#[test]
fn story_fit_table_leaders_share_the_page_grid_after_translation() {
    let line = r#"<w:p><w:pPr><w:bidi/><w:tabs>
        <w:tab w:val="left" w:leader="dot" w:pos="1800"/>
        </w:tabs></w:pPr><w:r><w:tab/><w:t>X</w:t></w:r></w:p>"#;
    let doc = minimal_docx(&format!(r#"{line}
        <w:tbl><w:tblPr><w:tblW w:w="5257" w:type="dxa"/>
        <w:tblInd w:w="317" w:type="dxa"/><w:tblLayout w:type="fixed"/></w:tblPr>
        <w:tblGrid><w:gridCol w:w="5257"/></w:tblGrid>
        <w:tr><w:tc><w:tcPr><w:tcW w:w="5257" w:type="dxa"/></w:tcPr>
        {line}</w:tc></w:tr></w:tbl>"#));
    let ir = extract_docx_bytes_to_ir(&doc, &CompileOptions::default()).unwrap();
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    let paged = paginate_document(&ir, &mut pool, &mut mb);
    let mut starts = Vec::new();
    for op in &paged.pages[0].ops {
        if let DrawCmd::TextSegment { x, seg, .. } = op
            && seg.text.contains("...")
        {
            assert!(seg.leader_pitch_pt.is_none());
            let pitch = seg.width_pt / seg.glyphs.len() as f64;
            assert!((x / pitch - (x / pitch).round()).abs() < 1e-6);
            assert!(seg.width_pt <= 90.0 && seg.width_pt > 90.0 - 2.0 * pitch,
                "x={x} width={} pitch={pitch}", seg.width_pt);
            starts.push(*x);
        }
    }
    assert_eq!(starts.len(), 2);
    assert!((starts[0] - starts[1]).abs() > 10.0);
}

#[test]
fn story_fit_anchor_uses_inside_margin_of_each_header() {
    let doc = r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
        xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
        <w:body><w:p><w:r><w:t>A</w:t><w:br w:type="page"/><w:t>B</w:t></w:r></w:p>
        <w:sectPr><w:headerReference w:type="default" r:id="h"/>
        <w:pgSz w:w="12240" w:h="15840"/>
        <w:pgMar w:left="1800" w:right="1000" w:top="1440" w:bottom="1440" w:header="720"/>
        </w:sectPr></w:body></w:document>"#;
    let hdr = r#"<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
        xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"
        xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
        xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
        <w:p><w:r><w:drawing><wp:anchor>
          <wp:positionH relativeFrom="insideMargin"><wp:align>center</wp:align></wp:positionH>
          <wp:positionV relativeFrom="page"><wp:posOffset>127000</wp:posOffset></wp:positionV>
          <wp:extent cx="254000" cy="254000"/><wp:wrapNone/>
          <a:graphic><a:graphicData><a:blip r:embed="pic"/></a:graphicData></a:graphic>
        </wp:anchor></w:drawing></w:r></w:p></w:hdr>"#;
    let rels = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
        <Relationship Id="h" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
        </Relationships>"#;
    let links = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
        <Relationship Id="pic" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" Target="media/mark"/>
        </Relationships>"#;
    let settings = r#"<w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
        <w:mirrorMargins/></w:settings>"#;
    let positioned = |xml: &str| {
        let bytes = build_test_docx_bytes(&[
            ("word/document.xml", doc.as_bytes()),
            ("word/settings.xml", settings.as_bytes()),
            ("word/_rels/document.xml.rels", rels.as_bytes()),
            ("word/header1.xml", xml.as_bytes()),
            ("word/_rels/header1.xml.rels", links.as_bytes()),
            ("word/media/mark", TINY_1X1_PNG),
        ]);
        let ir = extract_docx_bytes_to_ir(&bytes, &CompileOptions::default()).unwrap();
        let mut pool = FontPool::new(&ir.embedded_fonts);
        let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
        let paged = paginate_document(&ir, &mut pool, &mut mb);
        assert_eq!(paged.pages.len(), 2);
        paged.pages.iter().map(|pg| {
            pg.ops.iter().find_map(|op| match op {
                DrawCmd::Image { x, w, h, .. } => Some((*x, *w, *h)),
                _ => None,
            }).unwrap()
        }).collect::<Vec<_>>()
    };
    assert_eq!(positioned(hdr), [(35.0, 20.0, 20.0), (557.0, 20.0, 20.0)]);
    let sized = hdr.replace("</wp:anchor>", r#"
        <wp14:sizeRelH xmlns:wp14="http://schemas.microsoft.com/office/word/2010/wordprocessingDrawing"
          relativeFrom="insideMargin"><wp14:pctWidth>50000</wp14:pctWidth></wp14:sizeRelH>
        <wp14:sizeRelV xmlns:wp14="http://schemas.microsoft.com/office/word/2010/wordprocessingDrawing"
          relativeFrom="page"><wp14:pctHeight>0</wp14:pctHeight></wp14:sizeRelV>
        </wp:anchor>"#);
    assert_eq!(positioned(&sized), [(22.5, 45.0, 20.0), (544.5, 45.0, 20.0)]);
}

#[test]
fn story_fit_header_keeps_first_chain_on_same_page() {
    let opening = table_note_line("Intro").replace("<w:pPr>", "<w:pPr><w:keepNext/>");
    let rows = format!(
        r#"<w:tr><w:trPr><w:tblHeader/></w:trPr><w:tc>{}</w:tc><w:tc>{}</w:tc></w:tr>
           <w:tr><w:tc>{opening}{opening}{}</w:tc><w:tc>{}</w:tc></w:tr>"#,
        table_note_line("Heading"),
        table_note_line("Key"),
        table_note_line("Detail").repeat(2),
        table_note_line("Value"),
    );
    let short = table_note_pages(12, &rows, 15);
    assert_eq!(short.len(), 2);
    assert!(!short[0].contains("Heading"));
    assert_eq!(short[1].matches("Intro").count(), 2);
    // When there is room for the chain, the following paragraph can move.
    let roomy = table_note_pages(11, &rows, 15);
    assert!(roomy[0].contains("Heading"));
    assert_eq!(roomy[0].matches("Intro").count(), 2);
    assert_eq!(roomy[0].matches("Detail").count(), 1);
}

#[test]
fn story_fit_tab_respects_wrap_edge_but_can_pass_right_indent() {
    let doc = minimal_docx(r#"<w:p>
      <w:pPr><w:ind w:right="800"/><w:tabs>
        <w:tab w:val="right" w:pos="7000" w:leader="dot"/>
      </w:tabs></w:pPr>
      <w:r><w:t>A</w:t><w:tab/><w:t>7</w:t></w:r>
    </w:p>"#);
    let ir = extract_docx_bytes_to_ir(&doc, &CompileOptions::default()).unwrap();
    let BlockIR::Paragraph(p) = &ir.sections[0].blocks[0] else { panic!() };
    let mut pool = FontPool::new(&ir.embedded_fonts);
    let mut mb = MathFallbackBank::new_native(ir.settings.compatibility_mode);
    for (origin, edge) in [(0.0, 220.0), (180.0, 350.0)] {
        let obstacle = super::linebreak::FloatExclusion {
            x_left_pt: 292.0,
            x_right_pt: 432.0,
            y_top_pt: 0.0,
            y_bottom_pt: 120.0,
            wrap_mode: WrapMode::Square(WrapSide::BothSides),
        };
        let lines = super::linebreak::layout_paragraph_lines_with_floats(
            p, 72.0, 360.0, origin, 720.0, &[obstacle], &ir.settings, &mut pool, &mut mb, None,
        );
        assert_eq!(lines.len(), 1);
        let right = lines[0].items.iter().find_map(|(x, item)| match item {
            super::linebreak::PlacedInline::Text(seg) if seg.text == "7" => Some(*x + seg.width_pt),
            _ => None,
        }).unwrap();
        assert!((right - edge).abs() < 0.01, "end at {right}, expected {edge}");
    }
}

#[test]
fn font_availability_guard_rejects_text_without_fonts_and_bundled_fonts_cover_core_families() {
    assert!(super::validate_font_availability(true, 0, false).is_err());
    assert!(super::validate_font_availability(false, 0, false).is_ok());
    assert!(super::validate_font_availability(true, 1, false).is_ok());
    assert!(super::validate_font_availability(true, 0, true).is_ok());

    let text_doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p><w:r><w:t>Hello</w:t></w:r></w:p>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1134" w:right="1134" w:bottom="1134" w:left="1134"/></w:sectPr>
  </w:body>
</w:document>"#;
    let empty_doc = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:body>
    <w:p/>
    <w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1134" w:right="1134" w:bottom="1134" w:left="1134"/></w:sectPr>
  </w:body>
</w:document>"#;
    let ir_text = extract_docx_bytes_to_ir(
        &build_test_docx(&[("word/document.xml", text_doc)]),
        &CompileOptions::default(),
    )
    .expect("ir_text");
    let ir_empty = extract_docx_bytes_to_ir(
        &build_test_docx(&[("word/document.xml", empty_doc)]),
        &CompileOptions::default(),
    )
    .expect("ir_empty");
    assert!(super::ir_has_visible_text(&ir_text));
    assert!(!super::ir_has_visible_text(&ir_empty));

    #[cfg(feature = "bundled-fonts")]
    {
        let pairs = crate::bundled_fonts::bundled_font_pairs();
        assert_eq!(pairs.len(), 21, "bundled open-source fallback set must include 21 faces");
        assert!(
            pairs.iter().all(|(_, b)| !b.is_empty()),
            "all bundled font buffers must be non-empty"
        );
    }
}
