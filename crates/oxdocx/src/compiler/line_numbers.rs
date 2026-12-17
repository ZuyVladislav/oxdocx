//! OOXML section settings for Word's line numbering.
use crate::metrics::normalize_font_name;
use crate::styles::{PPr, StyleResolver};
use super::typst_str;
use crate::xml_util::{attr_w, child_w, int_attr, is_w};
use roxmltree::Node;
use typst::World;
use typst::foundations::Value;
use typst::introspection::{MetadataElem, Tag};
use typst::layout::{Abs, Em, Frame, FrameItem, Point};
use typst::model::Document;
use typst::syntax::Span;
use typst::text::{FontStyle, FontVariant, FontVariations, FontWeight, Glyph, Lang, TextItem};
use typst::visualize::Color;
use typst_layout::PagedDocument;

const MARKER: &str = "docx-line-number";

pub(crate) fn has_markers(source: &str) -> bool {
    source.contains(MARKER)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Restart {
    Page,
    Section,
    Continuous,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Settings {
    count_by: u32,
    start: u32,
    distance_pt: Option<f64>,
    restart: Restart,
}

pub(super) struct Style {
    preamble: String,
    marker: String,
    distance_pt: f64,
}

impl Style {
    pub(super) fn wrapped_blanks(
        &self,
        lines: &[(f64, f64)],
        beside_table_pt: f64,
        bottom_clearance_pt: f64,
    ) -> String {
        if lines.is_empty() {
            return String::new();
        }
        let positions = lines.iter()
            .map(|(top, baseline)| format!("({top:.3}pt, {baseline:.3}pt),"))
            .collect::<Vec<_>>().join(" ");
        let distance = self.distance_pt;
        let marker = &self.marker;
        format!(
            r#"let _start = if _split {{
              if type(page.margin) == dictionary {{ page.margin.top }} else {{ page.margin }}
            }} else {{ _s.first().location().position().y }};
            for (_top, _baseline) in ({positions}) {{
              let _y = _start + _baseline;
              if _y < page.height - _bottom_margin {{
                let _x = if _start + _top < _e.position().y + {bottom_clearance_pt:.3}pt {{
                  {beside_table_pt:.3}pt
                }} else {{ 0pt }};
                place(left, dx: _x - {distance:.3}pt, dy: _y - _e.position().y, {marker})
              }}
            }}"#
        )
    }
}

impl Settings {
    pub(super) fn read(section: Option<Node>) -> Option<Self> {
        let props = child_w(section?, "lnNumType")?;
        let positive = |key| int_attr(Some(props), key).and_then(|n| u32::try_from(n).ok());
        let count_by = positive("countBy").unwrap_or(1);
        if count_by == 0 {
            return None;
        }
        Some(Self {
            count_by,
            // Word stores the number of skipped lines in w:start.
            start: positive("start").unwrap_or(0).saturating_add(1),
            distance_pt: positive("distance").map(|twips| f64::from(twips) / 20.0),
            restart: match attr_w(props, "restart") {
                Some("newSection") => Restart::Section,
                Some("continuous") => Restart::Continuous,
                _ => Restart::Page,
            },
        })
    }

    pub(super) fn typst_style(
        self,
        section: usize,
        margin: f64,
        content_width: f64,
        column_width: f64,
        columns: usize,
        styles: &StyleResolver,
    ) -> Style {
        let rpr = styles.line_number_rpr();
        let family = typst_str(&normalize_font_name(Some(&rpr.font)));
        let distance = self.distance_pt.unwrap_or(if margin >= 108.0 { 36.0 } else { 18.0 });
        let right_edge = if columns > 1 { margin + content_width } else { -1.0 };
        let restart = match self.restart {
            Restart::Page => "page",
            Restart::Section => "section",
            Restart::Continuous => "continuous",
        };
        let start = self.start;
        let count = self.count_by;
        let size = rpr.size_pt;
        let bold = rpr.bold;
        let italic = rpr.italic;
        // Typst locates the baseline of each wrapped line and puts its
        // numbering content in the margin. The invisible content carries
        // the section settings to the finished page frames. Disable line
        // numbering inside inline boxes and equations so nested text runs
        // (e.g. boxed inline math or fraction parts) do not emit duplicate
        // line markers on the same paragraph line.
        let marker = format!(
            "metadata((\"{MARKER}\", {section}, \"{restart}\", {start}, {count}, \
             {distance:.3}, {right_edge:.3}, {column_width:.3}, {family}, {size:.3}, {bold}, {italic}))"
        );
        let preamble = format!(
            "#set par.line(number-margin: left, number-clearance: {distance:.3}pt, \
             numbering: _ => {marker}); #show box: set par.line(numbering: none); \
             #show math.equation: set par.line(numbering: none)"
        );
        Style { preamble, marker, distance_pt: distance }
    }
}

pub(super) fn decorate_paragraph(style: Option<&Style>, para: Node, props: &PPr, content: String) -> String {
    if let Some(style) = style
        && !props.suppress_line_numbers
        && props.frame.is_none()
        && !para.ancestors().any(|node| is_w(node, "txbxContent"))
    {
        return format!("#[{}; {content}]", style.preamble);
    }
    content
}

struct Line<'a> {
    pos: Point,
    section: i64,
    multicolumn: bool,
    restart: Restart,
    start: u32,
    count_by: u32,
    family: &'a str,
    size: Abs,
    variant: FontVariant,
}

fn read_marker(frame_item: &FrameItem, mut pos: Point) -> Option<Line<'_>> {
    let FrameItem::Tag(Tag::Start(content, _)) = frame_item else { return None };
    let metadata = content.to_packed::<MetadataElem>()?;
    let Value::Array(values) = &metadata.value else { return None };
    let [
        Value::Str(tag), Value::Int(section), Value::Str(restart),
        Value::Int(start), Value::Int(count), Value::Float(distance),
        Value::Float(right_edge), Value::Float(column_width), Value::Str(family),
        Value::Float(size), Value::Bool(bold), Value::Bool(italic),
    ] = values.as_slice() else { return None };
    if tag.as_str() != MARKER {
        return None;
    }
    // In a multi-column page run Typst lays out the last column's marker
    // on the outside of that column. Word uses the left of each column.
    if *right_edge >= 0.0 && pos.x.to_pt() >= *right_edge - 0.1 {
        pos.x -= Abs::pt(column_width + 2.0 * distance);
    }
    Some(Line {
        pos,
        section: *section,
        multicolumn: *right_edge >= 0.0,
        restart: match restart.as_str() {
            "page" => Restart::Page,
            "section" => Restart::Section,
            _ => Restart::Continuous,
        },
        start: u32::try_from(*start).ok()?,
        count_by: u32::try_from(*count).ok()?.max(1),
        family: family.as_str(),
        size: Abs::pt(*size),
        variant: FontVariant {
            style: if *italic { FontStyle::Italic } else { FontStyle::Normal },
            weight: if *bold { FontWeight::BOLD } else { FontWeight::REGULAR },
            ..FontVariant::default()
        },
    })
}

fn collect<'a>(frame: &'a Frame, origin: Point, lines: &mut Vec<Line<'a>>) {
    for (offset, item) in frame.items() {
        let pos = origin + *offset;
        if let FrameItem::Group(group) = item {
            collect(&group.frame, pos, lines);
        } else if let Some(line) = read_marker(item, pos) {
            lines.push(line);
        }
    }
}

#[derive(Default)]
struct Counter {
    previous_page: Option<usize>,
    previous_section: Option<i64>,
    next: u32,
}

impl Counter {
    fn step(&mut self, page: usize, line: &Line) -> Option<u32> {
        let reset = self.previous_page.is_none() || match line.restart {
            Restart::Page => self.previous_page != Some(page),
            Restart::Section => self.previous_section != Some(line.section),
            Restart::Continuous => false,
        };
        if reset {
            self.next = line.start;
        }
        self.previous_page = Some(page);
        self.previous_section = Some(line.section);
        let number = self.next;
        self.next = self.next.saturating_add(1);
        (number % line.count_by == 0).then_some(number)
    }
}

fn label(world: &dyn World, line: &Line, number: u32) -> Option<TextItem> {
    let family = line.family.to_lowercase();
    let font = world.book().select(&family, line.variant)
        .or_else(|| world.book().select("libertinus serif", line.variant))
        .and_then(|index| world.font(index))?
        .instantiate(line.variant, line.size, &FontVariations::default());
    let text = number.to_string();
    let glyphs = text.chars().enumerate().map(|(index, digit)| {
        let id = font.ttf().glyph_index(digit)?.0;
        let index = index as u16;
        Some(Glyph {
            id, x_advance: font.x_advance(id)?,
            y_advance: Em::zero(), x_offset: Em::zero(), y_offset: Em::zero(),
            range: index..index + 1, span: (Span::detached(), 0),
        })
    }).collect::<Option<Vec<_>>>()?;
    Some(TextItem {
        font, size: line.size, fill: Color::BLACK.into(), stroke: None,
        lang: Lang::ENGLISH, region: None, text: text.into(), glyphs,
    })
}

pub(crate) fn render(document: PagedDocument, world: &dyn World) -> PagedDocument {
    let mut counter = Counter::default();
    let mut pages = None;
    for (page_index, page) in document.pages().iter().enumerate() {
        let mut lines = Vec::new();
        collect(&page.frame, Point::zero(), &mut lines);
        if lines.is_empty() {
            continue;
        }
        // On a single-column page the left edge can move around a float;
        // those wrapped lines still follow the vertical reading order.
        lines.sort_by_key(|line| (
            line.section,
            if line.multicolumn { line.pos.x } else { Abs::zero() },
            line.pos.y,
        ));
        let pages: &mut Vec<_> = pages.get_or_insert_with(|| document.pages().to_vec());
        for line in lines {
            if let Some(number) = counter.step(page_index, &line)
                && let Some(text) = label(world, &line, number)
            {
                let pos = Point::new(line.pos.x - text.width(), line.pos.y);
                pages[page_index].frame.push(pos, FrameItem::Text(text));
            }
        }
    }
    match pages {
        Some(pages) => PagedDocument::new(pages.into_iter().collect(), document.info().clone()),
        None => document,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::SharedTypstEnv;
    use roxmltree::Document as Xml;

    #[test]
    fn section_line_number_settings_parse_defaults_and_overrides() {
        let xml = Xml::parse(r#"<w:sectPr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:lnNumType w:start="3" w:countBy="5" w:distance="360" w:restart="newSection"/>
            </w:sectPr>"#).unwrap();
        assert_eq!(Settings::read(Some(xml.root_element())), Some(Settings {
            start: 4, count_by: 5, distance_pt: Some(18.0), restart: Restart::Section,
        }));
        let defaults = Xml::parse(r#"<sectPr xmlns="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <lnNumType/>
            </sectPr>"#).unwrap();
        let settings = Settings::read(Some(defaults.root_element())).unwrap();
        assert_eq!((settings.count_by, settings.start, settings.restart), (1, 1, Restart::Page));
        let zero = Xml::parse(r#"<sectPr xmlns="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <lnNumType xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" w:start="0"/>
            </sectPr>"#).unwrap();
        assert_eq!(Settings::read(Some(zero.root_element())).unwrap().start, 1);
        assert_eq!(Settings::read(None), None);
    }

    #[test]
    fn line_numbers_inherit_normal_and_the_localized_character_style() {
        let xml = r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
            <w:style w:type="paragraph" w:default="1" w:styleId="Default">
                <w:rPr><w:rFonts w:ascii="Courier New"/><w:sz w:val="24"/></w:rPr>
            </w:style>
            <w:style w:type="character" w:styleId="Zeilennummer">
                <w:name w:val="line number"/><w:rPr><w:b/></w:rPr>
            </w:style>
            </w:styles>"#;
        let styles = StyleResolver::new(&[("word/styles.xml".into(), xml.as_bytes().to_vec())].into());
        let rpr = styles.line_number_rpr();
        assert_eq!(rpr.font, "Courier New");
        assert_eq!(rpr.size_pt, 12.0);
        assert!(rpr.bold);
    }

    #[test]
    fn line_number_counter_obeys_page_and_section_restarts() {
        let mut counter = Counter::default();
        let mut line = Line {
            pos: Point::zero(), section: 0, multicolumn: false, restart: Restart::Continuous,
            start: 3, count_by: 2, family: "", size: Abs::pt(12.0),
            variant: FontVariant::default(),
        };
        assert_eq!(counter.step(0, &line), None);
        assert_eq!(counter.step(1, &line), Some(4));
        line.section = 1;
        line.restart = Restart::Section;
        line.start = 8;
        assert_eq!(counter.step(1, &line), Some(8));
        assert_eq!(counter.step(2, &line), None);
        line.restart = Restart::Page;
        assert_eq!(counter.step(3, &line), Some(8));
    }

    #[test]
    fn line_numbers_are_drawn_on_wrapped_lines_without_changing_page_count() {
        let env = SharedTypstEnv::init();
        let rules = Settings {
            count_by: 2, start: 1, distance_pt: Some(18.0), restart: Restart::Page,
        }.typst_style(0, 48.0, 114.0, 114.0, 1, &StyleResolver::new(&Default::default())).preamble;
        let body = "One two three four five six seven eight nine ten eleven twelve thirteen fourteen.";
        let plain = format!("#set page(width: 210pt, height: 140pt, margin: 48pt)\n#par()[{body}]");
        let numbered = format!("#set page(width: 210pt, height: 140pt, margin: 48pt)\n#[{rules}; #par()[{body}]]");
        let layout = |source| env.compile_to_document(source, Default::default(), &[], 15, 17.85).unwrap();
        let document = layout(numbered);
        assert_eq!(document.pages().len(), layout(plain).pages().len());
        let labels: Vec<_> = document.pages().iter().flat_map(|page| page.frame.items()).filter_map(|(pos, item)| {
            match item {
                FrameItem::Text(text) if pos.x.to_pt() < 48.0 => Some((pos.x + text.width(), text.text.as_str())),
                _ => None,
            }
        }).collect();
        assert!(labels.contains(&(Abs::pt(30.0), "2")), "{labels:?}");
    }

    #[test]
    fn line_numbers_do_not_duplicate_on_inline_boxes_and_math_equations() {
        let env = SharedTypstEnv::init();
        let rules = Settings {
            count_by: 1, start: 1, distance_pt: Some(18.0), restart: Restart::Page,
        }.typst_style(0, 48.0, 260.0, 260.0, 1, &StyleResolver::new(&Default::default())).preamble;
        let font = crate::world::TEST_PORTABLE_FONT;
        let source = format!(
            "#set page(width: 440pt, height: 220pt, margin: 48pt)\n\
             #set text(font: {font}, size: 10pt)\n\
             #[{rules};\n\
             #par()[First line with #box[$frac(a + b, c + d)$] inline math.]\n\
             #par()[Second line with #box[#text(size: 10pt)[boxed text]] and $log(U / r)$.]\n\
             #par()[Third plain line.]]"
        );
        let document = env.compile_to_document(source, Default::default(), &[], 15, 17.85).unwrap();
        let mut labels: Vec<(f64, String)> = document.pages().iter()
            .flat_map(|page| page.frame.items())
            .filter_map(|(pos, item)| match item {
                FrameItem::Text(text) if pos.x.to_pt() < 48.0 => Some((pos.y.to_pt(), text.text.to_string())),
                _ => None,
            })
            .collect();
        labels.sort_by(|a, b| a.0.total_cmp(&b.0));
        let texts: Vec<&str> = labels.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(texts, vec!["1", "2", "3"], "unexpected duplicate line numbers: {labels:?}");
    }
}
