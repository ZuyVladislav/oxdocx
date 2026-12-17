//! Positions of the numeric glyphs in left-aligned saved dates.

use super::{Line, Run, glyph_advance, pdf_glyph_width};
use regex::Regex;
use std::sync::LazyLock;
use ttf_parser::Face;

const ADVANCE_STEP_PT: f64 = 0.005;
const PRINT_PIXEL_PT: f64 = 72.0 / 300.0;

#[derive(Clone, Copy, PartialEq)]
enum Glyph {
    Unchanged,
    Digit,
    Opening,
    Closing,
}

pub(super) struct MonthDates {
    run_starts: Vec<usize>,
    glyphs: Vec<Glyph>,
}

impl MonthDates {
    pub(super) fn from_runs(runs: &[Run]) -> Option<Self> {
        static DATE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(concat!(
                r"(?i)\b(?:([0-9]{1,2})\s+)?",
                r"(?:January|February|March|April|May|June|July|August|",
                r"September|October|November|December)\s+([0-9]{4})\b",
            ))
            .expect("month and year pattern")
        });
        static PARENTHESES: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"\([^()]*\)").expect("parentheses pattern"));

        // Match in the paragraph so a soft break or a change of formatting
        // between the month and year does not lose the date.
        let mut text = String::new();
        let mut run_starts = Vec::with_capacity(runs.len());
        for run in runs {
            run_starts.push(text.len());
            text.push_str(run.text);
        }
        let mut matches = DATE.captures_iter(&text).peekable();
        matches.peek()?;
        let mut glyphs = vec![Glyph::Unchanged; text.len()];
        for date in matches {
            for digits in [date.get(1), date.get(2)].into_iter().flatten() {
                glyphs[digits.start() + 1..digits.end()].fill(Glyph::Digit);
            }
        }
        for pair in PARENTHESES.find_iter(&text) {
            if glyphs[pair.range()].contains(&Glyph::Digit) {
                glyphs[pair.start()] = Glyph::Opening;
                glyphs[pair.end() - 1] = Glyph::Closing;
            }
        }
        Some(Self { run_starts, glyphs })
    }

    pub(super) fn offsets(&self, line: &Line, runs: &[Run]) -> Option<Vec<f64>> {
        let mut shifts = Vec::new();
        for fragments in line.runs.chunk_by(|a, b| a.0 == b.0) {
            let (index, first) = fragments[0];
            let run = &runs[index];
            let len: usize = fragments.iter().map(|(_, text)| text.len()).sum();
            // The wrapping code keeps contiguous slices of the source run.
            let start = first.as_ptr().addr() - run.text.as_ptr().addr();
            let text = &run.text[start..start + len];
            let start = self.run_starts[index] + start;
            let glyphs = &self.glyphs[start..start + len];
            let line_start = shifts.len();
            shifts.resize(line_start + text.chars().count(), 0.0);
            if glyphs.iter().any(|glyph| *glyph != Glyph::Unchanged)
                && let Some(advance) = DateAdvance::new(run)
            {
                date_shifts(text, glyphs, &advance, &mut shifts[line_start..]);
            }
        }
        // Keep the existing line origin. SVG dx is cumulative, so subtract
        // each shift from the next glyph unless that glyph also moves.
        *shifts.first_mut()? = 0.0;
        let mut previous = 0.0;
        for shift in &mut shifts {
            let absolute = *shift;
            *shift -= previous;
            previous = absolute;
        }
        shifts.truncate(shifts.iter().rposition(|shift| shift.abs() >= 0.0000005)? + 1);
        Some(shifts)
    }
}

struct DateAdvance<'a> {
    face: Face<'a>,
    size: f64,
    printed_size: f64,
    shared_spacing: bool,
}

impl<'a> DateAdvance<'a> {
    fn new(run: &'a Run) -> Option<Self> {
        // The verified dates use Arial regular or bold. These pairs have
        // independent advances, so relative shifts preserve surrounding shaping.
        if !run.font.exact
            || !run.font.family.eq_ignore_ascii_case("Arial")
            || run.italic
            || run.spacing != 0.0
        {
            return None;
        }
        let face = Face::parse(run.font.data.as_deref()?, 0).ok()?;
        let printed_size = (run.size / PRINT_PIXEL_PT).round() * PRINT_PIXEL_PT;
        Some(Self {
            face,
            size: run.size,
            printed_size,
            shared_spacing: run.bold || (printed_size - run.size).abs() > 1e-9,
        })
    }

    fn widths(&self, c: char) -> Option<(f64, f64, f64)> {
        let width = glyph_advance(&self.face, c)?;
        let design = width * self.size;
        let layout = (design / ADVANCE_STEP_PT).round() * ADVANCE_STEP_PT;
        let in_pdf_units = layout / self.printed_size * 1000.0;
        Some((design, in_pdf_units, pdf_glyph_width(width)))
    }

    fn spacing(&self, c: char) -> Option<f64> {
        let (_, layout, nominal) = self.widths(c)?;
        // The first glyph's advance determines the shared character spacing
        // when the PDF uses whole-unit adjustments for the rest of the run.
        Some(((layout - nominal) * 10.0).round() / 10.0)
    }

    fn correction(&self, c: char, spacing: Option<f64>) -> Option<f64> {
        let (design, layout, nominal) = self.widths(c)?;
        let printed = if let Some(spacing) = spacing {
            let base = nominal + spacing;
            base + (layout - base).round()
        } else {
            (layout * 10.0).round() / 10.0
        };
        Some(printed * self.printed_size / 1000.0 - design)
    }
}

fn date_shifts(text: &str, glyphs: &[Glyph], advance: &DateAdvance, shifts: &mut [f64]) {
    let mut start = 0;
    let mut index = 0;
    // A standalone dash in a date range is drawn separately from its dates.
    for part in text.split_inclusive(" - ") {
        let first = part.trim_start().chars().next();
        let spacing = first
            .filter(|_| advance.shared_spacing)
            .and_then(|c| advance.spacing(c));
        let mut previous = None;
        let mut chars = part.char_indices().peekable();
        while let Some((offset, c)) = chars.next() {
            let shift = match glyphs[start + offset] {
                Glyph::Digit | Glyph::Closing => previous
                    .and_then(|c| advance.correction(c, spacing))
                    .map_or(0.0, |delta| shifts[index - 1] + delta),
                Glyph::Opening if chars.peek().is_some() => {
                    -advance.correction(c, spacing).unwrap_or(0.0)
                }
                _ => 0.0,
            };
            shifts[index] = shift;
            previous = Some(c);
            index += 1;
        }
        start += part.len();
    }
}
