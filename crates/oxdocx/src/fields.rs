//! Evaluate supported Word fields before layout, leaving usable caches in place by default.

mod format;
mod formula;
mod grid;
mod live;
mod story;

pub(crate) use live::{LayoutFields, tabbed_page_number};

pub(crate) use format::{format_date, format_number};

use crate::revisions::{Edits, apply_edits};
use crate::xml_util::is_w;
use format::{Instruction, Properties, Value};
use formula::{Op, Reference, number};
use grid::{Table, cell_text};
use roxmltree::{Node, NodeId};
use std::collections::HashMap;
use std::fmt::Write;
use std::path::Path;
use story::{Field, Input, Story};

#[derive(Clone)]
enum Answer {
    Cached,
    Updated { value: Value, display: String },
}

enum State {
    Pending,
    Evaluating,
    Done(Option<Answer>),
}

#[derive(Default)]
struct Counters {
    sequences: HashMap<String, i64>,
    variables: HashMap<String, String>,
}

impl Counters {
    fn seq(&mut self, instruction: &Instruction<'_>) -> Option<Value> {
        let name = instruction.args.first()?.to_lowercase();
        let next = match &instruction {
            i if i.has("r") => i.setting("r")?.parse::<i64>().ok()?,
            i if i.has("c") => *self.sequences.get(&name)?,
            _ => self
                .sequences
                .get(&name)
                .copied()
                .unwrap_or(0)
                .checked_add(1)?,
        };
        self.sequences.insert(name, next);
        Some(Value::Number(next as f64))
    }
}

struct Evaluation<'a, 'b> {
    story: &'b Story<'a>,
    states: Vec<State>,
    tables: HashMap<NodeId, Table<'a>>,
    properties: &'b Properties<'b>,
    counters: &'b mut Counters,
    force: bool,
}

fn statement_head(field: &Field<'_>) -> String {
    // The command may be split across adjacent instrText runs.
    field
        .input
        .iter()
        .map_while(|input| match input {
            Input::Text(text) => Some(*text),
            Input::Field(_) => None,
        })
        .collect::<String>()
        .trim_start()
        .split(|c: char| c.is_whitespace() || c == '\\')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase()
}

impl<'a> Evaluation<'a, '_> {
    fn evaluate(&mut self, id: usize, depth: usize) -> Option<Answer> {
        match &self.states[id] {
            State::Done(answer) => return answer.clone(),
            State::Evaluating => return None,
            State::Pending if depth > 64 => return None,
            State::Pending => {}
        }
        self.states[id] = State::Evaluating;
        let answer = self.compute(id, depth);
        self.states[id] = State::Done(answer.clone());
        answer
    }

    fn command(&mut self, id: usize, depth: usize) -> Option<String> {
        let field = &self.story.fields[id];
        let mut command = String::new();
        for input in &field.input {
            match input {
                Input::Text(text) => command.push_str(text),
                Input::Field(nested) => {
                    let numeric = command.trim_start().starts_with('=');
                    let text = match self.evaluate(*nested, depth + 1)? {
                        Answer::Cached => self.story.fields[*nested].cached.clone(),
                        Answer::Updated { value, .. } if numeric => value.raw(),
                        Answer::Updated { display, .. } => display,
                    };
                    if numeric {
                        // Keep a signed nested result an atomic operand, including under powers.
                        let _ = write!(command, "({})", number(&text)?);
                    } else {
                        let quote = !format::in_quotes(&command);
                        if quote {
                            command.push('"');
                        }
                        for ch in text.chars() {
                            if matches!(ch, '\\' | '"') {
                                command.push('\\');
                            }
                            command.push(ch);
                        }
                        if quote {
                            command.push('"');
                        }
                    }
                }
            }
        }
        Some(command)
    }

    fn compute(&mut self, id: usize, depth: usize) -> Option<Answer> {
        let field = &self.story.fields[id];
        let mut keep = field.locked() || (!self.force && field.has_cache());
        let placeholder = field
            .cached
            .trim()
            .strip_prefix('«')
            .and_then(|text| text.strip_suffix('»'))
            .filter(|_| !field.locked());
        if keep {
            match statement_head(field).as_str() {
                "SET" | "SEQ" => {}
                "MERGEFIELD" if placeholder.is_some() => {}
                _ => return Some(Answer::Cached),
            }
        }
        let source = self.command(id, depth)?;
        let instr = Instruction::parse(&source)?;
        let value = match instr.name.as_str() {
            "=" => {
                let result = formula::calculate(instr.formula?, |reference| {
                    self.reference(field.owner?, reference, depth + 1)
                })?;
                Value::Number(result)
            }
            "TITLE" | "AUTHOR" | "SUBJECT" | "KEYWORDS" | "COMMENTS" | "CREATEDATE"
            | "SAVEDATE" => self.properties.get(&instr.name)?,
            "DOCPROPERTY" => self.properties.get(&instr.args.join(" "))?,
            "MERGEFIELD" => {
                let name = instr.args.join(" ");
                if name.trim().is_empty() {
                    return None;
                }
                if placeholder
                    .is_some_and(|label| label.to_lowercase() == name.trim().to_lowercase())
                {
                    keep = false;
                }
                self.properties.merge(&name)
            }
            "NUMWORDS" => Value::Number(self.properties.statistics().words as f64),
            "NUMCHARS" => Value::Number(self.properties.statistics().characters as f64),
            "FILENAME" => Value::Text(if instr.has("p") {
                self.properties.source_path.clone()?
            } else {
                self.properties.filename.clone()?
            }),
            "DATE" => Value::Date(self.properties.now),
            "IF" => logical_if(&instr.args)?,
            "SEQ" => self.counters.seq(&instr)?,
            "SET" => {
                let (key, value) = instr.args.split_first()?;
                if value.is_empty() {
                    return None;
                }
                self.counters
                    .variables
                    .insert(key.to_lowercase(), value.join(" "));
                Value::Text(String::new())
            }
            "REF" => {
                let name = instr.args.first()?.to_lowercase();
                let value = self.counters.variables.get(&name).or_else(|| {
                    // Positional and numbered references need the layout or
                    // the numbering engine, not the bookmark's plain text.
                    if ["p", "n", "r", "w", "f", "t"].iter().any(|key| instr.has(key)) {
                        return None;
                    }
                    self.properties.bookmark(&name)
                })?;
                Value::Text(value.clone())
            }
            // PAGE, NUMPAGES, SECTIONPAGES and PAGEREF remain layout-time fields.
            _ => return Some(Answer::Cached),
        };
        if keep {
            Some(Answer::Cached)
        } else {
            let display = value.display(&instr, field.russian(self.properties.russian));
            Some(Answer::Updated { value, display })
        }
    }

    fn reference(
        &mut self,
        owner: Node<'a, 'a>,
        reference: Reference,
        depth: usize,
    ) -> Option<Vec<f64>> {
        let node = owner.ancestors().find(|n| is_w(*n, "tbl"))?;
        let table = self
            .tables
            .entry(node.id())
            .or_insert_with(|| Table::read(node));
        let cells = table.referenced(owner.id(), reference)?;
        let mut values = Vec::new();
        for cell in cells {
            if let Some(value) = self.cell_number(cell, depth)? {
                values.push(value);
            }
        }
        Some(values)
    }

    fn cell_number(&mut self, cell: Node<'_, '_>, depth: usize) -> Option<Option<f64>> {
        let mut replacements = Vec::new();
        for &id in self.story.cells.get(&cell.id()).into_iter().flatten() {
            let field = &self.story.fields[id];
            if field.span.start < cell.range().start || field.span.end > cell.range().end {
                continue;
            }
            // Keep stateful fields ordered by their document positions, even for forward references.
            if matches!(self.states[id], State::Pending)
                && matches!(statement_head(field).as_str(), "SET" | "SEQ" | "REF")
            {
                continue;
            }
            if let Answer::Updated { value, display } = self.evaluate(id, depth + 1)? {
                replacements.push((&field.span, value, display));
            }
        }
        replacements.sort_unstable_by_key(|(span, _, _)| span.start);
        let mut text = String::new();
        let mut changes = replacements.iter().peekable();
        for node in cell_text(cell) {
            let at = node.range().start;
            while changes.peek().is_some_and(|(span, _, _)| span.start <= at) {
                let (span, _, display) = changes.next().unwrap();
                text.push_str(display);
                if span.contains(&at) {
                    break;
                }
            }
            if !replacements.iter().any(|(span, _, _)| span.contains(&at)) {
                text.push_str(node.text().unwrap_or_default());
            }
        }
        for (_, _, display) in changes {
            text.push_str(display);
        }
        if let [(_, Value::Number(n), display)] = replacements.as_slice() {
            if text.trim() == display {
                // Formulas consume the underlying value, including fractions hidden by a picture.
                return Some(Some(*n));
            }
        }
        Some(number(&text))
    }
}

fn logical_if(args: &[String]) -> Option<Value> {
    let [lhs, operator, rhs, yes, no] = args else {
        return None;
    };
    let operator = Op::comparison(operator)?;
    let matched = match (number(lhs), number(rhs)) {
        (Some(a), Some(b)) => operator.compare(a, b)?,
        _ => operator.compare(lhs.to_lowercase(), rhs.to_lowercase())?,
    };
    Some(Value::Text(if matched { yes } else { no }.clone()))
}

fn process_story(
    bytes: &[u8],
    force: bool,
    properties: &Properties<'_>,
    counters: &mut Counters,
    layout: &mut LayoutFields,
    part: &str,
) -> Option<Vec<u8>> {
    let xml = std::str::from_utf8(bytes).ok()?;
    if !xml.contains("fldSimple") && !xml.contains("instrText") {
        return None;
    }
    let doc = format::document(bytes)?;
    let long_toc = (part == "word/document.xml")
        .then(|| layout.rewrite_long_toc(&doc, force))
        .flatten();
    let updated_doc;
    let doc = if let Some(updated) = &long_toc {
        updated_doc = format::document(updated)?;
        &updated_doc
    } else {
        &doc
    };
    let xml = doc.input_text();
    let fields = Story::read(doc);
    let mut evaluator = Evaluation {
        states: fields.fields.iter().map(|_| State::Pending).collect(),
        story: &fields,
        tables: HashMap::new(),
        properties,
        counters,
        force,
    };
    let mut top_level: Vec<_> = fields
        .fields
        .iter()
        .enumerate()
        .filter(|(_, f)| f.parent.is_none())
        .collect();
    top_level.sort_by_key(|(_, f)| f.span.start);
    let mut covered_until = 0;
    let mut edits = Edits::new();
    for (id, field) in top_level {
        if field.span.start < covered_until {
            continue;
        }
        if let Some(marker) = layout.marker(part, field, force) {
            fields.replace_xml(id, xml, &marker, &mut edits);
        } else if let Some(Answer::Updated { display, .. }) = evaluator.evaluate(id, 0) {
            fields.replace(id, xml, &display, &mut edits);
        } else {
            continue;
        }
        covered_until = field.span.end;
    }
    (!edits.is_empty())
        .then(|| apply_edits(xml, edits).into_bytes())
        .or(long_toc)
}

pub(crate) fn prepare_parts(
    parts: &mut HashMap<String, Vec<u8>>,
    force: bool,
    source: Option<&Path>,
) -> LayoutFields {
    let mut layout = LayoutFields::default();
    let mut stories: Vec<_> = parts
        .keys()
        .filter(|p| {
            matches!(
                p.as_str(),
                "word/document.xml" | "word/footnotes.xml" | "word/endnotes.xml"
            ) || (p.starts_with("word/header") || p.starts_with("word/footer"))
                && p.ends_with(".xml")
        })
        .filter(|p| {
            let bytes = &parts[*p];
            bytes
                .windows(9)
                .any(|w| w == b"fldSimple" || w == b"instrText")
        })
        .cloned()
        .collect();
    if stories.is_empty() {
        return layout;
    }
    stories.sort_unstable();
    layout.load_style_names(parts.get("word/styles.xml").map(Vec::as_slice));
    let properties = Properties::read(parts, source);
    let mut counters = Counters::default();
    let mut updates = Vec::new();
    for part in stories {
        if let Some(updated) = process_story(
            &parts[&part],
            force,
            &properties,
            &mut counters,
            &mut layout,
            &part,
        ) {
            updates.push((part, updated));
        }
    }
    parts.extend(updates);
    layout
}

#[cfg(test)]
mod tests;
