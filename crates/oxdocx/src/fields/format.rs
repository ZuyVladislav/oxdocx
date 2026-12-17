use super::formula;
use crate::numbering::format_counter;
use crate::xml_util::{W_NS, attr_w, child_w, desc_ns};
use roxmltree::Document;
use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::Path;
use time::{
    Date, Month, OffsetDateTime, PrimitiveDateTime, Time, format_description::well_known::Rfc3339,
};

pub(super) fn document(bytes: &[u8]) -> Option<Document<'_>> {
    Document::parse(std::str::from_utf8(bytes).ok()?).ok()
}

#[derive(Clone)]
pub(super) enum Value {
    Text(String),
    Number(f64),
    Date(PrimitiveDateTime),
}

impl Value {
    pub fn raw(&self) -> String {
        match self {
            Self::Text(s) => s.clone(),
            Self::Number(n) => n.to_string(),
            Self::Date(d) => format!("{:04}-{:02}-{:02}", d.year(), u8::from(d.month()), d.day()),
        }
    }

    pub fn display(&self, instr: &Instruction, russian: bool) -> String {
        let mut text = match self {
            Self::Number(n) => instr
                .setting("#")
                .and_then(|s| format_number(*n, s))
                .unwrap_or_else(|| n.to_string()),
            Self::Date(d) => format_date(
                *d,
                instr
                    .setting("@")
                    .unwrap_or(if russian { "dd.MM.yyyy" } else { "M/d/yyyy" }),
                russian,
            ),
            Self::Text(s) => s.clone(),
        };
        for opt in &instr.formats {
            text = match opt.to_ascii_lowercase().as_str() {
                "upper" => text.to_uppercase(),
                "lower" => text.to_lowercase(),
                "firstcap" => {
                    if let Some((index, ch)) = text.char_indices().find(|(_, c)| c.is_alphabetic())
                    {
                        text.replace_range(
                            index..index + ch.len_utf8(),
                            &ch.to_uppercase().to_string(),
                        );
                    }
                    text
                }
                "roman" | "alphabetic" => {
                    let format = match (opt.as_bytes()[0].to_ascii_lowercase(), opt.as_bytes()[0].is_ascii_uppercase()) {
                        (b'r', true) => "upperRoman",
                        (b'r', false) => "lowerRoman",
                        (_, true) => "upperLetter",
                        (_, false) => "lowerLetter",
                    };
                    match self {
                        // Limit the expansion of a positional picture on a computed value.
                        Self::Number(n) if (1.0..=32767.0).contains(n) && n.fract() == 0.0 => {
                            format_counter(*n as i64, format)
                        }
                        _ => text,
                    }
                }
                // The original result run's rPr is retained by the XML update.
                "mergeformat" => text,
                _ => text,
            };
        }
        text
    }
}

fn date(s: &str) -> Option<PrimitiveDateTime> {
    let s = s.trim();
    if let Ok(parsed) = OffsetDateTime::parse(s, &Rfc3339) {
        return Some(PrimitiveDateTime::new(parsed.date(), parsed.time()));
    }
    let mut parts = s.split('-');
    let year = parts.next()?.parse().ok()?;
    let month = Month::try_from(parts.next()?.parse::<u8>().ok()?).ok()?;
    let day = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(Date::from_calendar_date(year, month, day).ok()?.midnight())
}

pub(super) struct Properties<'a> {
    props: HashMap<String, Value>,
    custom: HashMap<String, Value>,
    parts: &'a HashMap<String, Vec<u8>>,
    statistics: OnceCell<super::story::Statistics>,
    bookmarks: OnceCell<HashMap<String, String>>,
    pub russian: bool,
    pub now: PrimitiveDateTime,
    pub filename: Option<String>,
    pub source_path: Option<String>,
}

impl<'a> Properties<'a> {
    pub fn read(parts: &'a HashMap<String, Vec<u8>>, path: Option<&Path>) -> Self {
        let mut props = HashMap::new();
        let mut lang = None;
        if let Some(core) = parts.get("docProps/core.xml").and_then(|b| document(b)) {
            for n in core.root_element().children().filter(|n| n.is_element()) {
                let key = match n.tag_name().name() {
                    "language" => {
                        lang = n.text().map(str::to_owned);
                        continue;
                    }
                    "creator" => "author",
                    "description" => "comments",
                    "created" => "createdate",
                    "modified" => "savedate",
                    "lastPrinted" => "printdate",
                    "lastModifiedBy" => "lastsavedby",
                    k => k,
                };
                if let Some(value) = n.text() {
                    if matches!(key, "createdate" | "savedate" | "printdate") {
                        if let Some(d) = date(value) {
                            props.insert(key.to_owned(), Value::Date(d));
                        }
                    } else {
                        props.insert(key.to_ascii_lowercase(), Value::Text(value.to_owned()));
                    }
                }
            }
        }
        let mut custom = HashMap::new();
        if let Some(doc) = parts.get("docProps/custom.xml").and_then(|b| document(b)) {
            for n in doc
                .root_element()
                .children()
                .filter(|n| n.is_element() && n.tag_name().name() == "property")
            {
                let Some((name, v)) = n.attribute("name").zip(n.first_element_child()) else {
                    continue;
                };
                let value = v.text().unwrap_or_default();
                let v = match v.tag_name().name() {
                    "filetime" | "date" => date(value).map(Value::Date),
                    "i1" | "i2" | "i4" | "i8" | "int" | "ui1" | "ui2" | "ui4" | "ui8" | "uint"
                    | "r4" | "r8" | "decimal" => formula::number(value).map(Value::Number),
                    _ => Some(Value::Text(value.to_owned())),
                };
                if let Some(v) = v {
                    let name = name.trim().to_lowercase();
                    custom.entry(name).or_insert(v);
                }
            }
        }
        if let Some(styles) = parts.get("word/styles.xml").and_then(|b| document(b)) {
            if let Some(value) = child_w(styles.root_element(), "docDefaults")
                .and_then(|n| desc_ns(n, W_NS, "lang"))
                .and_then(|n| attr_w(n, "val"))
            {
                lang = Some(value.to_owned());
            }
        }
        let now = OffsetDateTime::now_utc();
        let filename = path
            .and_then(Path::file_name)
            .map(|s| s.to_string_lossy().into_owned());
        let source_path = path.map(|s| {
            std::path::absolute(s)
                .unwrap_or_else(|_| s.to_path_buf())
                .to_string_lossy()
                .into_owned()
        });
        Self {
            props,
            custom,
            parts,
            bookmarks: OnceCell::new(),
            statistics: OnceCell::new(),
            russian: lang.is_some_and(|s| is_russian(&s)),
            now: PrimitiveDateTime::new(now.date(), now.time()),
            filename,
            source_path,
        }
    }

    pub fn get(&self, name: &str) -> Option<Value> {
        let name = name.trim().to_lowercase();
        let alias = match name.as_str() {
            "created" | "creationdate" | "created time" => "createdate",
            "lastsavedtime" | "last saved time" | "modified" => "savedate",
            "description" => "comments",
            "creator" => "author",
            n => n,
        };
        self.props
            .get(&name)
            .or_else(|| self.custom.get(&name))
            .or_else(|| self.props.get(alias))
            .cloned()
    }

    pub fn bookmark(&self, name: &str) -> Option<&String> {
        self.bookmarks
            .get_or_init(|| {
                self.parts.get("word/document.xml")
                    .and_then(|bytes| document(bytes))
                    .map_or_else(HashMap::new, |doc| super::story::inline_bookmarks(&doc))
            })
            .get(name)
    }

    pub fn statistics(&self) -> super::story::Statistics {
        *self
            .statistics
            .get_or_init(|| super::story::Statistics::read(self.parts))
    }

    pub fn merge(&self, name: &str) -> Value {
        let name = name.trim();
        self.custom
            .get(&name.to_lowercase())
            .cloned()
            .unwrap_or_else(|| Value::Text(format!("«{name}»")))
    }
}

pub(super) fn is_russian(s: &str) -> bool {
    s.eq_ignore_ascii_case("ru") || s.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("ru-"))
}

fn words(source: &str, comparisons: bool) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut chars = source.chars().peekable();
    let mut stem = String::new();
    let mut quoted = false;
    let mut began = false;
    while let Some(ch) = chars.next() {
        if ch == '\\' && quoted && matches!(chars.peek(), Some('\\' | '"')) {
            stem.push(chars.next()?);
            continue;
        }
        if ch == '"' {
            quoted = !quoted;
            began = true;
        } else if ch.is_whitespace() && !quoted {
            if began {
                out.push(std::mem::take(&mut stem));
            }
            began = false;
        } else if comparisons && !quoted && matches!(ch, '=' | '<' | '>') {
            if began {
                out.push(std::mem::take(&mut stem));
                began = false;
            }
            let mut operator = ch.to_string();
            if matches!(
                (ch, chars.peek()),
                ('<', Some('>')) | ('<' | '>', Some('='))
            ) {
                operator.push(chars.next()?);
            }
            out.push(operator);
        } else {
            stem.push(ch);
            began = true;
        }
    }
    if quoted {
        return None;
    }
    if began {
        out.push(stem);
    }
    Some(out)
}

pub(super) fn in_quotes(source: &str) -> bool {
    let mut quoted = false;
    let mut escape = false;
    for c in source.chars() {
        if escape {
            escape = false;
            continue;
        }
        if c == '\\' && quoted {
            escape = true;
        } else if c == '"' {
            quoted = !quoted;
        }
    }
    quoted
}

pub(super) struct Instruction<'a> {
    pub name: String,
    pub args: Vec<String>,
    pub formula: Option<&'a str>,
    switches: Vec<(String, Option<String>)>,
    formats: Vec<String>,
}

impl<'a> Instruction<'a> {
    pub fn parse(s: &'a str) -> Option<Self> {
        let s = s.trim();
        let switch_at = s
            .match_indices('\\')
            .find(|(i, _)| !in_quotes(&s[..*i]))
            .map_or(s.len(), |(i, _)| i);
        let (content, tail) = s.split_at(switch_at);
        let formula = content.strip_prefix('=').map(str::trim);
        let (name, args) = if formula.is_some() {
            ("=".to_owned(), Vec::new())
        } else {
            let (head, arguments) =
                content.split_at(content.find(char::is_whitespace).unwrap_or(content.len()));
            let name = head.to_ascii_uppercase();
            let args = words(arguments, name == "IF")?;
            (name, args)
        };
        let mut switches = Vec::new();
        let mut formats = Vec::new();
        let mut iter = words(tail, false)?.into_iter().peekable();
        while let Some(key) = iter.next() {
            let Some(key) = key.strip_prefix('\\') else {
                continue;
            };
            let mut chars = key.chars();
            let Some(switch) = chars.next() else { continue };
            let rest = chars.as_str();
            let takes_value = matches!(switch.to_ascii_lowercase(), '#' | '@' | '*' | 'r' | 'o');
            let arg = if takes_value && !rest.is_empty() {
                Some(rest.to_owned())
            } else if takes_value && iter.peek().is_some_and(|s| !s.starts_with('\\')) {
                iter.next()
            } else {
                None
            };
            let key = switch.to_ascii_lowercase().to_string();
            if key == "*" {
                if let Some(value) = arg {
                    formats.push(value);
                }
            } else {
                switches.push((key, arg));
            }
        }
        Some(Self {
            name,
            args,
            formula,
            switches,
            formats,
        })
    }

    pub fn setting(&self, key: &str) -> Option<&str> {
        self.switches
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .and_then(|(_, v)| v.as_deref())
    }

    pub fn has(&self, key: &str) -> bool {
        self.switches.iter().any(|(k, _)| k == key)
    }
}

pub(crate) fn format_number(value: f64, picture: &str) -> Option<String> {
    if !value.is_finite() {
        return None;
    }
    let section = if value < 0.0 {
        picture.split(';').nth(1)
    } else if value == 0.0 {
        picture.split(';').nth(2)
    } else {
        None
    };
    let picture = section.unwrap_or_else(|| picture.split(';').next().unwrap_or(""));
    let first = picture.find(['#', '0'])?;
    let end = picture.rfind(['#', '0'])? + 1;
    let prefix = picture[..first].replace('\'', "");
    let suffix = picture[end..].replace('\'', "");
    let body = &picture[first..end];
    let (whole, fraction) = body.split_once('.').unwrap_or((body, ""));
    let grouping = whole.contains(',');
    let required_int = whole.chars().filter(|&c| c == '0').count().min(20);
    let required_dec = fraction.chars().filter(|&c| c == '0').count().min(15);
    let decimals = fraction
        .chars()
        .filter(|&c| matches!(c, '0' | '#'))
        .count()
        .min(15);
    let value_abs = value.abs()
        * if prefix.contains('%') || suffix.contains('%') {
            100.0
        } else {
            1.0
        };
    if !value_abs.is_finite() {
        return None;
    }
    let factor = 10.0_f64.powi(decimals as i32);
    let rounded = value_abs * factor;
    let value_abs = if rounded.is_finite() && rounded < (1u64 << 53) as f64 {
        rounded.round() / factor
    } else {
        value_abs
    };
    let formatted = format!("{value_abs:.decimals$}");
    let (mut integral, decimal) = formatted.split_once('.').unwrap_or((&formatted, ""));
    let padded;
    if integral.len() < required_int {
        padded = format!("{}{integral}", "0".repeat(required_int - integral.len()));
        integral = &padded;
    }
    let mut grouped = String::new();
    for (i, digit) in integral.chars().enumerate() {
        if grouping && i > 0 && (integral.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let out_frac = decimal
        .trim_end_matches('0')
        .len()
        .max(required_dec)
        .min(decimal.len());
    let sign = if value < 0.0 && section.is_none() {
        "-"
    } else {
        ""
    };
    if out_frac == 0 {
        Some(format!("{sign}{prefix}{grouped}{suffix}"))
    } else {
        Some(format!(
            "{sign}{prefix}{grouped}.{}{suffix}",
            &decimal[..out_frac]
        ))
    }
}

const EN_MONTH: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const RU_MONTH: [&str; 12] = [
    "январь",
    "февраль",
    "март",
    "апрель",
    "май",
    "июнь",
    "июль",
    "август",
    "сентябрь",
    "октябрь",
    "ноябрь",
    "декабрь",
];
const RU_GENITIVE: [&str; 12] = [
    "января",
    "февраля",
    "марта",
    "апреля",
    "мая",
    "июня",
    "июля",
    "августа",
    "сентября",
    "октября",
    "ноября",
    "декабря",
];
const EN_DAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
const RU_DAYS: [&str; 7] = [
    "понедельник",
    "вторник",
    "среда",
    "четверг",
    "пятница",
    "суббота",
    "воскресенье",
];

const RU_DAYS_SHORT: [&str; 7] = ["пн", "вт", "ср", "чт", "пт", "сб", "вс"];

pub(crate) fn format_date(dt: PrimitiveDateTime, picture: &str, ru: bool) -> String {
    let (date, time): (Date, Time) = (dt.date(), dt.time());
    let month = u8::from(date.month()) as usize - 1;
    let weekday = date.weekday().number_days_from_monday() as usize;
    let day_number = picture
        .split('\'')
        .step_by(2)
        .flat_map(|literal| literal.split(|ch| ch != 'd'))
        .any(|token| matches!(token, "d" | "dd"));
    let name = if ru && day_number {
        RU_GENITIVE[month]
    } else if ru {
        RU_MONTH[month]
    } else {
        EN_MONTH[month]
    };
    let day = if ru {
        RU_DAYS[weekday]
    } else {
        EN_DAYS[weekday]
    };
    let mut out = String::new();
    let mut input = picture;
    let mut quoted = false;
    while let Some(ch) = input.chars().next() {
        if ch == '\'' {
            quoted = !quoted;
            input = &input[1..];
            continue;
        }
        if quoted || !ch.is_ascii_alphabetic() {
            out.push(ch);
            input = &input[ch.len_utf8()..];
            continue;
        }
        if input
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("am/pm"))
        {
            out.push_str(if time.hour() < 12 { "AM" } else { "PM" });
            input = &input[5..];
            continue;
        }
        let repeat = input.bytes().take_while(|b| *b == ch as u8).count();
        let text = match (ch, repeat) {
            ('y' | 'Y', 4..) => format!("{:04}", date.year()),
            ('y' | 'Y', 2) => format!("{:02}", date.year().rem_euclid(100)),
            ('M', 4..) => name.to_owned(),
            ('M', 3) => name.chars().take(3).collect(),
            ('M', 2) => format!("{:02}", month + 1),
            ('M', 1) => (month + 1).to_string(),
            ('d', 4..) => day.to_owned(),
            ('d', 3) if ru => RU_DAYS_SHORT[weekday].to_owned(),
            ('d', 3) => day.chars().take(3).collect(),
            ('d', 2) => format!("{:02}", date.day()),
            ('d', 1) => date.day().to_string(),
            ('H' | 'h' | 'm' | 's', 1..=2) => {
                let value = match ch {
                    'H' => time.hour(),
                    'h' => match time.hour() % 12 {
                        0 => 12,
                        n => n,
                    },
                    'm' => time.minute(),
                    _ => time.second(),
                };
                format!("{value:0repeat$}")
            }
            _ => input[..repeat].to_owned(),
        };
        out.push_str(&text);
        input = &input[repeat..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_pictures_group_and_keep_zero_digits() {
        assert_eq!(
            format_number(1234.5, "#,##0.00").as_deref(),
            Some("1,234.50")
        );
    }

    #[test]
    fn percentages_scale_before_formatting() {
        assert_eq!(format_number(0.275, "0.0%").as_deref(), Some("27.5%"));
    }

    #[test]
    fn standard_iso_date_formats_and_month_case() {
        let dt = date("2026-11-05T17:01:00Z").unwrap();
        assert_eq!(format_date(dt, "dd.MM.yyyy", true), "05.11.2026");
        assert_eq!(format_date(dt, "MMMM", false), "November");
        assert_eq!(format_date(dt, "MMMM", true), "ноябрь");
        assert_eq!(format_date(dt, "d MMMM", true), "5 ноября");
    }

    #[test]
    fn switches_kick_in_after_quoted_content() {
        let instr =
            Instruction::parse(r#"IF "a\b" = "a\b" "" "wrong" \* Upper \* MERGEFORMAT"#).unwrap();
        assert_eq!(instr.args, [r"a\b", "=", r"a\b", "", "wrong"]);
        assert_eq!(Value::Text("Текст".into()).display(&instr, true), "ТЕКСТ");
    }
}
