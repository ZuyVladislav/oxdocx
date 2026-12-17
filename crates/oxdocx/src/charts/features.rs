use super::appearance::{OuterShadow, ShapeFill, Stroke, TextStyle, read_sp_fill};
use super::{C_NS, c_bool_attr, c_val_attr, child_ns, extract_num_points, fmt_tick, is_ns};
use crate::fields::{format_date, format_number};
use crate::styles::Theme;
use roxmltree::Node;
use time::{Date, Duration, Month, Time};

pub(super) fn number_format<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    let code = child_ns(node, C_NS, "numFmt")?.attribute("formatCode")?;
    (!code.is_empty() && !code.eq_ignore_ascii_case("General")).then_some(code)
}

pub(super) fn cache_format<'a>(node: Node<'a, '_>) -> Option<&'a str> {
    node.descendants()
        .find(|n| is_ns(*n, C_NS, "formatCode"))
        .and_then(|n| n.text())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("General"))
}

pub(super) fn is_date(code: &str) -> bool {
    matches!(code.to_ascii_lowercase().as_str(), "dd.mm.yyyy" | "mmm yy")
}

fn excel_date(value: f64, code: &str, date1904: bool) -> Option<String> {
    if !(0.0..=2_958_465.0).contains(&value) {
        return None;
    }
    let serial = value.floor() as i64;
    let picture = code.replace('m', "M").replace('D', "d").replace('Y', "y");
    // Excel deliberately retains the fictitious leap day in its 1900 calendar.
    if !date1904 && serial == 60 {
        return Some(
            if picture == "dd.MM.yyyy" {
                "29.02.1900"
            } else {
                "Feb 00"
            }
            .into(),
        );
    }
    let (year, days) = if date1904 {
        (1904, serial)
    } else {
        (1899, serial - i64::from(serial >= 61))
    };
    let (month, day) = if date1904 {
        (Month::January, 1)
    } else {
        (Month::December, 31)
    };
    let date = Date::from_calendar_date(year, month, day).ok()?;
    let date = date.checked_add(Duration::days(days))?;
    Some(format_date(date.with_time(Time::MIDNIGHT), &picture, false))
}

fn scientific(value: f64, code: &str) -> Option<String> {
    let (mantissa, exponent) = code.split_once("E+")?;
    if !value.is_finite() || !exponent.bytes().all(|b| b == b'0') {
        return None;
    }
    let digits = mantissa.split_once('.').map_or(0, |(_, s)| s.len()).min(15);
    let native = format!("{value:.digits$e}");
    let (base, exp) = native.split_once('e')?;
    let exp: i32 = exp.parse().ok()?;
    let width = exponent.len().min(4) + 1;
    Some(format!("{base}E{exp:+0width$}"))
}

fn split_excel_sections(code: &str) -> Vec<&str> {
    let mut sections = Vec::new();
    let mut start = 0;
    let mut in_quotes = false;
    let mut escape = false;
    for (idx, ch) in code.char_indices() {
        if escape {
            escape = false;
            continue;
        }
        match ch {
            '\\' if !in_quotes => escape = true,
            '"' => in_quotes = !in_quotes,
            ';' if !in_quotes => {
                sections.push(&code[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    sections.push(&code[start..]);
    sections
}

fn clean_excel_picture(section: &str) -> String {
    // 1) Снимаем [color]/[locale], сохраняя валютный символ из [$symbol-locale].
    let mut unbracketed = String::with_capacity(section.len());
    let mut rest = section;
    while let Some((before, token)) = rest.split_once('[') {
        let Some((token, after)) = token.split_once(']') else {
            break;
        };
        unbracketed.push_str(before);
        if let Some(symbol) = token.strip_prefix('$') {
            unbracketed.push_str(symbol.split('-').next().unwrap_or(symbol));
        }
        rest = after;
    }
    unbracketed.push_str(rest);

    // 2) Удаляем модификаторы Excel _<ch> (skip width) и *<ch> (repeat fill),
    //    снимаем экранирование \<ch> и кавычки "...".
    let mut out = String::with_capacity(unbracketed.len());
    let mut chars = unbracketed.chars().peekable();
    let mut in_quotes = false;
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                in_quotes = false;
            } else {
                out.push(ch);
            }
            continue;
        }
        match ch {
            '"' => in_quotes = true,
            '\\' => {
                if let Some(lit) = chars.next() {
                    out.push(lit);
                }
            }
            '_' | '*' => {
                // Пропускаем следующий символ (width-padding / repeat-fill).
                let _ = chars.next();
            }
            _ => out.push(ch),
        }
    }
    out
}

pub(super) fn format_value(value: f64, code: Option<&str>, date1904: bool) -> String {
    if let Some(code) = code {
        if is_date(code) {
            return excel_date(value, code, date1904).unwrap_or_else(|| fmt_tick(value));
        }
        if let Some(result) = scientific(value, code) {
            return result;
        }
        let sections = split_excel_sections(code);
        let (section, effective_val) = if value < 0.0 && sections.len() >= 2 && !sections[1].is_empty() {
            (sections[1], value.abs())
        } else if value == 0.0 && sections.len() >= 3 && !sections[2].is_empty() {
            (sections[2], 0.0)
        } else {
            (sections[0], value)
        };
        let picture = clean_excel_picture(section);
        let trimmed = picture.trim();
        if !trimmed.is_empty() && !trimmed.contains(['0', '#', '?']) {
            return trimmed.to_owned();
        }
        // Если пробел используется как разделитель тысяч (напр. "# ###" или "# ##0"),
        // передаём в format_number запятую, затем возвращаем пробел.
        let bytes = trimmed.as_bytes();
        let mut space_group = false;
        let mut norm = String::with_capacity(trimmed.len());
        for (i, ch) in trimmed.char_indices() {
            if ch == ' '
                && i > 0
                && i + 1 < bytes.len()
                && matches!(bytes[i - 1], b'#' | b'0')
                && matches!(bytes[i + 1], b'#' | b'0')
            {
                norm.push(',');
                space_group = true;
            } else {
                norm.push(ch);
            }
        }
        let fmt_pic = if space_group { norm.as_str() } else { trimmed };
        if let Some(result) = format_number(effective_val, fmt_pic) {
            let result = if space_group {
                result.replace(',', " ")
            } else {
                result
            };
            return result.trim().to_owned();
        }
    }
    fmt_tick(value)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LabelPosition {
    Outside,
    InsideEnd,
    Center,
    InsideBase,
    Right,
    Left,
    Top,
    Bottom,
}

#[derive(Clone, Default)]
pub(super) struct LabelVisual {
    pub(super) text: Option<TextStyle>,
    pub(super) fill: Option<ShapeFill>,
    pub(super) border: Option<Stroke>,
    pub(super) shadow: Option<OuterShadow>,
    /// Ручное смещение/координаты метки из `<c:dLbl><c:layout><c:manualLayout>`:
    /// `(x, y, is_edge)`. При `!is_edge` (`xMode`/`yMode` = `factor` по умолчанию в OOXML)
    /// это относительное смещение в долях от `chart_box`.
    pub(super) manual_offset: Option<(f64, f64, bool)>,
    /// Явно заданное `<c:dLblPos>` (`outEnd`/`inEnd`/`ctr`/`inBase`), не `bestFit`.
    pub(super) explicit_position: bool,
    /// Выноска `wedgeEllipseCallout` (из `spPr` или `c15:spPr` в `extLst`): `(adj1, adj2)` в долях w/h.
    pub(super) callout: Option<(f64, f64)>,
}

#[derive(Clone)]
struct Label<'a> {
    deleted: bool,
    category: bool,
    series: bool,
    value: bool,
    percent: bool,
    separator: &'a str,
    separator_explicit: bool,
    code: Option<&'a str>,
    position: LabelPosition,
    custom_text: Option<String>,
    visual: LabelVisual,
}

impl<'a> Label<'a> {
    fn overlay(&mut self, node: Node<'a, '_>, theme: &Theme) {
        self.deleted = c_bool_attr(node, "delete", self.deleted);
        self.category = c_bool_attr(node, "showCatName", self.category);
        self.series = c_bool_attr(node, "showSerName", self.series);
        self.value = c_bool_attr(node, "showVal", self.value);
        self.percent = c_bool_attr(node, "showPercent", self.percent);
        if let Some(sep) = child_ns(node, C_NS, "separator").and_then(|n| n.text()) {
            self.separator = sep;
            self.separator_explicit = true;
        }
        self.code = number_format(node).or(self.code);
        match c_val_attr(node, "dLblPos") {
            Some("outEnd") => {
                self.position = LabelPosition::Outside;
                self.visual.explicit_position = true;
            }
            Some("inEnd") => {
                self.position = LabelPosition::InsideEnd;
                self.visual.explicit_position = true;
            }
            Some("ctr") => {
                self.position = LabelPosition::Center;
                self.visual.explicit_position = true;
            }
            Some("inBase") => {
                self.position = LabelPosition::InsideBase;
                self.visual.explicit_position = true;
            }
            Some("r") => {
                self.position = LabelPosition::Right;
                self.visual.explicit_position = true;
            }
            Some("l") => {
                self.position = LabelPosition::Left;
                self.visual.explicit_position = true;
            }
            Some("t") => {
                self.position = LabelPosition::Top;
                self.visual.explicit_position = true;
            }
            Some("b") => {
                self.position = LabelPosition::Bottom;
                self.visual.explicit_position = true;
            }
            Some("bestFit") => {
                self.visual.explicit_position = false;
            }
            _ => {}
        }
        if let Some(style) = TextStyle::read_label(node, theme, self.visual.text.as_ref()) {
            self.visual.text = Some(style);
        }
        if let Some(rich) = child_ns(node, C_NS, "tx").and_then(|tx| child_ns(tx, C_NS, "rich")) {
            let has_field = rich.descendants().any(|n| is_ns(n, super::A_NS, "fld"));
            if !has_field {
                let mut lines = Vec::new();
                for para in rich.children().filter(|n| is_ns(*n, super::A_NS, "p")) {
                    let mut line = String::new();
                    for child in para.children() {
                        if is_ns(child, super::A_NS, "r") {
                            if let Some(t) = child_ns(child, super::A_NS, "t").and_then(|n| n.text())
                            {
                                line.push_str(t);
                            }
                        } else if is_ns(child, super::A_NS, "br") {
                            lines.push(std::mem::take(&mut line));
                        }
                    }
                    if !line.trim().is_empty() {
                        lines.push(line);
                    }
                }
                if !lines.is_empty() {
                    self.custom_text = Some(lines.join("\n"));
                }
            }
        }
        if let Some(fill) = read_sp_fill(node, theme) {
            self.visual.fill = match fill {
                ShapeFill::None => None,
                other => Some(other),
            };
        }
        if child_ns(node, C_NS, "spPr").and_then(|sp| child_ns(sp, super::A_NS, "ln")).is_some() {
            self.visual.border = Stroke::border(node, theme);
        }
        if child_ns(node, C_NS, "spPr")
            .and_then(|sp| child_ns(sp, super::A_NS, "effectLst"))
            .is_some()
        {
            self.visual.shadow = OuterShadow::read(node, theme);
        }
        let callout_geom = child_ns(node, C_NS, "spPr")
            .and_then(|sp| child_ns(sp, super::A_NS, "prstGeom"))
            .filter(|g| g.attribute("prst") == Some("wedgeEllipseCallout"))
            .or_else(|| {
                child_ns(node, C_NS, "extLst").and_then(|ext| {
                    ext.descendants().find(|n| {
                        is_ns(*n, super::A_NS, "prstGeom")
                            && n.attribute("prst") == Some("wedgeEllipseCallout")
                    })
                })
            });
        if let Some(geom) = callout_geom {
            let mut adj1 = -0.20833_f64;
            let mut adj2 = 0.625_f64;
            if let Some(avl) = child_ns(geom, super::A_NS, "avLst") {
                for gd in avl.children().filter(|n| is_ns(*n, super::A_NS, "gd")) {
                    if let Some(val) = gd
                        .attribute("fmla")
                        .and_then(|f| f.strip_prefix("val "))
                        .and_then(|s| s.trim().parse::<f64>().ok())
                        .filter(|v| v.is_finite())
                    {
                        match gd.attribute("name") {
                            Some("adj1") => adj1 = val / 100_000.0,
                            Some("adj2") => adj2 = val / 100_000.0,
                            _ => {}
                        }
                    }
                }
            }
            self.visual.callout = Some((adj1, adj2));
        }
        if let Some(ml) = child_ns(node, C_NS, "layout")
            .and_then(|l| child_ns(l, C_NS, "manualLayout"))
        {
            let x = c_val_attr(ml, "x")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite());
            let y = c_val_attr(ml, "y")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite());
            if x.is_some() || y.is_some() {
                let is_edge = c_val_attr(ml, "xMode") == Some("edge")
                    && c_val_attr(ml, "yMode") == Some("edge");
                self.visual.manual_offset = Some((x.unwrap_or(0.0), y.unwrap_or(0.0), is_edge));
            }
        }
    }
}

pub(super) struct DataLabels<'a> {
    defaults: Label<'a>,
    overrides: std::collections::HashMap<usize, Label<'a>>,
    source: Option<&'a str>,
    date1904: bool,
    is_pie: bool,
}

impl<'a> DataLabels<'a> {
    pub(super) fn new(
        chart: Node<'a, '_>,
        series: Node<'a, '_>,
        is_pie: bool,
        date1904: bool,
        theme: &Theme,
    ) -> Self {
        let is_stacked_bar = matches!(chart.tag_name().name(), "barChart" | "bar3DChart")
            && matches!(
                c_val_attr(chart, "grouping"),
                Some("stacked" | "percentStacked")
            );
        let mut defaults = Label {
            deleted: false,
            category: false,
            series: false,
            value: false,
            percent: false,
            separator: ", ",
            separator_explicit: false,
            code: None,
            position: if is_pie {
                LabelPosition::InsideEnd
            } else if is_stacked_bar {
                LabelPosition::Center
            } else {
                LabelPosition::Outside
            },
            custom_text: None,
            visual: LabelVisual::default(),
        };
        let levels = [
            child_ns(chart, C_NS, "dLbls"),
            child_ns(series, C_NS, "dLbls"),
        ];
        if levels.iter().any(Option::is_some) {
            defaults.visual.text = TextStyle::chart_label_defaults(chart, theme);
        }
        let mut overrides = std::collections::HashMap::<usize, Vec<Node>>::new();
        for node in levels.into_iter().flatten() {
            defaults.overlay(node, theme);
            for point in node.children().filter(|n| is_ns(*n, C_NS, "dLbl")) {
                if let Some(index) = c_val_attr(point, "idx").and_then(|s| s.parse().ok()) {
                    overrides.entry(index).or_default().push(point);
                }
            }
        }
        let overrides = overrides
            .into_iter()
            .map(|(i, points)| {
                let mut label = defaults.clone();
                for point in points {
                    label.overlay(point, theme);
                }
                (i, label)
            })
            .collect();
        Self {
            defaults,
            overrides,
            source: child_ns(series, C_NS, "val")
                .or_else(|| child_ns(series, C_NS, "yVal"))
                .and_then(cache_format),
            date1904,
            is_pie,
        }
    }

    pub(super) fn visual(&self, i: usize) -> LabelVisual {
        self.overrides
            .get(&i)
            .unwrap_or(&self.defaults)
            .visual
            .clone()
    }

    pub(super) fn at(
        &self,
        i: usize,
        category: &str,
        series: &str,
        value: f64,
        share: Option<f64>,
    ) -> Option<(String, LabelPosition)> {
        let spec = self.overrides.get(&i).unwrap_or(&self.defaults);
        if spec.deleted {
            return None;
        }
        if let Some(custom) = &spec.custom_text {
            return Some((custom.clone(), spec.position));
        }
        let mut parts = Vec::new();
        if spec.series && !series.is_empty() {
            parts.push(series.to_owned());
        }
        if spec.category && !category.is_empty() {
            parts.push(category.to_owned());
        }
        if spec.value {
            parts.push(format_value(
                value,
                spec.code.or(self.source),
                self.date1904,
            ));
        }
        if let Some(fraction) = share.filter(|_| spec.percent) {
            let code = spec.code.filter(|code| code.contains('%')).or(Some("0%"));
            parts.push(format_value(fraction, code, self.date1904));
        }
        let sep = if self.is_pie && !spec.separator_explicit && spec.category && parts.len() >= 2 {
            "\n"
        } else {
            spec.separator
        };
        (!parts.is_empty()).then(|| (parts.join(sep), spec.position))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ErrorAxis {
    X,
    Y,
}

enum ErrorAmount {
    Fixed(f64),
    Percent(f64),
    Deviation { mean: f64, size: f64 },
    Custom { minus: Vec<f64>, plus: Vec<f64> },
}

pub(super) struct ErrorBars {
    pub(super) axis: ErrorAxis,
    pub(super) cap: bool,
    pub(super) stroke: Option<Stroke>,
    plus: bool,
    minus: bool,
    amount: ErrorAmount,
}

impl ErrorBars {
    pub(super) fn parse_styled(node: Node, xs: &[f64], ys: &[f64], theme: &Theme) -> Option<Self> {
        let mut bars = Self::parse(node, xs, ys)?;
        bars.stroke = Stroke::border(node, theme);
        Some(bars)
    }

    pub(super) fn parse(node: Node, xs: &[f64], ys: &[f64]) -> Option<Self> {
        let axis = if c_val_attr(node, "errDir") == Some("x") {
            ErrorAxis::X
        } else {
            ErrorAxis::Y
        };
        let data = if axis == ErrorAxis::X { xs } else { ys };
        let amount = c_val_attr(node, "val")
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(1.0)
            .abs();
        let sample_stats = || -> Option<(f64, f64, f64)> {
            let mut count = 0.0;
            let mut mean = 0.0;
            let mut squared = 0.0;
            for &v in data.iter().filter(|v| v.is_finite()) {
                count += 1.0;
                let delta = v - mean;
                mean += delta / count;
                squared += delta * (v - mean);
            }
            if count < 2.0 {
                return None;
            }
            Some((count, mean, (squared / (count - 1.0)).sqrt()))
        };
        let amount = match c_val_attr(node, "errValType")? {
            "fixedVal" => ErrorAmount::Fixed(amount),
            "percentage" => ErrorAmount::Percent(amount / 100.0),
            "stdDev" => {
                let (_, mean, std_dev) = sample_stats()?;
                ErrorAmount::Deviation {
                    mean,
                    size: std_dev * amount,
                }
            }
            "stdErr" => {
                let (count, _, std_dev) = sample_stats()?;
                ErrorAmount::Fixed(std_dev / count.sqrt())
            }
            "cust" => ErrorAmount::Custom {
                minus: child_ns(node, C_NS, "minus")
                    .map(extract_num_points)
                    .unwrap_or_default(),
                plus: child_ns(node, C_NS, "plus")
                    .map(extract_num_points)
                    .unwrap_or_default(),
            },
            _ => return None,
        };
        let direction = c_val_attr(node, "errBarType");
        Some(Self {
            axis,
            cap: !c_bool_attr(node, "noEndCap", false),
            stroke: None,
            plus: direction != Some("minus"),
            minus: direction != Some("plus"),
            amount,
        })
    }

    pub(super) fn limits(&self, index: usize, value: f64) -> (f64, f64) {
        let (center, low, high) = match &self.amount {
            ErrorAmount::Fixed(size) => (value, *size, *size),
            ErrorAmount::Percent(rate) => {
                let size = value.abs() * rate;
                (value, size, size)
            }
            ErrorAmount::Deviation { mean, size } => (*mean, *size, *size),
            ErrorAmount::Custom { minus, plus } => (
                value,
                minus.get(index).copied().unwrap_or_default().abs(),
                plus.get(index).copied().unwrap_or_default().abs(),
            ),
        };
        (
            center - if self.minus { low } else { 0.0 },
            center + if self.plus { high } else { 0.0 },
        )
    }

    pub(super) fn caps(&self) -> (bool, bool) {
        (self.cap && self.minus, self.cap && self.plus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use roxmltree::Document;

    #[test]
    fn percent_scaling_and_precision() {
        assert_eq!(format_value(0.126, Some("0%"), false), "13%");
        assert_eq!(format_value(0.126, Some("0.0%"), false), "12.6%");
        assert_eq!(format_value(0.585, Some("0%"), false), "59%");
    }

    #[test]
    fn grouping_and_fixed_decimal_places() {
        assert_eq!(format_value(12345.2, Some("#,##0"), false), "12,345");
        assert_eq!(
            format_value(-12345.2, Some("#,##0.00"), false),
            "-12,345.20"
        );
    }

    #[test]
    fn currency_literals_and_excel_locale_tags() {
        assert_eq!(format_value(1550.0, Some("$#,##0"), false), "$1,550");
        assert_eq!(
            format_value(1550.0, Some("[$€-407]#,##0.00"), false),
            "€1,550.00"
        );
        assert_eq!(format_value(1550.0, Some("#,##0\" ₽\""), false), "1,550 ₽");
    }

    #[test]
    fn numeric_scatter_scientific_picture() {
        assert_eq!(format_value(0.0042, Some("0.00E+00"), false), "4.20E-03");
    }

    #[test]
    fn excel_1900_date_system_keeps_leap_day() {
        assert_eq!(format_value(59.0, Some("dd.MM.yyyy"), false), "28.02.1900");
        assert_eq!(format_value(60.0, Some("dd.MM.yyyy"), false), "29.02.1900");
        assert_eq!(format_value(61.0, Some("mmm yy"), false), "Mar 00");
    }

    #[test]
    fn excel_1904_date_system_starts_at_zero() {
        assert_eq!(format_value(0.0, Some("dd.MM.yyyy"), true), "01.01.1904");
    }

    fn xml(inner: &str) -> String {
        format!("<c:root xmlns:c='{C_NS}'>{inner}</c:root>")
    }

    #[test]
    fn chart_series_and_point_label_properties_cascade() {
        let source = xml(
            "<c:dLbls><c:showCatName val='1'/><c:showVal val='1'/><c:separator> / </c:separator></c:dLbls><c:ser><c:dLbls><c:dLbl><c:idx val='1'/><c:delete val='1'/></c:dLbl><c:dLblPos val='inEnd'/><c:showSerName val='1'/><c:numFmt formatCode='#,##0.00'/></c:dLbls></c:ser>",
        );
        let root = Document::parse(&source).unwrap();
        let c = root.root_element();
        let theme = crate::styles::parse_theme(&std::collections::HashMap::new());
        let labels = DataLabels::new(c, child_ns(c, C_NS, "ser").unwrap(), false, false, &theme);
        let (text, position) = labels.at(0, "West", "Sales", 2000.0, None).unwrap();
        assert_eq!(text, "Sales / West / 2,000.00");
        assert!(position == LabelPosition::InsideEnd);
        assert!(labels.at(1, "East", "Sales", 5.0, None).is_none());
    }

    #[test]
    fn data_label_text_properties_inherit_and_override_by_level() {
        let source = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{}">
              <c:txPr><a:p><a:pPr><a:defRPr sz="1100">
                <a:latin typeface="Times New Roman"/>
              </a:defRPr></a:pPr></a:p></c:txPr>
              <c:chart><c:plotArea><c:barChart>
                <c:dLbls><c:showVal/></c:dLbls>
                <c:ser><c:dLbls>
                  <c:dLbl><c:idx val="0"/>
                    <c:txPr><a:p><a:pPr><a:defRPr sz="1300"/></a:pPr></a:p></c:txPr>
                  </c:dLbl>
                  <c:txPr><a:p><a:pPr><a:defRPr b="1"/></a:pPr></a:p></c:txPr>
                </c:dLbls></c:ser>
              </c:barChart></c:plotArea></c:chart>
            </c:chartSpace>"#,
            crate::xml_util::A_NS,
        );
        let document = Document::parse(&source).unwrap();
        let chart = document.descendants().find(|&n| is_ns(n, C_NS, "barChart")).unwrap();
        let theme = crate::styles::parse_theme(&std::collections::HashMap::new());
        let labels = DataLabels::new(chart, child_ns(chart, C_NS, "ser").unwrap(), false, false, &theme);
        for (index, expected_size) in [(0, 13.0), (1, 11.0)] {
            let style = labels.visual(index).text.unwrap();
            assert_eq!(style.size, expected_size);
            let mut svg = String::new();
            style.label(&mut svg, "Label", (24.0, 14.0), "middle", 0);
            assert!(svg.contains(r#"font-family="Times New Roman,"#));
            assert!(svg.contains(r#"font-weight="bold""#));
        }
    }

    #[test]
    fn percent_share_is_formatted_separately_from_value() {
        let source = xml(
            "<c:dLbls><c:showVal/><c:showPercent/><c:numFmt formatCode='#,##0'/></c:dLbls><c:ser/>",
        );
        let root = Document::parse(&source).unwrap();
        let c = root.root_element();
        let theme = crate::styles::parse_theme(&std::collections::HashMap::new());
        let labels = DataLabels::new(c, child_ns(c, C_NS, "ser").unwrap(), true, false, &theme);
        assert_eq!(
            labels.at(0, "", "", 2500.0, Some(0.25)).unwrap().0,
            "2,500, 25%"
        );
    }

    #[test]
    fn pie_category_and_percent_use_newline_by_default() {
        let source = xml(
            "<c:dLbls><c:dLblPos val='bestFit'/><c:showCatName val='1'/><c:showPercent val='1'/></c:dLbls><c:ser/>",
        );
        let root = Document::parse(&source).unwrap();
        let c = root.root_element();
        let theme = crate::styles::parse_theme(&std::collections::HashMap::new());
        let labels = DataLabels::new(c, child_ns(c, C_NS, "ser").unwrap(), true, false, &theme);
        assert_eq!(
            labels.at(0, "EC", "", 100.0, Some(0.36)).unwrap().0,
            "EC\n36%"
        );
        assert!(!labels.visual(0).explicit_position);
    }

    #[test]
    fn excel_accounting_sections_and_space_grouping_format_cleanly() {
        assert_eq!(
            format_value(55.0, Some(r#"_-* #,##0_-;\-* #,##0_-;_-* "-"_-;_-@_-"#), false),
            "55"
        );
        assert_eq!(
            format_value(-55.0, Some(r#"_-* #,##0_-;\-* #,##0_-;_-* "-"_-;_-@_-"#), false),
            "-55"
        );
        assert_eq!(
            format_value(0.0, Some(r#"_-* #,##0_-;\-* #,##0_-;_-* "-"_-;_-@_-"#), false),
            "-"
        );
        assert_eq!(format_value(12345.0, Some(r#"#\ ###"#), false), "12 345");
    }

    fn limits(xml_inner: &str, index: usize, value: f64) -> (f64, f64) {
        let source = xml(xml_inner);
        let doc = Document::parse(&source).unwrap();
        ErrorBars::parse(doc.root_element(), &[1.0, 3.0, 5.0], &[1.0, 2.0, 3.0])
            .unwrap()
            .limits(index, value)
    }

    #[test]
    fn fixed_error_with_minus_only_direction() {
        assert_eq!(
            limits(
                "<c:errValType val='fixedVal'/><c:val val='2'/><c:errBarType val='minus'/>",
                0,
                3.0
            ),
            (1.0, 3.0)
        );
    }

    #[test]
    fn percentage_error_uses_absolute_point_value() {
        assert_eq!(
            limits("<c:errValType val='percentage'/><c:val val='25'/>", 0, -4.0),
            (-5.0, -3.0)
        );
    }

    #[test]
    fn standard_deviation_uses_selected_axis_and_sample_mean() {
        assert_eq!(
            limits("<c:errValType val='stdDev'/><c:errDir val='x'/>", 0, 1.0),
            (1.0, 5.0)
        );
    }

    #[test]
    fn stacked_bar_custom_rich_label_text_overrides_value_but_keeps_fields_dynamic() {
        let source = format!(
            "<c:barChart xmlns:c='{}' xmlns:a='{}'><c:grouping val='stacked'/><c:dLbls><c:showVal val='0'/></c:dLbls><c:ser><c:dLbls><c:dLbl><c:idx val='0'/><c:tx><c:rich><a:bodyPr/><a:p><a:r><a:t>48,072</a:t></a:r></a:p></c:rich></c:tx><c:showVal val='1'/></c:dLbl><c:dLbl><c:idx val='1'/><c:tx><c:rich><a:bodyPr/><a:p><a:fld id='{{1}}' type='VALUE'><a:t>[VALUE]</a:t></a:fld></a:p></c:rich></c:tx><c:showVal val='1'/></c:dLbl></c:dLbls></c:ser></c:barChart>",
            C_NS, crate::xml_util::A_NS
        );
        let root = Document::parse(&source).unwrap();
        let c = root.root_element();
        let theme = crate::styles::parse_theme(&std::collections::HashMap::new());
        let labels = DataLabels::new(c, child_ns(c, C_NS, "ser").unwrap(), false, false, &theme);
        let (text0, pos0) = labels.at(0, "2024", "S1", 8022.0, None).unwrap();
        assert_eq!(text0, "48,072");
        assert!(pos0 == LabelPosition::Center);
        let (text1, pos1) = labels.at(1, "2025", "S1", 55817.0, None).unwrap();
        assert_eq!(text1, "55817");
        assert!(pos1 == LabelPosition::Center);
    }

    #[test]
    fn custom_errors_match_index_and_are_asymmetric() {
        let code = "<c:errValType val='cust'/><c:plus><c:numLit><c:pt idx='1'><c:v>4</c:v></c:pt></c:numLit></c:plus><c:minus><c:numLit><c:pt idx='1'><c:v>2</c:v></c:pt></c:numLit></c:minus>";
        assert_eq!(limits(code, 1, 10.0), (8.0, 14.0));
        assert_eq!(limits(code, 0, 10.0), (10.0, 10.0));
    }

    #[test]
    fn wedge_ellipse_callout_parses_per_point_without_leaking_to_siblings() {
        let source = format!(
            r#"<c:pieChart xmlns:c="{C_NS}" xmlns:a="{}">
            <c:ser><c:dLbls>
              <c:dLbl><c:idx val="0"/>
                <c:spPr><a:prstGeom prst="wedgeEllipseCallout"><a:avLst>
                  <a:gd name="adj1" fmla="val -62000"/><a:gd name="adj2" fmla="val 48000"/>
                </a:avLst></a:prstGeom><a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill></c:spPr>
                <c:showPercent val="1"/>
              </c:dLbl>
              <c:showPercent val="1"/>
            </c:dLbls></c:ser></c:pieChart>"#,
            crate::xml_util::A_NS
        );
        let doc = Document::parse(&source).unwrap();
        let c = doc.root_element();
        let theme = crate::styles::parse_theme(&std::collections::HashMap::new());
        let labels = DataLabels::new(c, child_ns(c, C_NS, "ser").unwrap(), false, false, &theme);
        let v0 = labels.visual(0);
        let (adj1, adj2) = v0.callout.expect("point 0 should parse wedgeEllipseCallout");
        assert!((adj1 + 0.62).abs() < 1e-6 && (adj2 - 0.48).abs() < 1e-6);
        assert!(labels.visual(1).callout.is_none(), "sibling without callout must not inherit child dLbl spPr");
    }
}
