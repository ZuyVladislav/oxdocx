use super::*;
use crate::{CompileOptions, DirectCoreEngine, EnvOptions, compile_docx_bytes_to_typst};

const NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const BIDI_STYLE: &str =
    r#"<w:style w:type="paragraph" w:styleId="Rtl"><w:pPr><w:bidi/></w:pPr></w:style>"#;
const SOURCE: &str = r#"<w:r><w:t>Sample</w:t></w:r>"#;

fn make_docx(body: &str, styles: &str, numbering: &str) -> Vec<u8> {
    use std::io::Write;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let entries = [
        (
            "word/document.xml",
            format!(r#"<w:document xmlns:w="{NS}"><w:body>{body}</w:body></w:document>"#),
        ),
        (
            "word/styles.xml",
            format!(r#"<w:styles xmlns:w="{NS}">{styles}</w:styles>"#),
        ),
        (
            "word/numbering.xml",
            format!(r#"<w:numbering xmlns:w="{NS}">{numbering}</w:numbering>"#),
        ),
    ];
    for (name, xml) in entries {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(xml.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn typst(body: &str, styles: &str) -> String {
    compile_docx_bytes_to_typst(&make_docx(body, styles, ""))
        .unwrap()
        .typst_source
}

fn assert_pdf(body: &str, styles: &str) {
    let engine = DirectCoreEngine::new(EnvOptions::default());
    let output = engine
        .compile_docx_bytes_to_pdf(&make_docx(body, styles, ""), &CompileOptions::default())
        .unwrap();
    assert_eq!(output.pages, 1);
    assert!(output.pdf.starts_with(b"%PDF-"));
}

#[test]
fn font_shaped_arabic_letters_are_unchanged() {
    let text = "العَرَبِيَّة";
    assert!(matches!(mark_rtl_neutrals(text), Cow::Borrowed(_)));
}

#[test]
fn rtl_face_overrides_the_east_asian_slot() {
    let style = r#"<w:style w:type="paragraph" w:styleId="Mixed">
      <w:rPr><w:rFonts w:ascii="Arial" w:cs="Simplified Arabic" w:eastAsia="MS Gothic"/>
      <w:lang w:eastAsia="ja-JP"/><w:szCs w:val="28"/><w:bCs/><w:iCs/></w:rPr>
      </w:style>"#;
    let body = r#"<w:p><w:pPr><w:pStyle w:val="Mixed"/></w:pPr>
      <w:r><w:rPr><w:rtl/></w:rPr><w:t>ABC&#x65E5;&#x0633;</w:t></w:r></w:p>"#;
    let output = typst(body, style);
    assert!(output.contains("Simplified Arabic"), "{output}");
    assert!(
        output.contains("size: 14.00pt, weight: \"bold\", style: \"italic\", \"ABC\u{65e5}\u{0633}\""),
        "{output}"
    );
}

#[test]
fn preserves_phrases_and_identifiers_in_mixed_rtl_text() {
    assert!(matches!(mark_rtl_neutrals("first second"), Cow::Borrowed(_)));
    assert!(matches!(mark_rtl_neutrals("تسليم الشحنات"), Cow::Borrowed(_)));
    assert_eq!(
        mark_rtl_neutrals("شحنة (Gate B ID-727)!"),
        "شحنة\u{200f} (\u{200f}Gate B ID-727\u{200f})!\u{200f}"
    );
}

#[test]
fn rtl_marks_keep_neutral_clusters_intact() {
    assert_eq!(
        mark_rtl_neutrals("\u{0642} (\u{0651}left"),
        "\u{0642}\u{200f} (\u{0651}\u{200f}left",
    );
    assert_eq!(
        mark_rtl_neutrals("\u{0642} \u{200c}20"),
        "\u{0642}\u{200f} \u{200c}\u{200f}20",
    );
}

#[test]
fn rtl_neutrals_reuse_existing_direction_marks() {
    let expected = "Gate\u{200f} (\u{200f}12\u{200f}) \u{200f}Bay";
    for text in [
        "Gate\u{200f} (12) \u{200f}Bay",
        "Gate (\u{200f}12\u{200f}) Bay",
    ] {
        assert_eq!(mark_rtl_neutrals(text), expected);
    }
    assert!(matches!(mark_rtl_neutrals(expected), Cow::Borrowed(_)));
}

#[test]
fn keep_date_and_numeric_separators() {
    let text = "2026-11-29 ٢٠٢٦/١١/٢٩ 12,430.00";
    assert_eq!(
        mark_rtl_neutrals(text),
        "2026-11-29\u{200f} \u{200f}٢٠٢٦/١١/٢٩\u{200f} \u{200f}12,430.00"
    );
}

#[test]
fn rtl_legacy_kerning_preserves_visual_order_and_pdf_clusters() {
    use typst::layout::{Frame, FrameItem};

    fn find_clusters(frame: &Frame, needle: &str) -> Option<Vec<String>> {
        frame.items().find_map(|(_, item)| match item {
            FrameItem::Group(group) => find_clusters(&group.frame, needle),
            FrameItem::Text(text) if text.text == needle => Some(
                text.glyphs
                    .iter()
                    .map(|glyph| {
                        text.text[usize::from(glyph.range.start)..usize::from(glyph.range.end)]
                            .to_string()
                    })
                    .collect(),
            ),
            _ => None,
        })
    }

    let body = r#"<w:p><w:pPr><w:bidi/></w:pPr><w:r><w:rPr>
        <w:rFonts w:ascii="Arial" w:cs="Arial"/><w:rtl/>
        </w:rPr><w:t>דו</w:t></w:r></w:p>"#;
    let docx = make_docx(body, "", "");
    let engine = DirectCoreEngine::new(EnvOptions::default());
    let (doc, _) = engine.compile_docx_bytes_to_document(&docx).unwrap();
    assert_eq!(doc.pages().len(), 1);
    assert_eq!(find_clusters(&doc.pages()[0].frame, "דו").unwrap(), ["ו", "ד"]);
    let pdf = DirectCoreEngine::export_document_to_pdf(&doc, &CompileOptions::default()).unwrap();
    assert!(pdf.starts_with(b"%PDF-"));
}

#[test]
fn rtl_mixed_digits_marks_and_punctuation_export_pdf() {
    let body = r#"<w:p><w:pPr><w:bidi/></w:pPr>
      <w:r><w:rPr><w:rFonts w:ascii="Calibri" w:cs="Calibri"/><w:rtl/></w:rPr>
      <w:t>تَسليم الشحنات 15:30 (Gate B).</w:t></w:r>
      <w:r><w:rPr><w:rFonts w:ascii="Arial" w:cs="Arial"/><w:rtl/></w:rPr>
      <w:t xml:space="preserve"> שלום 2026-11-29.</w:t></w:r></w:p>"#;
    assert_pdf(body, "");
}

#[test]
fn bidi_defaults_to_right_edge_for_unspecified_alignment() {
    let body = format!("<w:p><w:pPr><w:bidi/></w:pPr>{SOURCE}</w:p>");
    assert!(typst(&body, "").contains("#set text(dir: rtl); #align(right)"));
}

#[test]
fn bidi_cascades_through_based_on() {
    let derived =
        r#"<w:style w:type="paragraph" w:styleId="Derived"><w:basedOn w:val="Rtl"/></w:style>"#;
    let body = format!(r#"<w:p><w:pPr><w:pStyle w:val="Derived"/></w:pPr>{SOURCE}</w:p>"#);
    let output = typst(&body, &format!("{BIDI_STYLE}{derived}"));
    assert!(output.contains("#set text(dir: rtl); #align(right)"));
}

#[test]
fn direct_bidi_false_overrides_style() {
    let body =
        format!(r#"<w:p><w:pPr><w:pStyle w:val="Rtl"/><w:bidi w:val="0"/></w:pPr>{SOURCE}</w:p>"#);
    assert!(!typst(&body, BIDI_STYLE).contains("dir: rtl"));
}

#[test]
fn rtl_legacy_and_logical_alignment_follow_paragraph_direction() {
    for (input, expected) in [
        ("start", "right"),
        ("end", "left"),
        ("left", "right"),
        ("right", "left"),
        ("center", "center"),
    ] {
        let body = format!(r#"<w:p><w:pPr><w:bidi/><w:jc w:val="{input}"/></w:pPr>{SOURCE}</w:p>"#);
        let output = typst(&body, "");
        assert!(
            output.contains(&format!("#set text(dir: rtl); #align({expected})")),
            "{input}: {output}"
        );
    }
}

#[test]
fn rtl_mirrors_legacy_indents() {
    let body = format!(
        r#"<w:p><w:pPr><w:bidi/><w:ind w:left="480" w:right="100"/></w:pPr>{SOURCE}</w:p>"#
    );
    assert!(typst(&body, "").contains("#pad(left: 5.00pt, right: 24.00pt)"));
}

#[test]
fn rtl_mirrors_inherited_start_end_indents() {
    let style = r#"<w:style w:type="paragraph" w:styleId="Indented"><w:pPr><w:ind w:start="320" w:end="80"/></w:pPr></w:style>"#;
    let body =
        format!(r#"<w:p><w:pPr><w:pStyle w:val="Indented"/><w:bidi/></w:pPr>{SOURCE}</w:p>"#);
    assert!(typst(&body, style).contains("#pad(left: 4.00pt, right: 16.00pt)"));
}

#[test]
fn rtl_list_mirrors_indent_and_aligns_marker() {
    let body = r#"<w:p><w:pPr><w:bidi/><w:numPr><w:ilvl w:val="0"/><w:numId w:val="1"/></w:numPr></w:pPr>
      <w:r><w:rPr><w:rtl/></w:rPr><w:t>שלום</w:t></w:r></w:p>"#;
    let numbering = r#"<w:abstractNum w:abstractNumId="1"><w:lvl w:ilvl="0"><w:start w:val="1"/><w:numFmt w:val="decimal"/>
      <w:lvlText w:val="%1."/><w:pPr><w:ind w:start="540" w:hanging="270"/></w:pPr></w:lvl></w:abstractNum>
      <w:num w:numId="1"><w:abstractNumId w:val="1"/></w:num>"#;
    let output = compile_docx_bytes_to_typst(&make_docx(body, "", numbering))
        .unwrap()
        .typst_source;
    assert!(
        output.contains("#pad(left: 0.00pt, right: 13.50pt)"),
        "{output}"
    );
    assert!(output.contains("align(right, _m)") && output.contains("hanging-indent: 13.50pt"));
}

#[test]
fn rtl_run_applies_inherited_complex_script_properties() {
    let style = r#"<w:style w:type="character" w:styleId="Complex"><w:rPr><w:rtl/><w:rFonts w:ascii="Arial" w:cs="Times New Roman"/>
      <w:sz w:val="20"/><w:szCs w:val="34"/><w:bCs/><w:iCs/></w:rPr></w:style>"#;
    let body =
        r#"<w:p><w:r><w:rPr><w:rStyle w:val="Complex"/></w:rPr><w:t>שלום!</w:t></w:r></w:p>"#;
    let output = typst(body, style);
    assert!(output.contains("size: 17.00pt, weight: \"bold\", style: \"italic\""));
    assert!(output.contains("שלום\u{200f}!\u{200f}"));
}

#[test]
fn explicitly_ltr_run_keeps_ordinary_formatting() {
    let style = r#"<w:style w:type="character" w:styleId="Complex"><w:rPr><w:rtl/><w:sz w:val="20"/><w:szCs w:val="34"/></w:rPr></w:style>"#;
    let body = r#"<w:p><w:pPr><w:bidi/></w:pPr><w:r><w:rPr><w:rStyle w:val="Complex"/><w:rtl w:val="off"/></w:rPr><w:t>Word 2026</w:t></w:r></w:p>"#;
    let output = typst(body, style);
    assert!(output.contains("size: 10.00pt, \"Word 2026\"") && !output.contains('\u{200f}'));
}

const MERGED_TABLE: &str = r#"<w:tbl>
 <w:tblPr><w:bidiVisual/><w:tblBorders><w:left w:val="single" w:sz="16" w:color="FF0000"/></w:tblBorders></w:tblPr>
 <w:tblGrid><w:gridCol w:w="1200"/><w:gridCol w:w="1800"/><w:gridCol w:w="2400"/></w:tblGrid>
 <w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/><w:vMerge w:val="restart"/>
   <w:tcMar><w:start w:type="dxa" w:w="300"/><w:end w:type="dxa" w:w="200"/></w:tcMar></w:tcPr>
   <w:p><w:r><w:t>Owner</w:t></w:r></w:p></w:tc><w:tc><w:p><w:r><w:t>Left</w:t></w:r></w:p></w:tc></w:tr>
 <w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/><w:vMerge/></w:tcPr><w:p/></w:tc>
   <w:tc><w:p><w:r><w:t>Lower</w:t></w:r></w:p></w:tc></w:tr>
 </w:tbl>"#;

#[test]
fn table_mixed_runs_keep_their_own_direction() {
    let body = r#"<w:tbl><w:tblGrid><w:gridCol w:w="1800"/><w:gridCol w:w="1800"/></w:tblGrid>
        <w:tr><w:tc><w:p><w:pPr><w:bidi/></w:pPr><w:r><w:t>ONEالمدينة</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:r><w:rPr><w:rtl/></w:rPr><w:t>TWOالبريد</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#;
    let output = typst(body, "");
    assert!(output.contains("\u{2068}ONEالمدينة\u{2069}"), "{output}");
    assert!(output.contains("\u{2067}TWOالبريد\u{2069}"), "{output}");
    assert_pdf(body, "");
}

#[test]
fn bidi_visual_preserves_grid_span_and_vertical_merge() {
    let output = typst(MERGED_TABLE, "");
    assert!(
        output.contains("dir: rtl") && output.contains("colspan: 2, rowspan: 2"),
        "{output}"
    );
    assert_eq!(output.matches("\"Owner\"").count(), 1);
}

#[test]
fn bidi_visual_mirrors_asymmetric_cell_padding_and_preserves_border() {
    let output = typst(MERGED_TABLE, "");
    assert!(output.contains("left: 10.00pt, right: 15.00pt"), "{output}");
    assert!(output.contains("rgb(\"#FF0000\")") && output.contains("dir: ltr"));
}

#[test]
fn bidi_visual_is_inherited_and_can_be_reset() {
    let style = r#"<w:style w:type="table" w:styleId="RtlTable"><w:tblPr><w:bidiVisual/></w:tblPr></w:style>"#;
    let styled = MERGED_TABLE.replace("<w:bidiVisual/>", "<w:tblStyle w:val=\"RtlTable\"/>");
    assert!(typst(&styled, style).contains("dir: rtl"));
    let reset = styled.replace(
        "<w:tblStyle w:val=\"RtlTable\"/>",
        "<w:tblStyle w:val=\"RtlTable\"/><w:bidiVisual w:val=\"false\"/>",
    );
    assert!(!typst(&reset, style).contains("dir: rtl"));
}

#[test]
fn mixed_bidi_document_and_merged_table_export_pdf() {
    let body = format!(
        r#"<w:p><w:pPr><w:bidi/></w:pPr><w:r><w:rPr><w:rtl/></w:rPr><w:t>السلام عليكم</w:t></w:r>
      <w:r><w:t> API 2026-11-29 </w:t></w:r><w:r><w:rPr><w:rtl/></w:rPr><w:t>שלום</w:t></w:r></w:p>{MERGED_TABLE}"#
    );
    assert_pdf(&body, "");
}

const RUBY: &str = r#"<w:ruby><w:rubyPr><w:rubyAlign w:val="center"/><w:hps w:val="14"/>
 <w:hpsRaise w:val="28"/><w:hpsBaseText w:val="24"/><w:lid w:val="ja-JP"/></w:rubyPr>
 <w:rt><w:r><w:t>とうきょう</w:t></w:r></w:rt>
 <w:rubyBase><w:r><w:t>東京</w:t></w:r></w:rubyBase></w:ruby>"#;

#[test]
fn ruby_inside_run_preserves_base_guide_sizes_and_language() {
    let body =
        format!(r#"<w:p><w:r><w:rPr><w:rFonts w:eastAsia="MS Gothic"/></w:rPr>{RUBY}</w:r></w:p>"#);
    let output = typst(&body, "");
    assert!(
        output.contains("size: 7.00pt, lang: \"ja\", \"とうきょう\""),
        "{output}"
    );
    assert!(
        output.contains("size: 12.00pt, lang: \"ja\", \"東京\""),
        "{output}"
    );
}

#[test]
fn ruby_uses_base_text_if_annotation_is_missing() {
    let base = r#"<w:p><w:r><w:ruby><w:rubyBase><w:r><w:t>漢字</w:t></w:r></w:rubyBase></w:ruby></w:r></w:p>"#;
    let output = typst(base, "");
    assert!(output.contains("\"漢字\"") && !output.contains("let _guide"));
}

#[test]
fn ruby_supports_distribution_and_styled_runs() {
    let ruby = RUBY.replace("center", "distributeLetter").replace(
        "<w:t>とうきょう</w:t>",
        "<w:rPr><w:b/></w:rPr><w:t>とうきょう</w:t>",
    );
    let output = typst(&format!("<w:p><w:r>{ruby}</w:r></w:p>"), "");
    assert!(
        output.contains("text(tracking: _track, _guide)") && output.contains("weight: \"bold\"")
    );
}

#[test]
fn ruby_document_exports_pdf() {
    assert_pdf(
        &format!("<w:p><w:r>{RUBY}<w:t>で会いましょう</w:t></w:r></w:p>"),
        "",
    );
}

fn collect_positioned_runs(
    frame: &typst::layout::Frame,
    x: f64,
    runs: &mut Vec<(String, f64)>,
) {
    use typst::layout::FrameItem;
    for (point, item) in frame.items() {
        let x = x + point.x.to_pt();
        match item {
            FrameItem::Group(group) => collect_positioned_runs(&group.frame, x, runs),
            FrameItem::Text(text) => {
                if let Some(glyph) = text.glyphs.first() {
                    runs.push((text.text.to_string(), x + glyph.x_offset.at(text.size).to_pt()));
                }
            }
            _ => {}
        }
    }
}

#[test]
fn kashida_preserves_logical_run_order_and_visual_placement() {
    let body = r#"<w:p><w:pPr><w:bidi/><w:jc w:val="mediumKashida"/></w:pPr>
        <w:r><w:rPr><w:rtl/></w:rPr><w:t>فقرة 17: مثال</w:t></w:r>
        </w:p>"#;
    let engine = DirectCoreEngine::new(EnvOptions::default());
    let (doc, _) = engine.compile_docx_bytes_to_document(&make_docx(body, "", "")).unwrap();
    let mut runs = Vec::new();
    collect_positioned_runs(&doc.pages()[0].frame, 0.0, &mut runs);
    let first = runs.iter().position(|(text, _)| text.contains("فقرة")).unwrap();
    let number = runs.iter().position(|(text, _)| text.contains("17")).unwrap();
    let last = runs.iter().position(|(text, _)| text.contains("مثال")).unwrap();

    assert!(first < number && number < last, "{runs:?}");
    assert!(runs[first].1 > runs[number].1 && runs[number].1 > runs[last].1, "{runs:?}");
}

#[test]
fn modern_kashida_reserves_room_before_wrapping() {
    if !crate::metrics::has_exact_font("Traditional Arabic") {
        return;
    }
    let source = r#"
        #set text(font: "Traditional Arabic", dir: rtl, size: 14pt)
        #context {
            let words = "سلام سلام سلام سلام سلام سلام"
            let width = measure(text("سلام سلام سلام")).width + 1pt
            let plain = block(width: width, par(justify: true, linebreaks: "simple", text(words)))
            let kashida = block(width: width, par(justify: true, linebreaks: "simple",
                text(features: (DCKA: 2), words)))
            assert(measure(kashida).height > measure(plain).height)
        }
    "#;
    let engine = DirectCoreEngine::new(EnvOptions::default());
    engine
        .env()
        .compile_to_document(source.to_owned(), Default::default(), &[], 15, 17.85)
        .unwrap();
}

#[test]
fn kashida_numeric_line_uses_windows_ascent() {
    if !crate::metrics::has_exact_font("Times New Roman")
        || !crate::metrics::has_exact_font("Traditional Arabic")
    {
        return;
    }

    let source = r#"
        #set text(dir: rtl, size: 14pt)
        #context {
            let sample(body) = par[
                #text(font: "Traditional Arabic", "سلام")
                #linebreak()
                #text(font: "Times New Roman", body)
            ]
            let heights(body) = (
                measure(sample(body)).height,
                measure(text(features: (DCKA: 2), sample(body))).height,
            )
            let (normal, kashida) = heights("2031")
            assert(kashida > normal + 2pt)
            let (mixed-normal, mixed-kashida) = heights("Part 2")
            assert.eq(mixed-normal, mixed-kashida)
        }
    "#;
    let engine = DirectCoreEngine::new(EnvOptions::default());
    engine
        .env()
        .compile_to_document(source.to_owned(), Default::default(), &[], 15, 17.85)
        .unwrap();
}

#[test]
fn cjk_punctuation_compression_requires_paragraph_opt_in() {
    let Some(font) = [
        "MS Mincho",
        "Noto Serif CJK JP",
        "Noto Sans CJK JP",
        "Noto Sans JP",
        "IPAMincho",
    ]
    .into_iter()
    .find(|name| crate::metrics::has_exact_font(name)) else {
        return;
    };
    let engine = DirectCoreEngine::new(EnvOptions::default());
    let marker_x = |metadata: &str, body: &str| {
        let source = format!(
            r#"#set text(font: "{font}", lang: "ja", size: 12pt, kerning: false)
            #par[{metadata}{body}#text(fill: green)[終]]"#
        );
        let doc = engine
            .env()
            .compile_to_document(source, Default::default(), &[], 15, 17.85)
            .unwrap();
        let mut runs = Vec::new();
        collect_positioned_runs(&doc.pages()[0].frame, 0.0, &mut runs);
        runs.iter().find(|(text, _)| text == "終").unwrap().1
    };

    let joined = "字。「語」";
    let separate = "#text(fill: red)[字。]#text(fill: blue)[「語」]";
    let full_width = marker_x("", joined);
    assert!((full_width - marker_x("", separate)).abs() < 0.01);
    let compressed = marker_x(r#"#metadata("dc-compress-cjk-punctuation")"#, joined);
    assert!(compressed < full_width);
}
