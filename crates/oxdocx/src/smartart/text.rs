//! Text from a saved diagram. Office stores the resolved paragraph and run properties
//! separately from the text rectangle.
use super::{A_NS, Box2, EMU, child_ns, escape_xml, is_ns, number};
use crate::metrics::{
    FontMetrics, find_font_file_or_open, get_font_metrics, normalize_font_name,
    read_metrics_from_bytes,
};
use crate::styles::Theme;
use roxmltree::Node;
use std::collections::HashMap;
use std::fmt::Write;
use std::rc::Rc;
use ttf_parser::{Face, Tag};

mod dates;

use super::paint::{Color, color};

// Word's saved diagrams use quarter-point advances when font hinting affects
// glyph widths. Keep design advances as well for positioning the next word.
pub(super) const GRID_PT: f64 = 0.25;
pub(super) const ANCHOR_STEP_PT: f64 = GRID_PT / 10.0;
const UNHINTED_GRID_PT: f64 = 0.12;

fn snap(value: f64) -> f64 {
    (value / GRID_PT).round() * GRID_PT
}

fn glyph_advance(face: &Face, c: char) -> Option<f64> {
    let width = face.glyph_hor_advance(face.glyph_index(c)?)?;
    Some(f64::from(width) / f64::from(face.units_per_em()))
}

fn pdf_glyph_width(width: f64) -> f64 {
    // Word rounds a fixed-point width before writing whole thousandths of an em.
    ((width * 32_000.0).round() / 32.0).round()
}

struct LabelFont {
    family: String,
    data: Option<Vec<u8>>,
    metrics: FontMetrics,
    exact: bool,
    hinted: bool,
}

impl LabelFont {
    fn load(name: &str, bold: bool, italic: bool) -> Self {
        // SmartArt can use the actual theme face even when the main text flow
        // maps that family to a substitute for pagination compatibility.
        let exact = find_font_file_or_open(&name.to_ascii_lowercase(), bold, italic)
            .filter(|(_, substitute)| substitute.is_none());
        let face_matches = exact.is_some();
        let (family, path) = if let Some((path, _)) = exact {
            (name.to_owned(), Some(path))
        } else {
            let family = normalize_font_name(Some(name));
            let face = find_font_file_or_open(&family.to_ascii_lowercase(), bold, italic);
            match face {
                Some((path, substitute)) => (substitute.unwrap_or(family), Some(path)),
                None => (family, None),
            }
        };
        let data = path.and_then(|path| std::fs::read(path).ok());
        let metrics = data
            .as_deref()
            .and_then(|bytes| read_metrics_from_bytes(bytes, &family, &family))
            .unwrap_or_else(|| get_font_metrics(Some(name), bold, italic));
        let hinted = face_matches
            && data
                .as_deref()
                .and_then(|bytes| Face::parse(bytes, 0).ok())
                .and_then(|face| face.raw_face().table(Tag::from_bytes(b"head")))
                .and_then(|head| head.get(17))
                .is_some_and(|flags| flags & (1 << 4) != 0);
        Self {
            family,
            data,
            metrics,
            exact: face_matches,
            hinted,
        }
    }
}

type FontCache = HashMap<(String, bool, bool), Rc<LabelFont>>;

struct Run<'a> {
    text: &'a str,
    size: f64,
    font: Rc<LabelFont>,
    color: Color,
    bold: bool,
    italic: bool,
    spacing: f64,
    kern: bool,
    baseline_shift: f64,
}

impl<'a> Run<'a> {
    fn new(
        text: &'a str,
        props: [Option<Node>; 3],
        theme: &Theme,
        base_font: &str,
        base_color: Color,
        scale: f64,
        fonts: &mut FontCache,
    ) -> Self {
        let attr = |key| props.iter().flatten().find_map(|p| p.attribute(key));
        let face = props
            .iter()
            .flatten()
            .find_map(|p| child_ns(*p, A_NS, "latin")?.attribute("typeface"));
        let font = match face {
            Some("+mj-lt") => &theme.major_latin,
            Some("+mn-lt") => &theme.minor_latin,
            Some(font) if !font.is_empty() => font,
            _ => base_font,
        };
        let raw_size = attr("sz")
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .map(|size| size / 100.0)
            .unwrap_or(11.0)
            .clamp(1.0, 400.0)
            * scale;
        let baseline_pct = attr("baseline")
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(0);
        let (size, baseline_shift) = if baseline_pct.abs() >= 1_000 {
            let frac = (f64::from(baseline_pct) / 100_000.0).clamp(-0.85, 0.85);
            ((raw_size * 0.66).max(1.0), -raw_size * frac)
        } else {
            (raw_size, 0.0)
        };
        let bold = matches!(attr("b"), Some("1" | "true"));
        let italic = matches!(attr("i"), Some("1" | "true"));
        let font = Rc::clone(
            fonts
                .entry((font.to_owned(), bold, italic))
                .or_insert_with(|| Rc::new(LabelFont::load(font, bold, italic))),
        );
        let color = props
            .iter()
            .flatten()
            .find_map(|p| child_ns(*p, A_NS, "solidFill").and_then(|f| color(f, theme, None)))
            .unwrap_or(base_color);
        Self {
            text,
            size,
            font,
            color,
            bold,
            italic,
            spacing: attr("spc").and_then(|s| s.parse::<i32>().ok()).unwrap_or(0) as f64 / 100.0,
            kern: attr("kern")
                .and_then(|s| s.parse::<u32>().ok())
                .is_none_or(|threshold| size * 100.0 >= f64::from(threshold)),
            baseline_shift,
        }
    }

    fn width(&self, text: &str, face: Option<&Face>) -> (f64, f64, bool) {
        // Use glyph advances for simple text. Leave joined and reordered
        // scripts to SVG shaping rather than fitting their individual letters.
        let hinted = self.font.hinted
            && text.chars().all(|c| {
                c.is_ascii() || matches!(c, '\u{a0}'..='\u{024f}' | '\u{0400}'..='\u{052f}')
            });
        let advance = |c| {
            let fallback = if c == ' ' { 0.25 } else { 0.53 };
            face.and_then(|f| glyph_advance(f, c)).unwrap_or(fallback)
        };
        let mut design = 0.0;
        let mut fitted = 0.0;
        for c in text.chars() {
            let width = self.size * advance(c);
            design += width + self.spacing;
            fitted += if hinted { snap(width) } else { width } + self.spacing;
        }
        (design, fitted, hinted)
    }
}

#[derive(Default)]
struct Line<'a> {
    runs: Vec<(usize, &'a str)>,
    advance: f64,
    width: f64,
    leading: f64,
    leading_advance: f64,
    hinted: bool,
    break_run: Option<usize>,
    wrap_space: f64,
}

struct GlyphPositions {
    nominal: Vec<f64>,
    larger_font: Option<(f64, Vec<f64>)>,
}

fn write_glyph_positions(svg: &mut String, attribute: &str, offsets: &[f64]) {
    let _ = write!(svg, r#" {attribute}=""#);
    for x in offsets {
        let _ = write!(svg, "{x:.6} ");
    }
    svg.push('"');
}

impl<'a> Line<'a> {
    fn add(&mut self, index: usize, text: &'a str, (advance, width, hinted): (f64, f64, bool)) {
        self.runs.push((index, text));
        self.advance += advance;
        self.width += width;
        self.hinted |= hinted;
    }

    fn append(&mut self, mut other: Self) {
        self.runs.append(&mut other.runs);
        self.advance += other.advance;
        self.hinted |= other.hinted;
    }

    fn year_offsets(&self, runs: &[Run]) -> Option<Vec<f64>> {
        let [(index, text)] = self.runs.as_slice() else {
            return None;
        };
        let [b'(', first, second, third, last, b')'] = text.as_bytes() else {
            return None;
        };
        let run = &runs[*index];
        if ![first, second, third, last]
            .into_iter()
            .all(u8::is_ascii_digit)
            || !run.font.hinted
            || run.kern
            || run.spacing != 0.0
        {
            return None;
        }
        let face = Face::parse(run.font.data.as_deref()?, 0).ok()?;
        let opening_width = glyph_advance(&face, '(')?;
        let digit_width = glyph_advance(&face, '0')?;
        if glyph_advance(&face, ')') != Some(opening_width)
            || !(b'1'..=b'9')
                .all(|digit| glyph_advance(&face, char::from(digit)) == Some(digit_width))
        {
            return None;
        }
        let fitted_opening = snap(opening_width * run.size);
        let fitted_digit = snap(digit_width * run.size);
        if fitted_opening <= 0.0 || fitted_digit <= 0.0 {
            return None;
        }
        let pdf_opening = pdf_glyph_width(opening_width) * run.size / 1000.0;
        let pdf_digit = pdf_glyph_width(digit_width) * run.size / 1000.0;
        let (first_digit, digit_step, closing_adjustment) = if third == last {
            // In Word's saved timeline PDF, a repeated final digit pair uses
            // shared character spacing and restores the advance before ')'.
            let spacing = fitted_opening - pdf_opening;
            (fitted_opening, pdf_digit + spacing, -spacing)
        } else {
            // The first digit absorbs the difference from the opening advance.
            (pdf_opening, fitted_digit, 0.0)
        };
        Some(vec![
            0.0,
            first_digit,
            fitted_opening + digit_step,
            fitted_opening + 2.0 * digit_step,
            fitted_opening + 3.0 * digit_step,
            fitted_opening + 4.0 * digit_step + closing_adjustment,
        ])
    }

    fn glyph_offsets(&self, runs: &[Run], first_line: bool) -> Option<GlyphPositions> {
        if !self
            .runs
            .iter()
            .any(|(_, text)| text.chars().any(char::is_alphabetic))
        {
            return Some(GlyphPositions {
                nominal: self.year_offsets(runs)?,
                larger_font: None,
            });
        }

        struct Glyph {
            run: usize,
            x: f64,
            width: f64,
        }

        let mut glyphs = Vec::new();
        let mut previous = None;
        let mut face = None;
        let mut design_x = self.leading_advance;
        let mut x = 0.0;
        let mut gap_end = None;
        let space_reduction = 2.0 * GRID_PT;
        for &(index, text) in &self.runs {
            let run = &runs[index];
            if !run.font.hinted || run.kern || run.spacing != 0.0 {
                return None;
            }
            if previous != Some(index) {
                face = Some(Face::parse(run.font.data.as_deref()?, 0).ok()?);
                previous = Some(index);
            }
            for c in text.chars() {
                // Absolute character positions split SVG shaping chunks. Use
                // them only for unkerned text with independent glyphs.
                if !(c.is_ascii_graphic()
                    || c == ' '
                    || matches!(c, '\u{a0}'..='\u{024f}' | '\u{0400}'..='\u{052f}'))
                {
                    return None;
                }
                if c != ' '
                    && let Some(end) = gap_end.take()
                {
                    x = (snap(design_x) - self.leading).max(end);
                }
                let width = glyph_advance(face.as_ref()?, c)?;
                let advance = snap(width * run.size);
                if advance <= 0.0 {
                    return None;
                }
                glyphs.push(Glyph {
                    run: index,
                    x,
                    width,
                });
                if c == ' ' {
                    // Preserve a visible gap when the fitted glyphs use more
                    // of the word spacing than the outline widths do.
                    gap_end = Some(gap_end.unwrap_or(x) + (advance - space_reduction).max(GRID_PT));
                }
                x += advance;
                design_x += width * run.size;
            }
        }

        if self.wrap_space > space_reduction
            && let [.., previous, last] = glyphs.as_mut_slice()
        {
            // Reserve the break space using the same limit as an interior gap.
            let right = snap(design_x + self.wrap_space) - self.leading - space_reduction;
            let overflow = (x - right).max(0.0);
            last.x = (last.x - overflow).max(previous.x + GRID_PT);
        }

        let pdf_offsets = |size_increase: f64| {
            let mut position = 0.0;
            let mut pending = 0.0_f64;
            let mut offsets = Vec::with_capacity(glyphs.len());
            offsets.push(position);
            for (glyph, next) in glyphs.iter().zip(glyphs.iter().skip(1)) {
                if glyph.run == next.run {
                    // Carry small spacing adjustments to the next glyph,
                    // as in the PDF text array.
                    let size = runs[glyph.run].size + size_increase;
                    let width = pdf_glyph_width(glyph.width);
                    pending += width - (next.x - glyph.x) * 1000.0 / size;
                    let adjustment = if pending.abs() < 2.5 {
                        0.0
                    } else {
                        let units = (pending + 0.5).trunc();
                        pending = 0.0;
                        units
                    };
                    position += (width - adjustment) * size / 1000.0;
                } else {
                    position = next.x;
                    pending = 0.0;
                }
                offsets.push(position);
            }
            offsets
        };
        let run = glyphs.first()?.run;
        // The first soft-wrapped line can use a font one PDF position step
        // larger. The page renderer selects the advances from its baseline.
        let larger_font =
            (first_line && self.wrap_space > 0.0 && glyphs.iter().all(|glyph| glyph.run == run))
                .then(|| (runs[run].size, pdf_offsets(ANCHOR_STEP_PT)));
        Some(GlyphPositions {
            nominal: pdf_offsets(0.0),
            larger_font,
        })
    }

    fn unhinted_width(&self, runs: &[Run]) -> Option<f64> {
        if self.hinted || self.runs.is_empty() {
            return None;
        }

        // Simple, unkerned text in an exact outline face can use the same
        // device advances as Word. Let SVG shape the remaining text.
        let mut width = 0.0;
        let mut previous = None;
        let mut face = None;
        for &(index, text) in &self.runs {
            let run = &runs[index];
            if !run.font.exact || run.kern || !text.is_ascii() {
                return None;
            }
            if previous != Some(index) {
                face = Some(Face::parse(run.font.data.as_deref()?, 0).ok()?);
                previous = Some(index);
            }
            let face = face.as_ref()?;
            let size = run.size / f64::from(face.units_per_em());
            for c in text.chars() {
                let advance = f64::from(face.glyph_hor_advance(face.glyph_index(c)?)?) * size;
                width += (advance / UNHINTED_GRID_PT).round() * UNHINTED_GRID_PT + run.spacing;
            }
        }
        Some(width)
    }

    fn metrics(&self, runs: &[Run], end: &Run) -> (f64, f64) {
        let metrics = |run: &Run| {
            let metrics = &run.font.metrics;
            let descent = if self.hinted {
                metrics.descent_ratio
            } else {
                metrics.win_descent_ratio
            };
            (
                metrics.word_single_ratio * run.size,
                descent.abs() * run.size,
            )
        };
        if self.runs.is_empty() {
            return metrics(self.break_run.map_or(end, |index| &runs[index]));
        }
        self.runs
            .iter()
            .map(|(index, _)| metrics(&runs[*index]))
            .fold(
                (0.0_f64, 0.0_f64),
                |(max_height, max_depth), (height, depth)| {
                    (max_height.max(height), max_depth.max(depth))
                },
            )
    }
}

struct Lines<'a> {
    completed: Vec<Line<'a>>,
    line: Line<'a>,
    word: Line<'a>,
    gap: Line<'a>,
    width: f64,
    indent: f64,
    wrap: bool,
}

impl<'a> Lines<'a> {
    fn flush_word(&mut self) {
        if self.word.runs.is_empty() {
            return;
        }
        let word = std::mem::take(&mut self.word);
        let advance = self.line.advance + self.gap.advance;
        let hinted = self.line.hinted || word.hinted;
        let start = if hinted { snap(advance) } else { advance };
        let width = start + word.width;
        let indent = if self.completed.is_empty() {
            self.indent
        } else {
            0.0
        };
        if self.wrap && !self.line.runs.is_empty() && width > self.width - indent {
            self.line.wrap_space = self.gap.advance;
            self.completed.push(std::mem::replace(&mut self.line, word));
            self.gap = Line::default();
        } else {
            let gap = std::mem::take(&mut self.gap);
            if self.line.runs.is_empty() {
                // The SVG text renderer trims the first whitespace. Include
                // its advance explicitly so Word's paragraph inset survives.
                self.line.leading = start;
                self.line.leading_advance = gap.advance;
                self.line.advance = gap.advance;
            } else {
                self.line.append(gap);
            }
            self.line.append(word);
            self.line.width = width;
        }
    }

    fn break_line(&mut self, break_run: Option<usize>) {
        self.flush_word();
        self.gap = Line::default();
        self.line.break_run = break_run;
        self.completed.push(std::mem::take(&mut self.line));
    }
}

fn breaking_space(c: char) -> bool {
    c.is_whitespace() && !matches!(c, '\u{a0}' | '\u{2007}' | '\u{202f}')
}

fn wrap_lines<'a>(runs: &[Run<'a>], width: f64, indent: f64, wrap: bool) -> Vec<Line<'a>> {
    let mut lines = Lines {
        completed: Vec::new(),
        line: Line::default(),
        word: Line::default(),
        gap: Line::default(),
        width,
        indent,
        wrap,
    };
    for (index, run) in runs.iter().enumerate() {
        let face = run
            .font
            .data
            .as_deref()
            .and_then(|bytes| Face::parse(bytes, 0).ok());
        for part in run.text.split_inclusive('\n') {
            let text = part.strip_suffix('\n').unwrap_or(part);
            for token in text.split_inclusive(breaking_space) {
                let word = token.trim_end_matches(breaking_space);
                let space = &token[word.len()..];
                if !word.is_empty() {
                    lines.word.add(index, word, run.width(word, face.as_ref()));
                }
                if !space.is_empty() {
                    lines.flush_word();
                    lines.gap.add(index, space, run.width(space, face.as_ref()));
                }
            }
            if text.len() != part.len() {
                lines.break_line(Some(index));
            }
        }
    }
    lines.break_line(None);
    lines.completed
}

fn spacing(p: [Option<Node>; 2], which: &str, natural: f64, default: f64) -> f64 {
    let Some(spacing) = p
        .into_iter()
        .flatten()
        .find_map(|p| child_ns(p, A_NS, which))
    else {
        return default;
    };
    if let Some(points) = child_ns(spacing, A_NS, "spcPts").and_then(|n| number(n, "val")) {
        return points.max(0.0) / 100.0;
    }
    child_ns(spacing, A_NS, "spcPct")
        .and_then(|n| number(n, "val"))
        .map_or(default, |pct| natural * pct.max(0.0) / 100_000.0)
}

fn inset(b: Box2, props: Option<Node>) -> Box2 {
    let padding = |key, default| {
        props
            .and_then(|p| number(p, key))
            .map_or(default, |n| n / EMU)
    };
    let l = padding("lIns", 7.2);
    let r = padding("rIns", 7.2);
    let t = padding("tIns", 3.6);
    let bottom = padding("bIns", 3.6);
    Box2 {
        x: b.x + l,
        y: b.y + t,
        w: b.w - l - r,
        h: b.h - t - bottom,
    }
}

fn format_autonum(kind: &str, value: u32) -> String {
    let roman = |mut n: u32, upper: bool| -> String {
        let table = [
            (1000, "M"), (900, "CM"), (500, "D"), (400, "CD"),
            (100, "C"), (90, "XC"), (50, "L"), (40, "XL"),
            (10, "X"), (9, "IX"), (5, "V"), (4, "IV"), (1, "I"),
        ];
        let mut s = String::new();
        for (v, sym) in table {
            while n >= v {
                s.push_str(sym);
                n -= v;
            }
        }
        if upper { s } else { s.to_ascii_lowercase() }
    };
    let alpha = |n: u32, upper: bool| -> String {
        let base = if upper { b'A' } else { b'a' };
        let ch = (base + ((n.saturating_sub(1)) % 26) as u8) as char;
        ch.to_string()
    };
    match kind {
        "arabicParenR" => format!("{value})"),
        "arabicParenBoth" => format!("({value})"),
        "arabicPlain" => format!("{value}"),
        "alphaLcPeriod" => format!("{}.", alpha(value, false)),
        "alphaLcParenR" => format!("{})", alpha(value, false)),
        "alphaUcPeriod" => format!("{}.", alpha(value, true)),
        "alphaUcParenR" => format!("{})", alpha(value, true)),
        "romanLcPeriod" => format!("{}.", roman(value, false)),
        "romanUcPeriod" => format!("{}.", roman(value, true)),
        _ => format!("{value}."),
    }
}

struct Bullet {
    text: String,
    numbered: bool,
    size: f64,
    font: Rc<LabelFont>,
    color: Color,
    width: f64,
    space_width: f64,
}

fn resolve_bullet(
    props: Option<Node>,
    defaults: Option<Node>,
    first_run: Option<&Run>,
    level: u8,
    auto_counters: &mut [u32; 9],
    theme: &Theme,
    scale: f64,
    fonts: &mut FontCache,
) -> Option<Bullet> {
    let first = first_run?;
    if props.and_then(|p| child_ns(p, A_NS, "buNone")).is_some() {
        return None;
    }
    let lookup = |tag: &str| {
        props
            .and_then(|p| child_ns(p, A_NS, tag))
            .or_else(|| {
                if defaults.and_then(|d| child_ns(d, A_NS, "buNone")).is_some() {
                    None
                } else {
                    defaults.and_then(|d| child_ns(d, A_NS, tag))
                }
            })
    };
    let bu_font_name = lookup("buFont").and_then(|n| n.attribute("typeface"));
    let (text, numbered) = if let Some(ch_node) = lookup("buChar") {
        let raw = ch_node.attribute("char")?;
        let Some(first_ch) = raw.chars().next() else {
            return None;
        };
        let mut single = [0u8; 4];
        let single_str = first_ch.encode_utf8(&mut single);
        (crate::numbering::clean_bullet(single_str, bu_font_name), false)
    } else if let Some(auto_node) = lookup("buAutoNum") {
        let kind = auto_node.attribute("type").unwrap_or("arabicPeriod");
        let start = auto_node
            .attribute("startAt")
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(1);
        let slot = &mut auto_counters[level.min(8) as usize];
        if *slot == 0 {
            *slot = start;
        } else {
            *slot += 1;
        }
        (format_autonum(kind, *slot), true)
    } else {
        return None;
    };
    let size = if let Some(pts) = lookup("buSzPts")
        .and_then(|n| number(n, "val"))
        .filter(|&v| v > 0.0)
    {
        (pts / 100.0).clamp(1.0, 400.0) * scale
    } else if let Some(pct) = lookup("buSzPct")
        .and_then(|n| number(n, "val"))
        .filter(|&v| v > 0.0)
    {
        (first.size * (pct / 100_000.0).clamp(0.25, 4.0)).clamp(1.0, 400.0)
    } else {
        first.size
    };
    let color = lookup("buClr")
        .and_then(|c| color(c, theme, None))
        .unwrap_or(first.color);
    let font = match bu_font_name {
        Some(name)
            if !name.is_empty()
                && !name.starts_with('+')
                && !name.to_ascii_lowercase().contains("wingding")
                && !name.to_ascii_lowercase().contains("webding")
                && !name.eq_ignore_ascii_case("symbol") =>
        {
            Rc::clone(
                fonts
                    .entry((name.to_owned(), false, false))
                    .or_insert_with(|| Rc::new(LabelFont::load(name, false, false))),
            )
        }
        _ => Rc::clone(&first.font),
    };
    let face = font
        .data
        .as_deref()
        .and_then(|bytes| Face::parse(bytes, 0).ok());
    let measure = |s: &str| -> f64 {
        s.chars()
            .map(|c| {
                let fallback = if c == ' ' { 0.25 } else { 0.45 };
                size * face.as_ref().and_then(|f| glyph_advance(f, c)).unwrap_or(fallback)
            })
            .sum()
    };
    let width = measure(&text);
    let space_width = measure(" ");
    Some(Bullet {
        text,
        numbered,
        size,
        font,
        color,
        width,
        space_width,
    })
}

pub(super) fn render(
    svg: &mut String,
    body: Node,
    b: Box2,
    font_ref: Option<Node>,
    theme: &Theme,
    shape_fill: Option<Color>,
    fallback_tx_color: Option<Color>,
) {
    let body_props = child_ns(body, A_NS, "bodyPr");
    let body_attr = |key| body_props.and_then(|node| node.attribute(key));
    let (scale, reduction) = crate::xml_util::drawing_text_scale(body_props);
    let base_font = match font_ref.and_then(|n| n.attribute("idx")) {
        Some("major") => theme.major_latin.as_str(),
        _ => theme.minor_latin.as_str(),
    };
    let mut base_color = font_ref
        .and_then(|p| color(p, theme, None))
        .unwrap_or(Color::BLACK);
    // В SmartArt quickStyle часто оставляет в <dsp:style><a:fontRef> светлый цвет (lt1),
    // а colors*.xml (<dgm:txFillClrLst>) перекрывает его на dk1 для фигур с белой заливкой (lt1).
    // Если цвет шрифта из fontRef сливается с непрозрачной заливкой фигуры, применяем цвет из colors*.xml
    // или контрастный цвет темы.
    if let Some(bg) = shape_fill.filter(|c| c.alpha > 0.5) {
        if (base_color.luminance() - bg.luminance()).abs() < 0.10 {
            if let Some(tx_col) = fallback_tx_color
                .filter(|c| (c.luminance() - bg.luminance()).abs() >= 0.15)
            {
                base_color = tx_col;
            } else {
                let key = if bg.luminance() > 0.5 { "dk1" } else { "lt1" };
                base_color = theme
                    .colors
                    .get(key)
                    .and_then(|h| Color::from_hex(h))
                    .unwrap_or(Color::BLACK);
            }
        }
    }
    let frame_width = b.w;
    let b = inset(b, body_props);
    if b.w <= 0.0 || b.h <= 0.0 {
        return;
    }
    let wrap = body_attr("wrap") != Some("none");
    let include_outer_spacing = matches!(body_attr("spcFirstLastPara"), Some("1" | "true"));
    let list = child_ns(body, A_NS, "lstStyle");
    let paras: Vec<_> = body.children().filter(|p| is_ns(*p, A_NS, "p")).collect();
    let mut fonts = HashMap::new();
    let mut auto_counters = [0u32; 9];
    let mut y = 0.0;
    let mut hinted_block = false;
    let mut labels = String::new();
    let rotate = body_props.and_then(|p| number(p, "rot")).unwrap_or(0.0) / 60_000.0;
    for (paragraph_index, p) in paras.iter().enumerate() {
        let props = child_ns(*p, A_NS, "pPr");
        let level = props
            .and_then(|p| p.attribute("lvl"))
            .and_then(|s| s.parse::<u8>().ok())
            .unwrap_or(0);
        let defaults =
            list.and_then(|list| child_ns(list, A_NS, &format!("lvl{}pPr", level.min(8) + 1)));
        let pr = |key| {
            props
                .and_then(|p| p.attribute(key))
                .or_else(|| defaults.and_then(|p| p.attribute(key)))
        };
        let default_run = props.and_then(|p| child_ns(p, A_NS, "defRPr"));
        let list_run = defaults.and_then(|p| child_ns(p, A_NS, "defRPr"));
        let mut runs = Vec::new();
        for r in p.children() {
            let text = if is_ns(r, A_NS, "br") {
                Some("\n")
            } else if is_ns(r, A_NS, "r") || is_ns(r, A_NS, "fld") {
                child_ns(r, A_NS, "t").and_then(|t| t.text())
            } else {
                None
            };
            if let Some(text) = text {
                runs.push(Run::new(
                    text,
                    [child_ns(r, A_NS, "rPr"), default_run, list_run],
                    theme,
                    base_font,
                    base_color,
                    scale,
                    &mut fonts,
                ));
            }
        }
        let end = Run::new(
            "",
            [child_ns(*p, A_NS, "endParaRPr"), default_run, list_run],
            theme,
            base_font,
            base_color,
            scale,
            &mut fonts,
        );
        let has_visible_text = runs.iter().any(|r| !r.text.is_empty());
        let bullet = if has_visible_text {
            resolve_bullet(
                props,
                defaults,
                runs.first(),
                level,
                &mut auto_counters,
                theme,
                scale,
                &mut fonts,
            )
        } else {
            None
        };
        let align = match pr("algn") {
            Some("ctr") => "middle",
            Some("r") => "end",
            _ => "start",
        };
        let dates = if align == "start" && rotate == 0.0 && bullet.is_none() {
            dates::MonthDates::from_runs(&runs)
        } else {
            None
        };
        let margin = |key| pr(key).and_then(|n| n.parse::<i32>().ok()).unwrap_or(0) as f64 / EMU;
        let left = b.x + margin("marL");
        let right = b.x + b.w - margin("marR");
        let indent = margin("indent");
        let (first_indent, separate_bullet_x) = if let Some(ref bu) = bullet {
            if align == "start" {
                if indent < 0.0 {
                    let gap = if bu.numbered { 0.5 } else { 0.0 };
                    let text_indent = (indent + bu.width + gap).max(0.0);
                    (text_indent, Some(left + indent))
                } else {
                    (indent + bu.width + 2.0, Some(left + indent))
                }
            } else {
                (indent, None)
            }
        } else {
            (indent, None)
        };
        let inline_bullet = bullet.as_ref().filter(|_| separate_bullet_x.is_none());
        let inline_bullet_needs_space = inline_bullet.is_some_and(|bu| bu.numbered)
            && !runs
                .first()
                .is_some_and(|r| r.text.starts_with(' ') || r.text.starts_with('\u{a0}'));
        let inline_bullet_advance = inline_bullet.map_or(0.0, |bu| {
            bu.width + if inline_bullet_needs_space { bu.space_width } else { 0.0 }
        });
        let lines = wrap_lines(&runs, right - left, first_indent + inline_bullet_advance, wrap);
        let metrics: Vec<_> = lines.iter().map(|line| line.metrics(&runs, &end)).collect();
        let natural = metrics
            .iter()
            .map(|&(height, _)| height)
            .fold(0.0, f64::max);
        let paragraph_props = [props, defaults];
        if paragraph_index > 0 || include_outer_spacing {
            y += spacing(paragraph_props, "spcBef", natural, 0.0);
        }
        for (i, (line, (natural, descent))) in lines.iter().zip(metrics).enumerate() {
            hinted_block |= line.hinted;
            let requested_pitch = spacing(paragraph_props, "lnSpc", natural, natural) * reduction;
            let unhinted_width = line.unhinted_width(&runs);
            let (top, pitch, depth) = if line.hinted {
                // Round line advances on the same grid as the glyph positions.
                // Keep paragraph spacing fractional until placing the line.
                let top = (y / GRID_PT).floor() * GRID_PT;
                let pitch = snap(requested_pitch);
                let depth = descent * (requested_pitch / natural).min(1.0);
                (top, pitch, depth)
            } else if unhinted_width.is_some() {
                let pitch = (requested_pitch / UNHINTED_GRID_PT).round() * UNHINTED_GRID_PT;
                (y, pitch, descent)
            } else {
                (y, requested_pitch, descent)
            };
            let x0 = left + if i == 0 { first_indent } else { 0.0 };
            let mut layout_offset = None;
            let (mut x, text_align) = if line.hinted {
                let available = right - x0;
                let room = available - line.width;
                if align == "middle" && rotate == 0.0 && !(i == 0 && inline_bullet.is_some()) {
                    // The page renderer can place a centered line in whole layout
                    // pixels. A clipped wrap space consumes the remaining room.
                    let room = if wrap && room < line.wrap_space {
                        0.0
                    } else {
                        snap(available) - snap(line.width)
                    };
                    let offset = (room / (2.0 * GRID_PT)).floor() * GRID_PT;
                    let offset = if wrap { offset.max(0.0) } else { offset };
                    layout_offset = Some(offset + line.leading);
                }
                let room = if wrap { room.max(0.0) } else { room };
                let x = match align {
                    "middle" => x0 + room * 0.5,
                    "end" => x0 + room,
                    _ => x0,
                };
                (x + line.leading, "start")
            } else if let Some(width) = unhinted_width {
                let width = width + line.leading;
                let x = match align {
                    "middle" => {
                        let half = (width / (2.0 * UNHINTED_GRID_PT) + 1e-9).floor();
                        (x0 + right) * 0.5 - half * UNHINTED_GRID_PT
                    }
                    "end" => right - width,
                    _ => x0,
                };
                (x + line.leading, "start")
            } else {
                let x = match align {
                    "middle" => (x0 + right + line.leading) / 2.0,
                    "end" => right,
                    _ => x0 + line.leading,
                };
                (x, align)
            };
            if i == 0 && inline_bullet.is_some() && text_align == "start" {
                match align {
                    "middle" => x -= inline_bullet_advance * 0.5,
                    "end" => x -= inline_bullet_advance,
                    _ => {}
                }
            }
            if !line.runs.is_empty() {
                let baseline = top + (pitch - depth).max(0.0);
                if i == 0
                    && let (Some(bu), Some(x_bu)) = (bullet.as_ref(), separate_bullet_x)
                {
                    let font = crate::wmf::svg_font_family_stack_with_defaults(
                        &bu.font.family,
                        &["Calibri"],
                    );
                    let fill = bu.color.hex();
                    let _ = write!(
                        labels,
                        r#"<text x="{x_bu:.4}" y="{baseline:.4}" text-anchor="start" font-family="{font}" font-size="{:.4}" fill="{fill}" fill-opacity="{:.6}">{}</text>"#,
                        bu.size,
                        bu.color.alpha,
                        escape_xml(&bu.text),
                    );
                }
                let _ = write!(
                    labels,
                    r#"<text x="{x:.4}" y="{baseline:.4}" text-anchor="{text_align}" xml:space="preserve""#
                );
                if let Some(offset) = layout_offset {
                    let center_x = x0 + frame_width * 0.5;
                    let _ = write!(
                        labels,
                        r#" data-layout-left="{x0:.6}" data-layout-center-x="{center_x:.6}" data-layout-offset="{offset:.6}""#,
                    );
                    if let Some(positions) = line.glyph_offsets(&runs, i == 0) {
                        write_glyph_positions(
                            &mut labels,
                            "data-layout-glyph-x",
                            &positions.nominal,
                        );
                        if let Some((size, adjusted)) = positions.larger_font {
                            let _ = write!(labels, r#" data-layout-glyph-size="{size:.6}""#);
                            write_glyph_positions(
                                &mut labels,
                                "data-layout-glyph-x-adjusted",
                                &adjusted,
                            );
                        }
                    }
                }
                if let Some(offsets) = dates.as_ref().and_then(|dates| dates.offsets(line, &runs)) {
                    write_glyph_positions(&mut labels, "dx", &offsets);
                }
                labels.push('>');
                if i == 0
                    && let Some(bu) = inline_bullet
                {
                    let font = crate::wmf::svg_font_family_stack_with_defaults(
                        &bu.font.family,
                        &["Calibri"],
                    );
                    let fill = bu.color.hex();
                    let sep = if inline_bullet_needs_space { " " } else { "" };
                    let _ = write!(
                        labels,
                        r#"<tspan font-family="{font}" font-size="{:.4}" fill="{fill}" fill-opacity="{:.6}">{}{sep}</tspan>"#,
                        bu.size,
                        bu.color.alpha,
                        escape_xml(&bu.text),
                    );
                }
                let mut previous = None;
                let mut cur_shift = 0.0_f64;
                for &(index, text) in &line.runs {
                    if previous != Some(index) {
                        if previous.is_some() {
                            labels.push_str("</tspan>");
                        }
                        let r = &runs[index];
                        let weight = if r.bold { "bold" } else { "normal" };
                        let style = if r.italic { "italic" } else { "normal" };
                        let font = crate::wmf::svg_font_family_stack_with_defaults(&r.font.family, &["Calibri"]);
                        let kern = if r.kern { "auto" } else { "none" };
                        let fill = r.color.hex();
                        let dy_delta = r.baseline_shift - cur_shift;
                        cur_shift = r.baseline_shift;
                        let dy_attr = if dy_delta.abs() > 1e-3 {
                            format!(r#" dy="{dy_delta:.4}""#)
                        } else {
                            String::new()
                        };
                        let _ = write!(
                            labels,
                            r#"<tspan{dy_attr} font-family="{font}" font-size="{:.4}" font-weight="{weight}" font-style="{style}" style="font-kerning:{kern}" letter-spacing="{:.4}" fill="{fill}" fill-opacity="{:.6}">"#,
                            r.size, r.spacing, r.color.alpha
                        );
                        previous = Some(index);
                    }
                    labels.push_str(&escape_xml(text));
                }
                labels.push_str("</tspan></text>");
            }
            y += pitch;
        }
        if paragraph_index + 1 < paras.len() || include_outer_spacing {
            y += spacing(paragraph_props, "spcAft", natural, 0.0);
        }
    }
    if labels.is_empty() {
        return;
    }
    // Round the full stack to Word's text-coordinate precision once.
    // Rounding an individual baseline does not change the block height.
    let height = if hinted_block {
        (y / ANCHOR_STEP_PT).round() * ANCHOR_STEP_PT
    } else {
        y
    };
    let anchor = match body_attr("anchor") {
        Some("ctr") => 0.5,
        Some("b") => 1.0,
        _ => 0.0,
    };
    let (cx, cy) = b.center();
    let top = b.y + (b.h - height) * anchor;
    let _ = write!(
        svg,
        r#"<g transform="rotate({rotate:.4} {cx:.4} {cy:.4}) translate(0 {top:.4})""#,
    );
    if hinted_block && rotate == 0.0 {
        let _ = write!(
            svg,
            r#" data-layout-top="{top:.4}" data-layout-height="{:.6}" data-layout-center-y="{cy:.6}" data-layout-anchor="{anchor}""#,
            b.h,
        );
    }
    let _ = write!(svg, ">{labels}</g>");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped_text(parts: &[&str], width: f64) -> Vec<(String, f64)> {
        let font = Rc::new(LabelFont {
            family: "Test".into(),
            data: None,
            metrics: FontMetrics::default_tnr(),
            exact: false,
            hinted: false,
        });
        let runs: Vec<_> = parts
            .iter()
            .map(|&text| Run {
                text,
                size: 10.0,
                font: Rc::clone(&font),
                color: Color::BLACK,
                bold: false,
                italic: false,
                spacing: 0.0,
                kern: false,
                baseline_shift: 0.0,
            })
            .collect();
        wrap_lines(&runs, width, 0.0, true)
            .into_iter()
            .map(|line| {
                let text = line.runs.into_iter().map(|(_, text)| text).collect();
                (text, line.leading)
            })
            .collect()
    }

    #[test]
    fn format_changes_inside_a_word_do_not_create_breaks() {
        assert_eq!(
            wrapped_text(&["ABCD ", "xy", "z"], 36.0),
            [("ABCD".into(), 0.0), ("xyz".into(), 0.0)]
        );
    }

    #[test]
    fn forced_breaks_leading_spaces_and_nonbreaking_spaces_are_preserved() {
        assert_eq!(
            wrapped_text(&["  foo bar\u{a0}baz", "\n", "\n", "last  "], 40.0),
            [
                ("foo".into(), 5.0),
                ("bar\u{a0}baz".into(), 0.0),
                ("".into(), 0.0),
                ("last".into(), 0.0),
            ]
        );
    }

    #[test]
    fn centered_character_bullet_omits_added_space_and_number_keeps_separator() {
        let xml = format!(
            r#"<txBody xmlns:a="{A_NS}">
                <a:bodyPr/>
                <a:p>
                    <a:pPr marL="57150" indent="-57150" algn="ctr"><a:buChar char="•"/></a:pPr>
                    <a:r><a:t>Item</a:t></a:r>
                </a:p>
                <a:p>
                    <a:pPr algn="ctr"><a:buAutoNum type="arabicPeriod"/></a:pPr>
                    <a:r><a:t>Item</a:t></a:r>
                </a:p>
            </txBody>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let theme = crate::styles::parse_theme(&HashMap::new());
        let mut svg = String::new();
        render(
            &mut svg,
            doc.root_element(),
            Box2 { x: 0.0, y: 0.0, w: 160.0, h: 60.0 },
            None,
            &theme,
            None,
            None,
        );
        assert!(svg.contains(">•</tspan>"));
        assert!(svg.contains(">1. </tspan>"));
    }

    #[test]
    fn duplicate_bullet_char_uses_single_character_and_baseline_shifts_superscript() {
        let xml = format!(
            r#"<dsp:txBody xmlns:dsp="http://schemas.microsoft.com/office/drawing/2008/diagram" xmlns:a="{A_NS}">
              <a:bodyPr lIns="0" tIns="0" rIns="0" bIns="0" anchor="t"/>
              <a:lstStyle/>
              <a:p>
                <a:pPr marL="57150" indent="-57150" algn="l"><a:buChar char="••"/></a:pPr>
                <a:r><a:rPr sz="1000"/><a:t>1</a:t></a:r>
                <a:r><a:rPr sz="1000" baseline="30000"/><a:t>st</a:t></a:r>
                <a:r><a:rPr sz="1000"/><a:t> item</a:t></a:r>
              </a:p>
            </dsp:txBody>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let theme = crate::styles::parse_theme(&HashMap::new());
        let mut svg = String::new();
        render(
            &mut svg,
            doc.root_element(),
            Box2 { x: 0.0, y: 0.0, w: 200.0, h: 40.0 },
            None,
            &theme,
            None,
            None,
        );
        assert!(svg.contains(">•</text>"), "multi-char buChar must collapse to single glyph: {svg}");
        assert!(!svg.contains("••"), "duplicate bullet glyph must not appear: {svg}");
        assert!(svg.contains(r#"dy="-3.0000""#), "superscript run must shift baseline upward: {svg}");
        assert!(svg.contains(r#"dy="3.0000""#), "following normal run must restore baseline: {svg}");
    }
}
