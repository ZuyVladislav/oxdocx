use super::*;
use crate::revisions::escape_xml;
use crate::xml_util::{W_NS, child_w};
use crate::{CompileOptions, DirectCoreEngine, DocxToTypstCompiler, EnvOptions};
use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;

const MAIN: &str = "word/document.xml";
const CORE: &str = r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
    xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/">
    <dc:title>Annual report &amp; outlook</dc:title><dc:creator>Ada Zhang</dc:creator>
    <dc:subject>Research</dc:subject><cp:keywords>planning</cp:keywords>
    <dc:description>Review copy</dc:description><dcterms:created>2026-11-05T17:01:00Z</dcterms:created>
    <dcterms:modified>2026-12-04T11:02:03Z</dcterms:modified></cp:coreProperties>"#;
const CUSTOM: &str = r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties"
    xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">
    <property pid="2" name="Project Name"><vt:lpwstr>North bridge</vt:lpwstr></property>
    <property pid="3" name="Ratio"><vt:r8>0.283</vt:r8></property>
    <property pid="4" name="Review date"><vt:filetime>2026-11-09T10:00:00Z</vt:filetime></property>
    </Properties>"#;

fn package(body: &str, extra: &[(&str, &str)]) -> HashMap<String, Vec<u8>> {
    let main =
        format!(r#"<w:document xmlns:w="{W_NS}"><w:body>{body}<w:sectPr/></w:body></w:document>"#);
    [(MAIN, main.as_str())]
        .into_iter()
        .chain(extra.iter().copied())
        .map(|(name, text)| (name.to_owned(), text.as_bytes().to_vec()))
        .collect()
}

fn update(body: &str, extra: &[(&str, &str)], force: bool, path: Option<&Path>) -> String {
    let mut parts = package(body, extra);
    prepare_parts(&mut parts, force, path);
    String::from_utf8(parts.remove(MAIN).unwrap()).unwrap()
}

fn read_text(xml: &str) -> Vec<String> {
    let doc = format::document(xml.as_bytes()).unwrap();
    doc.descendants()
        .filter(|n| is_w(*n, "p"))
        .map(|p| {
            p.descendants()
                .filter(|n| is_w(*n, "t"))
                .filter_map(|n| n.text())
                .collect()
        })
        .collect()
}

fn t(text: &str) -> String {
    format!("<w:r><w:t>{}</w:t></w:r>", escape_xml(text))
}

fn p(runs: &str) -> String {
    format!("<w:p>{runs}</w:p>")
}

fn field(command: &str, cache: &str) -> String {
    format!(
        r#"<w:fldSimple w:instr="{}">{}</w:fldSimple>"#,
        escape_xml(command),
        t(cache)
    )
}

fn marker(kind: &str) -> String {
    format!(r#"<w:r><w:fldChar w:fldCharType="{kind}"/></w:r>"#)
}

fn command(text: &str) -> String {
    format!("<w:r><w:instrText>{}</w:instrText></w:r>", escape_xml(text))
}

fn complex(instruction: &str, cache: &str) -> String {
    format!(
        "{}{instruction}{}{}{}",
        marker("begin"),
        marker("separate"),
        t(cache),
        marker("end")
    )
}

fn table(rows: &[&[String]]) -> String {
    let mut xml = String::from("<w:tbl>");
    for row in rows {
        xml.push_str("<w:tr>");
        for cell in *row {
            xml.push_str(&format!("<w:tc>{}</w:tc>", p(cell)));
        }
        xml.push_str("</w:tr>");
    }
    xml.push_str("</w:tbl>");
    xml
}

fn render_table() -> String {
    table(&[
        &[t("Amount"), t("Rate"), t("Average")],
        &[t("10"), t("6"), field("=AVERAGE(LEFT)", "")],
        &[t("20"), t("4"), field("=SUM(A2:B3)", "")],
        &[
            field(r##"=SUM(ABOVE) \# "#,##0.00""##, ""),
            field("=IF(SUM(B2:B3)>5,9,1/0)", ""),
            field("=SUM(LEFT)", ""),
        ],
    ])
}

#[test]
fn cached_fields_are_unchanged_unless_forced() {
    let body = p(&field("=2+3", "old"));
    let original = package(&body, &[]).remove(MAIN).unwrap();
    assert_eq!(update(&body, &[], false, None).as_bytes(), original);
    assert_eq!(read_text(&update(&body, &[], true, None)), ["5"]);
}

#[test]
fn forward_ref_reads_visible_bookmark_text_and_preserves_saved_or_numbered_refs() {
    let target = r#"<w:del><w:p><w:bookmarkStart w:id="3" w:name="Here"/>
      <w:r><w:t>Hidden target</w:t></w:r><w:bookmarkEnd w:id="3"/></w:p></w:del><w:p><w:bookmarkStart w:id="7" w:name="Here"/>
      <w:r><w:t>Two </w:t></w:r><w:del><w:r><w:delText>old</w:delText></w:r></w:del>
      <w:hyperlink><w:r><w:t>words</w:t></w:r></w:hyperlink><w:bookmarkEnd w:id="7"/></w:p>"#;
    let body = format!("{}{}{}{}", p(&complex(&command(r"REF here \h"), "")),
        p(&field("REF Here", "Saved")), p(&field(r"REF Here \n", "3")), target);
    let actual = update(&body, &[], false, None);
    assert!(actual.contains(">Two words<") && actual.contains(">Saved<") && actual.contains(">3<"));
    let refreshed = update(&body, &[], true, None);
    assert_eq!(refreshed.matches(">Two words<").count(), 2);
    assert!(refreshed.contains(">3<"));
}

#[test]
fn complex_formula_preserves_neighboring_text_in_the_same_run() {
    let body = r#"<w:p><w:r><w:t>Before </w:t><w:fldChar w:fldCharType="begin"/>
        <w:instrText> =2</w:instrText></w:r><w:r><w:instrText>+ 3 </w:instrText>
        <w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>old</w:t>
        <w:fldChar w:fldCharType="end"/><w:t> after</w:t></w:r></w:p>"#;
    let result = update(body, &[], true, None);
    assert_eq!(read_text(&result), ["Before 5 after"]);
    assert!(!result.contains("fldChar"));
}

#[test]
fn word_table_computes_sum_average_range_if_and_nested_totals() {
    let text = read_text(&update(&render_table(), &[], false, None));
    assert_eq!(
        text,
        [
            "Amount", "Rate", "Average", "10", "6", "8", "20", "4", "40", "30.00", "9", "39"
        ]
    );
}

#[test]
fn below_and_right_include_forward_formula_dependencies() {
    let table = table(&[
        &[field("=SUM(BELOW)+SUM(RIGHT)", ""), field("=5*2", "")],
        &[field("=2+3", ""), t("unrelated")],
    ]);
    assert_eq!(
        read_text(&update(&table, &[], false, None)),
        ["15", "10", "5", "unrelated"]
    );
}

#[test]
fn formula_reads_unrounded_underlying_value_of_updated_cell() {
    let table = table(&[&[field(r#"=2/3 \# "0.0""#, ""), field("=ROUND(A1*3,2)", "")]]);
    assert_eq!(read_text(&update(&table, &[], false, None)), ["0.7", "2"]);
}

#[test]
fn circular_dependencies_preserve_original_caches_even_if_forced() {
    let table = table(&[&[field("=B1", "4"), field("=A1", "5")]]);
    assert_eq!(read_text(&update(&table, &[], true, None)), ["4", "5"]);
}

#[test]
fn vertically_merged_cell_is_counted_once_for_a_range() {
    let xml = r#"<w:tbl><w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/><w:vMerge w:val="restart"/></w:tcPr>
        <w:p><w:r><w:t>8</w:t></w:r></w:p></w:tc></w:tr>
        <w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/><w:vMerge/></w:tcPr><w:p/></w:tc></w:tr>
        <w:tr><w:tc><w:p><w:fldSimple w:instr="=SUM(A1:B2)"/></w:p></w:tc></w:tr></w:tbl>"#;
    assert_eq!(read_text(&update(xml, &[], false, None)), ["8", "", "8"]);
}

#[test]
fn coordinate_uses_grid_before_and_span() {
    let xml = r#"<w:tbl><w:tr><w:trPr><w:gridBefore w:val="1"/></w:trPr>
        <w:tc><w:tcPr><w:gridSpan w:val="2"/></w:tcPr><w:p><w:r><w:t>9</w:t></w:r></w:p></w:tc>
        <w:tc><w:p><w:fldSimple w:instr="=SUM(B1:C1)+SUM(LEFT)"/></w:p></w:tc></w:tr></w:tbl>"#;
    assert_eq!(read_text(&update(xml, &[], false, None)), ["9", "18"]);
}

#[test]
fn cached_style_survives_mergeformat() {
    let xml = r#"<w:p><w:fldSimple w:instr="TITLE \* MERGEFORMAT" xmlns:x="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
        <w:r><x:rPr><x:b/><x:color x:val="CC3311"/></x:rPr><w:t>Old title</w:t></w:r>
        </w:fldSimple></w:p>"#;
    let result = update(xml, &[("docProps/core.xml", CORE)], true, None);
    let doc = format::document(result.as_bytes()).unwrap();
    let properties = doc.descendants().find(|n| is_w(*n, "rPr")).unwrap();
    assert!(child_w(properties, "b").is_some() && child_w(properties, "color").is_some());
    assert_eq!(read_text(&result), ["Annual report & outlook"]);
}

#[test]
fn reads_core_and_typed_custom_metadata() {
    let body: String = [
        "TITLE",
        "AUTHOR",
        "SUBJECT",
        "KEYWORDS",
        "COMMENTS",
        r#"DOCPROPERTY "Project Name""#,
        r#"DOCPROPERTY Ratio \# "0.0%""#,
    ]
    .iter()
    .map(|f| p(&field(f, "")))
    .collect();
    let actual = update(
        &body,
        &[("docProps/core.xml", CORE), ("docProps/custom.xml", CUSTOM)],
        false,
        None,
    );
    assert_eq!(
        read_text(&actual),
        [
            "Annual report & outlook",
            "Ada Zhang",
            "Research",
            "planning",
            "Review copy",
            "North bridge",
            "28.3%"
        ]
    );
}

#[test]
fn date_pictures_use_core_custom_and_run_language() {
    let body = format!(
        "{}{}{}",
        p(&field(r#"CREATEDATE \@ "dd.MM.yyyy""#, "")),
        p(
            r#"<w:fldSimple w:instr="SAVEDATE \@ &quot;MMMM&quot;"><w:r><w:rPr><w:lang w:val="ru-RU"/></w:rPr><w:t/></w:r></w:fldSimple>"#
        ),
        p(&field(r#"DOCPROPERTY "Review date" \@ "MMMM""#, ""))
    );
    let actual = update(
        &body,
        &[("docProps/core.xml", CORE), ("docProps/custom.xml", CUSTOM)],
        false,
        None,
    );
    assert_eq!(read_text(&actual), ["05.11.2026", "декабрь", "November"]);
}

#[test]
fn current_date_uses_format_switch_and_a_valid_calendar_date() {
    let body = p(&field(r#"DATE \@ "yyyy-MM-dd""#, ""));
    let today = || {
        Properties::read(&HashMap::new(), None)
            .now
            .date()
            .to_string()
    };
    let before = today();
    let result = read_text(&update(&body, &[], false, None));
    assert!(result == [before] || result == [today()]);
}

#[test]
fn filename_uses_source_and_leaves_cache_for_byte_input() {
    let source = Path::new("reports/Annual draft.docx");
    let body = p(&field("FILENAME", "stored.docx"));
    assert_eq!(
        read_text(&update(&body, &[], true, Some(source))),
        ["Annual draft.docx"]
    );
    assert_eq!(read_text(&update(&body, &[], true, None)), ["stored.docx"]);
    let body = p(&field(r"FILENAME \p", ""));
    let path = std::path::absolute(source)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(read_text(&update(&body, &[], false, Some(source))), [path]);
}

#[test]
fn sequences_reset_increment_repeat_and_preserve_their_cached_text() {
    let body: String = [
        (r"SEQ Figure \r 7", "displayed seven"),
        (r"SEQ Figure \c", ""),
        (r"SEQ figure \n", ""),
        ("SEQ Table", ""),
        ("SEQ Figure", ""),
    ]
    .into_iter()
    .map(|(f, cache)| p(&field(f, cache)))
    .collect();
    assert_eq!(
        read_text(&update(&body, &[], false, None)),
        ["displayed seven", "7", "8", "1", "9"]
    );
    assert_eq!(
        read_text(&update(&body, &[], true, None)),
        ["7", "7", "8", "1", "9"]
    );
}

#[test]
fn sequence_number_switches_preserve_case_and_the_numeric_value() {
    let mut body: String = [
        (r"SEQ Figure \r 27 \* ROMAN", "saved"),
        (r"SEQ Figure \c \* roman \* MERGEFORMAT", ""),
        (r"SEQ Figure \c \* ALPHABETIC", ""),
        (r"SEQ Figure \c \* alphabetic", ""),
    ]
    .into_iter()
    .map(|(instruction, cache)| p(&field(instruction, cache)))
    .collect();
    let nested = format!(
        "{}{}{}",
        command("= "),
        complex(&command(r"SEQ Figure \c \* roman"), ""),
        command(" + 1")
    );
    body.push_str(&p(&complex(&nested, "")));
    assert_eq!(
        read_text(&update(&body, &[], false, None)),
        ["saved", "xxvii", "AA", "aa", "28"]
    );
    assert_eq!(
        read_text(&update(&body, &[], true, None)),
        ["XXVII", "xxvii", "AA", "aa", "28"]
    );
}

#[test]
fn ref_and_logical_if_resolve_nested_fields_and_text_switches() {
    let nested = format!(
        "{}{}{}",
        command("IF "),
        complex(&command(" REF place "), ""),
        command(r#" = "northern bridge" "approved" "pending" \* Upper"#)
    );
    let body = format!(
        "{}{}{}{}",
        p(&field(r#"SET place "Northern Bridge""#, "")),
        p(&complex(&nested, "")),
        p(&field(r"REF PLACE \* Lower", "")),
        p(&field(
            r#"IF "first" <> "last" "рецензия" "отказ" \* FirstCap"#,
            ""
        ))
    );
    assert_eq!(
        read_text(&update(&body, &[], false, None)),
        ["", "APPROVED", "northern bridge", "Рецензия"]
    );
}

#[test]
fn nested_simple_field_can_supply_a_formula_operand() {
    let instruction = format!("{}{}", command("=2*"), field("=3^2", ""));
    let body = p(&complex(&instruction, ""));
    assert_eq!(read_text(&update(&body, &[], false, None)), ["18"]);
}

#[test]
fn negative_nested_number_remains_an_atomic_operand() {
    let instruction = format!("{}{}{}", command("="), field("=2-4", ""), command("^2"));
    assert_eq!(
        read_text(&update(&p(&complex(&instruction, "")), &[], false, None)),
        ["4"]
    );
}

#[test]
fn nested_text_result_retains_its_own_field_format() {
    let instruction = format!(
        "{}{}{}",
        command("IF 1 = 1 "),
        field(r"REF result \* Upper", ""),
        command(r#" "failed""#)
    );
    let body = format!(
        "{}{}",
        p(&field("SET result approved", "")),
        p(&complex(&instruction, ""))
    );
    assert_eq!(
        read_text(&update(&body, &[], false, None)),
        ["", "APPROVED"]
    );
}

#[test]
fn locked_unavailable_and_layout_time_fields_retain_their_markup() {
    let body = format!(
        "{}{}{}",
        p(
            r#"<w:fldSimple w:instr="=1+2" w:fldLock="true"><w:r><w:t>locked</w:t></w:r></w:fldSimple>"#
        ),
        p(&field("=1/0", "saved")),
        p(&complex(&command(" PAGE "), "4"))
    );
    let original = package(&body, &[]).remove(MAIN).unwrap();
    assert_eq!(update(&body, &[], true, None).as_bytes(), original);
}

#[test]
fn headers_can_use_variables_from_the_main_story() {
    let header = format!(
        r#"<w:hdr xmlns:w="{W_NS}">{}</w:hdr>"#,
        p(&field("REF code", ""))
    );
    let mut parts = package(
        &p(&field("SET code 42", "")),
        &[("word/header1.xml", &header)],
    );
    prepare_parts(&mut parts, false, None);
    assert_eq!(
        read_text(std::str::from_utf8(&parts["word/header1.xml"]).unwrap()),
        ["42"]
    );
}

#[test]
fn normal_docx_to_typst_and_pdf_entry_points_evaluate_table_fields() {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (part, bytes) in package(&render_table(), &[]) {
        zip.start_file(part, SimpleFileOptions::default()).unwrap();
        zip.write_all(&bytes).unwrap();
    }
    let bytes = zip.finish().unwrap().into_inner();
    let compiler = || DocxToTypstCompiler::from_docx_bytes(&bytes).unwrap();
    assert!(compiler().compile().unwrap().typst_source.contains("30.00"));
    assert!(
        compiler()
            .compile_clean()
            .unwrap()
            .typst_source
            .contains("30.00")
    );
    let pdf = DirectCoreEngine::new(EnvOptions::default())
        .compile_docx_bytes_to_pdf(&bytes, &CompileOptions::default())
        .unwrap();
    assert!(pdf.pdf.starts_with(b"%PDF-"));
    assert_eq!(pdf.pages, 1);
}

#[test]
fn styleref_header_uses_layout_even_with_a_cached_title() {
    let header = format!(
        r#"<w:hdr xmlns:w="{W_NS}">{}</w:hdr>"#,
        p(&field(r#"STYLEREF "Heading 1""#, "Cached heading"))
    );
    let mut parts = package("", &[("word/header1.xml", &header)]);
    let layout = prepare_parts(&mut parts, false, None);
    let updated = format::document(&parts["word/header1.xml"]).unwrap();
    let marker = updated.descendants().find(|n| is_w(*n, "t")).unwrap();
    assert!(layout.active());
    assert_eq!(
        marker.attribute(("urn:directcore:fields", "style")),
        Some("heading1")
    );
    assert_eq!(marker.text(), Some("Cached heading"));
}

#[test]
fn styleref_footer_accepts_numeric_style_and_last_and_number_switches() {
    let footer = format!(
        r#"<w:ftr xmlns:w="{W_NS}">{}</w:ftr>"#,
        p(&complex(&command(r"STYLEREF 1 \l \n"), ""))
    );
    let mut parts = package("", &[("word/footer1.xml", &footer)]);
    assert!(prepare_parts(&mut parts, false, None).active());
    let updated = format::document(&parts["word/footer1.xml"]).unwrap();
    let marker = updated.descendants().find(|n| is_w(*n, "t")).unwrap();
    assert_eq!(
        marker.attribute(("urn:directcore:fields", "style")),
        Some("heading1")
    );
    assert_eq!(
        marker.attribute(("urn:directcore:fields", "last")),
        Some("true")
    );
    assert_eq!(
        marker.attribute(("urn:directcore:fields", "number")),
        Some("true")
    );
}

#[test]
fn locked_styleref_retains_its_result() {
    let header = format!(
        r#"<w:hdr xmlns:w="{W_NS}"><w:p><w:fldSimple w:instr="STYLEREF 1" w:fldLock="true">{}</w:fldSimple></w:p></w:hdr>"#,
        t("Locked heading")
    );
    let mut parts = package("", &[("word/header1.xml", &header)]);
    assert!(!prepare_parts(&mut parts, true, None).active());
    assert_eq!(parts["word/header1.xml"], header.as_bytes());
}

#[test]
fn toc_with_empty_result_requests_heading_levels_and_page_links() {
    let mut parts = package(&p(&field(r#"TOC \o "2-4" \h"#, "")), &[]);
    assert!(prepare_parts(&mut parts, false, None).active());
    let doc = format::document(&parts[MAIN]).unwrap();
    let node = doc.descendants().find(|n| is_w(*n, "t")).unwrap();
    assert_eq!(
        node.attribute(("urn:directcore:fields", "toc-min")),
        Some("2")
    );
    assert_eq!(
        node.attribute(("urn:directcore:fields", "toc-max")),
        Some("4")
    );
    assert_eq!(
        node.attribute(("urn:directcore:fields", "links")),
        Some("true")
    );
}

#[test]
fn normal_toc_conversion_preserves_a_nonempty_cache() {
    let body = p(&field(r#"TOC \o "1-3""#, "Saved title 12"));
    let mut parts = package(&body, &[]);
    let before = parts[MAIN].clone();
    assert!(!prepare_parts(&mut parts, false, None).active());
    assert_eq!(parts[MAIN], before);
}

#[test]
fn cached_toc_suppresses_only_the_link_character_style() {
    let styles = format!(r#"<w:styles xmlns:w="{W_NS}"><w:style w:type="character" w:styleId="LinkStyle">
        <w:name w:val="Hyperlink"/><w:rPr><w:b/><w:sz w:val="30"/></w:rPr></w:style></w:styles>"#);
    let link = r#"<w:hyperlink w:anchor="title"><w:r><w:rPr>
        <w:rStyle w:val="LinkStyle"/><w:i/></w:rPr><w:t>Title</w:t></w:r></w:hyperlink>"#;
    let body = format!("{}{}{}{}", p(&format!("{}{}{}", marker("begin"),
        command(r#"TOC \o "1-2" \h"#), marker("separate"))), p(link), p(&marker("end")), p(link));
    let result = update(&body, &[("word/styles.xml", &styles)], false, None);
    let doc = roxmltree::Document::parse(&result).unwrap();
    let links: Vec<_> = doc.descendants().filter(|n| is_w(*n, "hyperlink")).collect();
    assert_eq!(links.len(), 2);
    assert!(!links[0].descendants().any(|n| is_w(n, "rStyle")));
    assert!(links[1].descendants().any(|n| is_w(n, "rStyle")));
    assert!(links.iter().all(|link| link.descendants().any(|n| is_w(n, "i"))));

    let decoration = styles.replace(r#"<w:b/><w:sz w:val="30"/>"#,
        r#"<w:color w:val="0000FF"/><w:u w:val="single"/>"#);
    let result = update(&body, &[("word/styles.xml", &decoration)], false, None);
    assert_eq!(result.matches(r#"<w:rStyle w:val="LinkStyle"/>"#).count(), 2);
}

#[test]
fn linked_toc_refreshes_only_tabbed_page_reference_results() {
    let open = p(&format!("{}{}{}", marker("begin"), command(r"TOC \h"), marker("separate")));
    let malformed = r#"<w:r><w:fldChar w:fldCharType="begin"/>
        <w:instrText>PAGEREF destination \h</w:instrText>
        <w:fldChar w:fldCharType="separate"/></w:r>
        <w:r><w:rPr><w:b/></w:rPr><w:t>Cached title</w:t><w:tab/><w:t>4</w:t>
        <w:fldChar w:fldCharType="end"/><w:t>Trailing text</w:t></w:r>"#;
    let normal = complex(&command(r"PAGEREF destination \h"), "12");
    let missing = malformed.replace("destination", "unresolved").replace("Cached title", "Missing target");
    let locked = malformed.replace(r#"w:fldCharType="begin""#, r#"w:fldCharType="begin" w:fldLock="true""#)
        .replace("Cached title", "Locked result");
    let end = p(&marker("end"));
    let target = p(r#"<w:bookmarkStart w:id="7" w:name="destination"/><w:r><w:t>Heading</w:t></w:r><w:bookmarkEnd w:id="7"/>"#);
    let outside = malformed.replace("Cached title", "Outside contents");
    let body = format!("{open}{}{}{}{}{end}{target}{}",
        p(&format!("{}{malformed}", t("Entry prefix"))), p(&normal), p(&missing), p(&locked), p(&outside));
    let xml = update(&body, &[], false, None);
    assert_eq!(read_text(&xml), [
        "", "Entry prefixTrailing text", "12", "Missing target4Trailing text", "Locked result4Trailing text",
        "", "Heading", "Outside contents4Trailing text",
    ]);
    assert_eq!(xml.matches("<w:tab/>").count(), 3);
    assert_eq!(xml.matches("<w:b/>").count(), 4);
}

#[test]
fn forced_toc_replaces_only_the_multiline_cache_with_nested_fields() {
    let mut body = p(&format!(
        "{}{}{}{}",
        t("Before"),
        marker("begin"),
        command(r#"TOC \o "1-2" \h"#),
        marker("separate")
    ));
    body.push_str(&p(&format!(
        r#"<w:hyperlink>{}{}</w:hyperlink>"#,
        t("Old title"),
        complex(&command("PAGEREF old"), "42")
    )));
    body.push_str(&p(&format!("{}{}", marker("end"), t("After"))));
    let mut cached = package(&body, &[]);
    assert!(!prepare_parts(&mut cached, false, None).active());
    assert_eq!(
        read_text(std::str::from_utf8(&cached[MAIN]).unwrap()),
        ["Before", "Old title42", "After"]
    );
    let xml = update(&body, &[], true, None);
    assert!(xml.contains("dfl:toc-max=\"2\""));
    assert_eq!(read_text(&xml), ["Before\u{2060}After"]);
}

#[test]
fn empty_complex_toc_handles_instructions_split_across_runs() {
    let body = format!(
        "{}{}",
        p(&format!(
            "{}{}{}{}",
            r#"<w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/></w:r>"#,
            command(" TO"),
            command(r#"C \o "1-3" "#),
            marker("separate")
        )),
        p(&marker("end"))
    );
    let xml = update(&body, &[], false, None);
    assert!(xml.contains("dfl:toc-max=\"3\""));
    assert_eq!(read_text(&xml), ["\u{2060}"]);
}

#[test]
fn evaluated_empty_complex_toc_stays_empty_until_forced() {
    let body = format!(
        "{}{}",
        p(&format!(
            "{}{}{}",
            marker("begin"),
            command(r#" TOC \h \z \u "#),
            marker("separate")
        )),
        p(&marker("end"))
    );
    let mut cached = package(&body, &[]);
    let before = cached[MAIN].clone();
    assert!(!prepare_parts(&mut cached, false, None).active());
    assert_eq!(cached[MAIN], before);

    let forced = update(&body, &[], true, None);
    assert!(forced.contains("dfl:toc-max=\"9\""));
    assert_eq!(read_text(&forced), ["\u{2060}"]);
}

#[test]
fn gallery_toc_preserves_an_explicit_empty_result_until_refresh() {
    let body = r#"<w:sdt><w:sdtPr><w:docPartObj>
        <w:docPartGallery w:val="Table of Contents"/></w:docPartObj></w:sdtPr>
        <w:sdtContent><w:p><w:r><w:fldChar w:fldCharType="begin" w:dirty="true"/>
        <w:instrText>TOC</w:instrText><w:fldChar w:fldCharType="separate"/>
        <w:fldChar w:fldCharType="end"/></w:r></w:p></w:sdtContent></w:sdt>"#;
    assert!(!update(body, &[], false, None).contains("dfl:toc-max"));
    assert!(update(body, &[], true, None).contains("dfl:toc-max"));
}

#[test]
fn figure_list_toc_with_a_cache_is_preserved_on_force() {
    let body = p(&field(r#"TOC \c "Figure""#, "Figure 1"));
    let mut parts = package(&body, &[]);
    let before = parts[MAIN].clone();
    assert!(!prepare_parts(&mut parts, true, None).active());
    assert_eq!(parts[MAIN], before);
}

#[test]
fn document_counts_use_saved_word_statistics_and_number_pictures() {
    let app = r#"<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Words>321</Words><Characters>2137</Characters></Properties>"#;
    let body = format!(
        "{}{}",
        p(&field("NUMWORDS", "")),
        p(&field(r##"NUMCHARS \# "#,##0""##, "9"))
    );
    let xml = update(&body, &[("docProps/app.xml", app)], true, None);
    assert_eq!(read_text(&xml), ["321", "2,137"]);
}

#[test]
fn document_counts_fall_back_to_visible_text_excluding_the_count_fields() {
    let body = format!(
        "{}{}{}{}",
        p(&format!(
            "{}{}<w:r><w:tab/></w:r>{}<w:del>{}</w:del>",
            t("Кни"),
            t("га"),
            t("два"),
            t("removed")
        )),
        p(&t("три")),
        p(&field("NUMWORDS", "42")),
        p(&field("NUMCHARS", "99"))
    );
    let xml = update(&body, &[], true, None);
    assert_eq!(&read_text(&xml)[2..], ["3", "11"]);
}

#[test]
fn mergefield_resolves_a_named_custom_property_and_placeholder() {
    let xml = update(
        &p(&field(r#"MERGEFIELD "Project Name""#, "«Project Name»")),
        &[("docProps/custom.xml", CUSTOM)],
        false,
        None,
    );
    assert_eq!(read_text(&xml), ["North bridge"]);
}

#[test]
fn mergefield_unresolved_uses_a_readable_placeholder() {
    let xml = update(
        &p(&field(r#"MERGEFIELD "Project Name" \* MERGEFORMAT"#, "")),
        &[],
        false,
        None,
    );
    assert_eq!(read_text(&xml), ["«Project Name»"]);
}

#[test]
fn mergefield_populated_result_stays_cached_until_forced() {
    let body = p(&field(r#"MERGEFIELD "Project Name""#, "Previous client"));
    let props = &[("docProps/custom.xml", CUSTOM)];
    assert_eq!(
        read_text(&update(&body, props, false, None)),
        ["Previous client"]
    );
    assert_eq!(
        read_text(&update(&body, props, true, None)),
        ["North bridge"]
    );
}

const RUSSIAN_DATE_CORE: &str = r#"<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties"
    xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/">
    <dc:language>ru-RU</dc:language><dcterms:created>2026-11-29T13:00:00Z</dcterms:created></cp:coreProperties>"#;

fn dated_picture(picture: &str) -> String {
    let xml = update(
        &p(&field(&format!(r#"CREATEDATE \@ "{picture}""#), "")),
        &[("docProps/core.xml", RUSSIAN_DATE_CORE)],
        false,
        None,
    );
    read_text(&xml).pop().unwrap()
}

#[test]
fn russian_date_chooses_month_case_from_a_numeric_day() {
    assert_eq!(dated_picture("«d» MMMM yyyy г."), "«29» ноября 2026 г.");
    assert_eq!(dated_picture("MMMM yyyy"), "ноябрь 2026");
}

#[test]
fn russian_date_does_not_treat_quoted_literals_as_days() {
    assert_eq!(dated_picture("'d' MMMM yyyy"), "d ноябрь 2026");
    assert_eq!(dated_picture("ddMMMM"), "29ноября");
}

#[test]
fn russian_date_localizes_short_and_long_weekdays_independently() {
    assert_eq!(dated_picture("ddd dddd, MMMM"), "вс воскресенье, ноябрь");
}

fn assert_nested_if(operator: &str, property: &str, rhs: &str, expected: &str) {
    let expr = complex(
        &format!(
            "{}{}{}",
            command(" IF "),
            field(property, ""),
            command(&format!("{operator}{rhs} \"yes\" \"no\""))
        ),
        "",
    );
    let xml = update(
        &p(&expr),
        &[("docProps/core.xml", CORE), ("docProps/custom.xml", CUSTOM)],
        false,
        None,
    );
    assert_eq!(read_text(&xml), [expected]);
}

#[test]
fn nested_if_equals_compares_strings_case_insensitively() {
    assert_nested_if("=", "AUTHOR", "\"Ada ZHANG\"", "yes");
}

#[test]
fn nested_if_not_equals_keeps_quoted_operators_literal() {
    assert_nested_if("<>", "AUTHOR", "\"Ada<>Zhang\"", "yes");
}

#[test]
fn nested_if_greater_than_compares_numeric_field_values() {
    assert_nested_if(">", "=12", "9", "yes");
}

#[test]
fn nested_if_less_than_compares_text_values() {
    assert_nested_if(
        "<",
        r#"MERGEFIELD "Project Name""#,
        "\"South bridge\"",
        "yes",
    );
}

#[test]
fn nested_if_greater_or_equal_accepts_negative_numbers() {
    assert_nested_if(">=", "=-2", "-2", "yes");
}

#[test]
fn nested_if_less_or_equal_can_choose_the_false_branch() {
    assert_nested_if("<=", "=12", "2", "no");
}

fn frame_text(frame: &typst::layout::Frame) -> String {
    use typst::layout::FrameItem;
    let mut result = String::new();
    for (_, item) in frame.items() {
        match item {
            FrameItem::Group(group) => result.push_str(&frame_text(&group.frame)),
            FrameItem::Text(text) => result.push_str(&text.text),
            _ => {}
        }
    }
    result
}

#[test]
fn toc_includes_headings_and_page_numbers_from_the_rendered_document() {
    let first =
        r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Arrival</w:t></w:r></w:p>"#;
    let second = r#"<w:p><w:pPr><w:pStyle w:val="Heading1"/><w:pageBreakBefore/></w:pPr><w:r><w:t>Departure</w:t></w:r></w:p>"#;
    let body = format!("{}{first}{second}", p(&field(r#"TOC \o "1-1" \h"#, "")));
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (part, bytes) in package(&body, &[]) {
        zip.start_file(part, SimpleFileOptions::default()).unwrap();
        zip.write_all(&bytes).unwrap();
    }
    let input = zip.finish().unwrap().into_inner();
    let engine = DirectCoreEngine::new(EnvOptions::default());
    let (doc, _) = engine.compile_docx_bytes_to_document(&input).unwrap();
    assert_eq!(doc.pages().len(), 2);
    let contents = frame_text(&doc.pages()[0].frame);
    assert_eq!(contents.matches("Arrival").count(), 2, "{contents}");
    assert!(contents.contains("Departure2"), "{contents}");
    assert!(frame_text(&doc.pages()[1].frame).contains("Departure"));
}

#[test]
fn if_uses_the_text_returned_by_another_if() {
    let inner = complex(&command(r#"IF "Alpha" = "alpha" "same" "different""#), "");
    let outer = complex(
        &format!(
            "{}{}{}",
            command("IF "),
            inner,
            command(r#"="same" "matched" "unmatched""#)
        ),
        "",
    );
    let xml = update(&p(&outer), &[], false, None);
    assert_eq!(read_text(&xml), ["matched"]);
}
