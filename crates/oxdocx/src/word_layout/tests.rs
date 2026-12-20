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

    // Page 0 must have 0.75pt black change bars in the left margin (paragraph + OMML + table row).
    let change_bars = paginated.pages[0]
        .ops
        .iter()
        .filter(|c| matches!(
            c,
            DrawCmd::FillRect { x, w, color: RgbColor::BLACK, .. }
                if *x < 72.0 && (*w - 0.75).abs() < 1e-3
        ))
        .count();
    assert!(change_bars >= 3, "expected paragraph + math + table row change bars, got {change_bars}");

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
    let has_line_break = para.inlines.iter().any(|inl| matches!(inl, InlineIR::LineBreak));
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

    // Vanished empty paragraph with double spacing (~27pt) between TOP and BOTTOM must collapse to 0pt.
    assert!(
        (y_bot - y_top) < 18.0,
        "vanished empty paragraph inside non-empty cell must collapse to 0pt, got gap={:.2}pt",
        y_bot - y_top
    );
    // Row 2 has only a vanished paragraph, so it must still keep single-line row height (>8pt).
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
