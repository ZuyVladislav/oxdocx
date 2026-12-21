//! Векторный SVG-рендерер встроенных диаграмм OOXML DrawingML Charts (word/charts/chart*.xml).
//! Поддерживает barChart/bar3DChart (col/bar, clustered/stacked/percentStacked),
//! lineChart/areaChart, pieChart/doughnutChart и scatterChart.

mod advanced;
mod appearance;
mod features;
mod overlays;

use self::appearance::{
    GridLines, Rect, Stroke, Title, axis_ticks, draw_chart_title, saved_inner_plot, solid_fill_color,
};
use crate::styles::Theme;
use crate::xml_util::{A_NS, C_NS, MC_NS, child_ns, desc_ns, is_ns, resolve_drawing_color};
use roxmltree::{Document, Node};
use std::collections::HashMap;
use std::fmt::Write;

#[derive(Debug, Clone)]
struct Series {
    name: String,
    categories: Vec<String>,
    values: Vec<f64>,
    x_values: Vec<f64>,
    color: String,
    show_val: bool,
    show_percent: bool,
    line_markers: bool,
    marker_size: Option<u8>,
}

#[derive(Debug, Clone, PartialEq)]
enum ChartKind {
    Bar {
        horizontal: bool,
        grouping: String,
        gap_width_pct: f64,
    },
    Line {
        grouping: String,
    },
    Area {
        grouping: String,
    },
    Pie {
        hole_pct: f64,
    },
    Scatter,
}

struct AxisSpec {
    ax_pos: String,
    deleted: bool,
    min: Option<f64>,
    max: Option<f64>,
    major_unit: Option<f64>,
    grid: GridLines,
    stroke: Option<Stroke>,
    title: Option<Title>,
    placeholder_title_size: Option<f64>,
    major_tick_mark: Option<String>,
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn chart_palette(theme: &Theme) -> Vec<String> {
    let keys = [
        "accent1", "accent2", "accent3", "accent4", "accent5", "accent6",
    ];
    let defaults = [
        "#156082", "#E97132", "#196B24", "#0F9ED5", "#A02B93", "#4EA72E",
    ];
    let mut pal: Vec<String> = keys
        .iter()
        .zip(defaults.iter())
        .map(|(k, d)| {
            theme
                .colors
                .get(*k)
                .cloned()
                .unwrap_or_else(|| (*d).to_string())
        })
        .collect();
    // Дополнительные цвета если рядов > 6
    pal.extend(
        [
            "#255E91", "#9E480E", "#636363", "#997300", "#43682B", "#698ED0",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    pal
}

fn extract_rich_text(node: Node) -> String {
    let mut parts = Vec::new();
    for d in node.descendants() {
        if is_ns(d, A_NS, "t") {
            if let Some(t) = d.text() {
                parts.push(t.to_string());
            }
        }
    }
    if !parts.is_empty() {
        return parts.join("");
    }
    for d in node.descendants() {
        if is_ns(d, C_NS, "v") {
            if let Some(t) = d.text() {
                parts.push(t.to_string());
            }
        }
    }
    parts.join(" ")
}

fn extract_str_points(container: Node) -> Vec<String> {
    if let Some(ml_cache) = desc_ns(container, C_NS, "multiLvlStrCache") {
        let pt_count = c_val_attr(ml_cache, "ptCount")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        let mut levels: Vec<Vec<(usize, String)>> = Vec::new();
        let mut max_idx = pt_count.saturating_sub(1);
        let mut any_pt = false;
        for lvl in ml_cache.children().filter(|c| is_ns(*c, C_NS, "lvl")) {
            let mut pts = Vec::new();
            for pt in lvl.children().filter(|c| is_ns(*c, C_NS, "pt")) {
                let idx = pt
                    .attribute("idx")
                    .and_then(|s| s.parse::<usize>().ok())
                    .unwrap_or(pts.len());
                let text = child_ns(pt, C_NS, "v")
                    .and_then(|v| v.text())
                    .unwrap_or("")
                    .trim();
                max_idx = max_idx.max(idx);
                any_pt = true;
                pts.push((idx, text.to_owned()));
            }
            if !pts.is_empty() {
                levels.push(pts);
            }
        }
        if any_pt && !levels.is_empty() {
            let len = (max_idx + 1).max(pt_count);
            let mut per_cat: Vec<Vec<String>> = vec![Vec::new(); len];
            for pts in levels {
                for (i, v) in pts {
                    if i < len && !v.is_empty() {
                        per_cat[i].push(v);
                    }
                }
            }
            return per_cat
                .into_iter()
                .map(|parts| parts.join(" "))
                .collect();
        }
    }
    let cache = desc_ns(container, C_NS, "strCache")
        .or_else(|| desc_ns(container, C_NS, "strLit"))
        .or_else(|| desc_ns(container, C_NS, "numCache"))
        .or_else(|| desc_ns(container, C_NS, "numLit"));
    let Some(cnode) = cache else {
        return Vec::new();
    };
    let string_cache = matches!(cnode.tag_name().name(), "strCache" | "strLit");
    let mut indexed: Vec<(usize, String)> = Vec::new();
    for pt in cnode.children().filter(|c| is_ns(*c, C_NS, "pt")) {
        let idx = pt
            .attribute("idx")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(indexed.len());
        let text = child_ns(pt, C_NS, "v").and_then(|v| v.text()).unwrap_or("");
        let trimmed = text.trim();
        // Boundary spaces in string categories contribute to the advance of aligned labels.
        let label = if string_cache && !trimmed.is_empty() { text } else { trimmed };
        indexed.push((idx, label.to_owned()));
    }
    if indexed.is_empty() {
        return Vec::new();
    }
    let max_idx = indexed.iter().map(|(i, _)| *i).max().unwrap_or(0);
    let mut res = vec![String::new(); max_idx + 1];
    for (i, v) in indexed {
        res[i] = v;
    }
    res
}

fn extract_num_points(container: Node) -> Vec<f64> {
    extract_num_points_blanks(container, false)
}

fn extract_num_points_blanks(container: Node, blanks_as_zero: bool) -> Vec<f64> {
    let cache = desc_ns(container, C_NS, "numCache")
        .or_else(|| desc_ns(container, C_NS, "numLit"))
        .or_else(|| desc_ns(container, C_NS, "strCache"));
    let Some(cnode) = cache else {
        return Vec::new();
    };
    let pt_count = c_val_attr(cnode, "ptCount")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    let mut indexed: Vec<(usize, f64)> = Vec::new();
    for pt in cnode.children().filter(|c| is_ns(*c, C_NS, "pt")) {
        let idx = pt
            .attribute("idx")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(indexed.len());
        let val = child_ns(pt, C_NS, "v")
            .and_then(|v| v.text())
            .and_then(|s| s.trim().replace(',', ".").parse::<f64>().ok())
            .unwrap_or(0.0);
        indexed.push((idx, val));
    }
    if indexed.is_empty() {
        return if blanks_as_zero && pt_count > 0 {
            vec![0.0; pt_count]
        } else {
            Vec::new()
        };
    }
    let max_idx = indexed.iter().map(|(i, _)| *i).max().unwrap_or(0);
    let len = if blanks_as_zero {
        (max_idx + 1).max(pt_count)
    } else {
        max_idx + 1
    };
    let mut res = vec![0.0; len];
    for (i, v) in indexed {
        res[i] = v;
    }
    res
}

fn c_val_attr<'a>(parent: Node<'a, '_>, child_name: &str) -> Option<&'a str> {
    child_ns(parent, C_NS, child_name).and_then(|n| n.attribute("val"))
}

fn c_bool_attr(parent: Node, child_name: &str, default: bool) -> bool {
    let Some(n) = child_ns(parent, C_NS, child_name) else {
        return default;
    };
    match n.attribute("val") {
        None => true,
        Some(v) => !matches!(v.to_ascii_lowercase().as_str(), "0" | "false" | "off"),
    }
}

fn parse_series_list(
    chart_node: Node,
    palette: &[String],
    theme: &Theme,
    is_scatter: bool,
) -> Vec<Series> {
    parse_series_list_blanks(chart_node, palette, theme, is_scatter, false)
}

fn single_series_style_accent(group: Node) -> Option<usize> {
    if c_bool_attr(group, "varyColors", false)
        || group.children().filter(|n| is_ns(*n, C_NS, "ser")).count() != 1
    {
        return None;
    }
    const C14_NS: &str = "http://schemas.microsoft.com/office/drawing/2007/8/2/chart";
    let space = group.ancestors().find(|n| is_ns(*n, C_NS, "chartSpace"))?;
    let alternate = child_ns(space, MC_NS, "AlternateContent");
    let extended = alternate
        .into_iter()
        .flat_map(|n| n.children().filter(|c| is_ns(*c, MC_NS, "Choice")))
        .find_map(|choice| child_ns(choice, C14_NS, "style"))
        .and_then(|style| style.attribute("val")?.parse::<usize>().ok())
        .and_then(|style| style.checked_sub(100))
        .filter(|style| (1..=48).contains(style));
    let style = extended.or_else(|| {
        let fallback = alternate
            .and_then(|n| child_ns(n, MC_NS, "Fallback"))
            .and_then(|n| child_ns(n, C_NS, "style"));
        child_ns(space, C_NS, "style")
            .or(fallback)?
            .attribute("val")?
            .parse()
            .ok()
    })?;
    // The first monochromatic chart styles use one of the six theme accents.
    // With one series there are no other shades of that accent to distribute.
    (3..=8).contains(&style).then(|| style - 3)
}

fn parse_series_list_blanks(
    chart_node: Node,
    palette: &[String],
    theme: &Theme,
    is_scatter: bool,
    blanks_as_zero: bool,
) -> Vec<Series> {
    let chart_dlbls = child_ns(chart_node, C_NS, "dLbls");
    let def_show_val = chart_dlbls
        .map(|d| c_bool_attr(d, "showVal", false))
        .unwrap_or(false);
    let def_show_pct = chart_dlbls
        .map(|d| c_bool_attr(d, "showPercent", false))
        .unwrap_or(false);

    let theme_accent = single_series_style_accent(chart_node).and_then(|i| palette.get(i));
    let mut out = Vec::new();
    for (i, ser) in chart_node
        .children()
        .filter(|c| is_ns(*c, C_NS, "ser"))
        .enumerate()
    {
        let idx = c_val_attr(ser, "idx")
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(i);
        let name = child_ns(ser, C_NS, "tx")
            .map(extract_rich_text)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("Ряд {}", idx + 1));

        let categories = child_ns(ser, C_NS, "cat")
            .map(extract_str_points)
            .unwrap_or_default();
        let (x_values, values) = if is_scatter {
            let xs = child_ns(ser, C_NS, "xVal")
                .map(|n| extract_num_points_blanks(n, blanks_as_zero))
                .unwrap_or_default();
            let ys = child_ns(ser, C_NS, "yVal")
                .map(|n| extract_num_points_blanks(n, blanks_as_zero))
                .unwrap_or_default();
            (xs, ys)
        } else {
            let vs = child_ns(ser, C_NS, "val")
                .map(|n| extract_num_points_blanks(n, blanks_as_zero))
                .unwrap_or_default();
            (Vec::new(), vs)
        };

        let explicit_color = child_ns(ser, C_NS, "spPr").and_then(|sp| {
            child_ns(sp, A_NS, "solidFill")
                .and_then(|fill| solid_fill_color(fill, theme).map(|(color, _)| color))
                .or_else(|| {
                    child_ns(sp, A_NS, "gradFill")
                        .and_then(|gf| child_ns(gf, A_NS, "gsLst"))
                        .and_then(|lst| {
                            let stops: Vec<_> =
                                lst.children().filter(|n| is_ns(*n, A_NS, "gs")).collect();
                            let pick = stops.get(stops.len() / 2).or_else(|| stops.first()).copied()?;
                            resolve_drawing_color(pick, &theme.colors)
                        })
                })
                .or_else(|| {
                    child_ns(sp, A_NS, "ln")
                        .and_then(|ln| child_ns(ln, A_NS, "solidFill"))
                        .and_then(|sf| resolve_drawing_color(sf, &theme.colors))
                })
        });
        let color = explicit_color
            .unwrap_or_else(|| theme_accent.unwrap_or(&palette[idx % palette.len()]).clone());

        let ser_dlbls = child_ns(ser, C_NS, "dLbls");
        let show_val = ser_dlbls
            .map(|d| c_bool_attr(d, "showVal", def_show_val))
            .unwrap_or(def_show_val);
        let show_percent = ser_dlbls
            .map(|d| c_bool_attr(d, "showPercent", def_show_pct))
            .unwrap_or(def_show_pct);

        let marker = child_ns(ser, C_NS, "marker");
        let line_markers = match marker.and_then(|m| c_val_attr(m, "symbol")) {
            Some(symbol) => symbol != "none",
            None => c_bool_attr(chart_node, "marker", true),
        };
        let marker_size = marker.and_then(|m| c_val_attr(m, "size"))
            .and_then(|size| size.parse::<u8>().ok())
            .filter(|size| (2..=72).contains(size));
        out.push(Series {
            name,
            categories,
            values,
            x_values,
            color,
            show_val,
            show_percent,
            line_markers,
            marker_size,
        });
    }
    out
}

struct SparseColumn<'a, 'input> {
    count: usize,
    values: HashMap<usize, f64>,
    labels: Option<Node<'a, 'input>>,
}

impl<'a, 'input> SparseColumn<'a, 'input> {
    fn read(chart: Node<'a, 'input>, group: Node<'a, 'input>) -> Option<Self> {
        if !is_ns(group, C_NS, "barChart")
            || c_val_attr(group, "barDir") != Some("col")
            || !matches!(c_val_attr(group, "grouping"), None | Some("clustered"))
            || !matches!(c_val_attr(chart, "dispBlanksAs"), None | Some("gap"))
        {
            return None;
        }
        let mut series = group.children().filter(|n| is_ns(*n, C_NS, "ser"));
        let series_node = series.next()?;
        if series.next().is_some() {
            return None;
        }
        let value = child_ns(series_node, C_NS, "val")?;
        let cache = desc_ns(value, C_NS, "numCache").or_else(|| desc_ns(value, C_NS, "numLit"))?;
        let count = c_val_attr(cache, "ptCount")?.parse().ok()?;
        let values: HashMap<usize, f64> = cache
            .children()
            .filter(|n| is_ns(*n, C_NS, "pt"))
            .filter_map(|n| {
                let index = n.attribute("idx")?.parse().ok()?;
                let value: f64 = child_ns(n, C_NS, "v")?.text()?.trim().replace(',', ".").parse().ok()?;
                value.is_finite().then_some((index, value))
            })
            .collect();
        if values.is_empty() || values.len() >= count
            || values.keys().any(|&index| index >= count)
        {
            return None;
        }
        Some(Self { count, values, labels: child_ns(series_node, C_NS, "dLbls") })
    }

    fn point_label(&self, index: usize, value: f64, show_value: bool) -> Option<String> {
        let label = self.labels.and_then(|labels| {
            labels.children().find(|n| {
                is_ns(*n, C_NS, "dLbl")
                    && c_val_attr(*n, "idx").and_then(|v| v.parse().ok()) == Some(index)
            })
        });
        if let Some(label) = label {
            if c_bool_attr(label, "delete", false) {
                return None;
            }
            if let Some(text) = child_ns(label, C_NS, "tx")
                .map(extract_rich_text)
                .filter(|text| !text.is_empty())
            {
                return Some(text);
            }
            return c_bool_attr(label, "showVal", show_value).then(|| fmt_tick(value));
        }
        show_value.then(|| fmt_tick(value))
    }
}

fn chart_text_size(node: Node) -> Option<f64> {
    let props = child_ns(node, C_NS, "txPr")
        .and_then(|tx| desc_ns(tx, A_NS, "defRPr"))?;
    let size: f64 = props.attribute("sz")?.parse().ok()?;
    (100.0..=400_000.0).contains(&size).then_some(size / 100.0)
}

fn parse_axis(ax: Node, theme: &Theme) -> AxisSpec {
    let ax_pos = c_val_attr(ax, "axPos").unwrap_or("l").to_string();
    let deleted = c_bool_attr(ax, "delete", false);
    let scaling = child_ns(ax, C_NS, "scaling");
    let min = scaling
        .and_then(|s| c_val_attr(s, "min"))
        .and_then(|v| v.parse::<f64>().ok());
    let max = scaling
        .and_then(|s| c_val_attr(s, "max"))
        .and_then(|v| v.parse::<f64>().ok());
    let major_unit = c_val_attr(ax, "majorUnit").and_then(|v| v.parse::<f64>().ok());
    let title = Title::read(ax, theme);
    let placeholder_title_size = if title.is_none() {
        child_ns(ax, C_NS, "title")
            .filter(|t| !c_bool_attr(*t, "delete", false) && !c_bool_attr(*t, "overlay", false))
            .map(|t| chart_text_size(t).unwrap_or(10.0))
    } else {
        None
    };
    let major_tick_mark = c_val_attr(ax, "majorTickMark")
        .filter(|v| matches!(*v, "out" | "in" | "cross"))
        .map(str::to_owned);
    AxisSpec {
        ax_pos,
        deleted,
        min: min.filter(|v| v.is_finite()),
        max: max.filter(|v| v.is_finite()),
        major_unit: major_unit.filter(|v| v.is_finite() && *v > 0.0),
        grid: GridLines::read(ax, theme),
        stroke: Stroke::axis(ax, theme),
        title,
        placeholder_title_size,
        major_tick_mark,
    }
}

/// Selects automatic bounds with Excel-compatible (KB 214075) headroom and decimal major unit.
fn nice_axis_bounds(
    data_min: f64,
    data_max: f64,
    explicit_min: Option<f64>,
    explicit_max: Option<f64>,
    explicit_step: Option<f64>,
) -> (f64, f64, f64) {
    nice_axis_bounds_with_mode(
        data_min,
        data_max,
        explicit_min,
        explicit_max,
        explicit_step,
        false,
    )
}

/// Selects automatic bounds for 2D (5% headroom per Excel KB 214075) or 3D (tight ceiling) value axes.
pub(crate) fn nice_axis_bounds_with_mode(
    data_min: f64,
    data_max: f64,
    explicit_min: Option<f64>,
    explicit_max: Option<f64>,
    explicit_step: Option<f64>,
    is_3d: bool,
) -> (f64, f64, f64) {
    // Правило авто-масштабирования Microsoft Excel (KB 214075):
    // если все значения строго положительны и лежат в узком диапазоне выше 5/6 максимума
    // (разброс < 1/6 от максимума), нижняя граница оси не форсируется в 0.
    let excel_nonzero_min = explicit_min.is_none()
        && data_min > 0.0
        && data_max > data_min
        && (data_max - data_min) / data_max < 1.0 / 6.0;
    let raw_min = explicit_min.unwrap_or_else(|| {
        if excel_nonzero_min {
            (data_min - (data_max - data_min) * 0.5).max(0.0)
        } else {
            data_min.min(0.0)
        }
    });
    let raw_max = explicit_max.unwrap_or_else(|| data_max.max(0.0));
    let pick_step = |span: f64| {
        let divisor = if excel_nonzero_min { 6.0 } else { 10.0 };
        let rough = span.abs().max(1e-6) / divisor;
        let mag = 10.0_f64.powf(rough.log10().floor());
        let norm = rough / mag;
        let unit = [1.0, 2.0, 5.0, 10.0]
            .into_iter()
            .find(|unit| norm <= unit + 1e-10)
            .unwrap_or(10.0);
        unit * mag
    };
    let snap_lo = |step: f64| {
        explicit_min.unwrap_or_else(|| {
            let mut bound = (raw_min / step + 1e-10).floor() * step;
            if !is_3d && raw_min < 0.0 && (raw_min - bound) < (raw_min.abs() * 0.05).max(step * 0.05) {
                bound -= step;
            }
            bound
        })
    };
    let snap_hi = |step: f64| {
        explicit_max.unwrap_or_else(|| {
            let mut bound = (raw_max / step - 1e-10).ceil() * step;
            if !is_3d && raw_max > 0.0 && (bound - raw_max) < (raw_max * 0.05).max(step * 0.05) {
                bound += step;
            }
            bound
        })
    };
    let mut step = explicit_step.unwrap_or_else(|| pick_step(raw_max - raw_min));
    let mut lo = snap_lo(step);
    let mut hi = snap_hi(step);
    if explicit_step.is_none() && !excel_nonzero_min && (hi - lo) / step > 10.0 + 1e-6 {
        step = pick_step(hi - lo);
        lo = snap_lo(step);
        hi = snap_hi(step);
    }
    if hi <= lo {
        if explicit_max.is_some() && explicit_min.is_none() {
            lo = hi - step;
        } else {
            hi = lo + step;
        }
    }
    (lo, hi, step)
}

/// Returns the next coarser decimal major unit in the 1-2-5 sequence.
pub(crate) fn next_nice_step(step: f64) -> f64 {
    if !step.is_finite() || step <= 0.0 {
        return 1.0;
    }
    let mag = 10.0_f64.powf(step.log10().floor());
    let norm = step / mag;
    let next = if norm < 1.999 {
        2.0
    } else if norm < 4.999 {
        5.0
    } else {
        10.0
    };
    next * mag
}

fn nice_axis_step(span: f64, intervals: f64) -> f64 {
    let rough = span / intervals;
    let mag = 10.0_f64.powf(rough.log10().floor());
    let norm = rough / mag;
    let nice_norm = if norm <= 1.0 {
        1.0
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 2.5 {
        2.5
    } else if norm <= 5.0 {
        5.0
    } else {
        10.0
    };
    nice_norm * mag
}

fn fmt_tick(v: f64) -> String {
    if v.abs() < 1e-9 {
        return "0".to_string();
    }
    if (v - v.round()).abs() < 1e-6 && v.abs() < 1e9 {
        format!("{}", v.round() as i64)
    } else if v.abs() >= 100.0 {
        format!("{v:.0}")
    } else if v.abs() >= 1.0 {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        let s = format!("{v:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// Основная точка входа с доступом к частям пакета OOXML: применяет `themeOverride*.xml`
/// и накладывает `<c:userShapes>` (ECMA-376 §20.1.6.12 / §21.2.2.221) поверх SVG диаграммы.
pub fn render_chart_svg_in_package(
    chart_xml: &[u8],
    theme: &Theme,
    parts: &HashMap<String, Vec<u8>>,
    chart_part: &str,
    width_pt: f64,
    height_pt: f64,
) -> Option<String> {
    let rels = overlays::resolve_chart_rels(parts, chart_part);
    let overridden = rels
        .theme_override
        .as_deref()
        .and_then(|p| parts.get(p))
        .map(|bytes| overlays::apply_theme_override(theme, bytes));
    let eff_theme = overridden.as_ref().unwrap_or(theme);
    let mut svg = render_chart_svg(chart_xml, eff_theme, width_pt, height_pt)?;
    if let Ok(txt) = std::str::from_utf8(chart_xml)
        && let Ok(doc) = Document::parse(txt)
    {
        let w = width_pt.max(120.0);
        let h = height_pt.max(80.0);
        let overlay = overlays::render_user_shapes(
            doc.root_element(),
            &rels.by_id,
            parts,
            eff_theme,
            w,
            h,
        );
        if !overlay.is_empty()
            && let Some(end_idx) = svg.rfind("</svg>")
        {
            svg.insert_str(end_idx, &overlay);
        }
    }
    Some(svg)
}

/// Основная точка входа: компилирует XML диаграммы OOXML в чистый векторный SVG.
pub fn render_chart_svg(
    chart_xml: &[u8],
    theme: &Theme,
    width_pt: f64,
    height_pt: f64,
) -> Option<String> {
    let txt = std::str::from_utf8(chart_xml).ok()?;
    let doc = Document::parse(txt).ok()?;
    let root = doc.root_element();
    let chart = child_ns(root, C_NS, "chart")?;
    let plot_area = child_ns(chart, C_NS, "plotArea")?;

    let w = width_pt.max(120.0);
    let h = height_pt.max(80.0);
    let palette = chart_palette(theme);
    if let Some(svg) = advanced::render(chart, plot_area, theme, &palette, w, h) {
        return Some(svg);
    }

    // Легенда
    let legend_node = child_ns(chart, C_NS, "legend");
    let legend_pos = legend_node
        .and_then(|l| c_val_attr(l, "legendPos"))
        .unwrap_or("r");
    let has_legend = legend_node.is_some();

    // Оси
    let mut val_ax: Option<AxisSpec> = None;
    let mut cat_ax: Option<AxisSpec> = None;
    for ch in plot_area.children().filter(|c| c.is_element()) {
        if is_ns(ch, C_NS, "valAx") {
            let ax = parse_axis(ch, theme);
            if val_ax.is_none() {
                val_ax = Some(ax);
            }
        } else if is_ns(ch, C_NS, "catAx") || is_ns(ch, C_NS, "dateAx") {
            if cat_ax.is_none() {
                cat_ax = Some(parse_axis(ch, theme));
            }
        }
    }

    // Определяем тип и ряды диаграммы
    let mut kind: Option<ChartKind> = None;
    let mut sparse_column = None;
    let mut series: Vec<Series> = Vec::new();
    for ch in plot_area.children().filter(|c| c.is_element()) {
        if ch.tag_name().namespace() != Some(C_NS) {
            continue;
        }
        match ch.tag_name().name() {
            "barChart" | "bar3DChart" => {
                let horizontal = c_val_attr(ch, "barDir")
                    .map(|s| s.eq_ignore_ascii_case("bar"))
                    .unwrap_or(false);
                let grouping = c_val_attr(ch, "grouping")
                    .unwrap_or("clustered")
                    .to_string();
                let gap_width_pct = c_val_attr(ch, "gapWidth")
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(150.0);
                series = parse_series_list(ch, &palette, theme, false);
                sparse_column = SparseColumn::read(chart, ch);
                kind = Some(ChartKind::Bar {
                    horizontal,
                    grouping,
                    gap_width_pct,
                });
                break;
            }
            "lineChart" | "line3DChart" => {
                let grouping = c_val_attr(ch, "grouping").unwrap_or("standard").to_string();
                series = parse_series_list(ch, &palette, theme, false);
                kind = Some(ChartKind::Line { grouping });
                break;
            }
            "areaChart" | "area3DChart" => {
                let grouping = c_val_attr(ch, "grouping").unwrap_or("standard").to_string();
                series = parse_series_list(ch, &palette, theme, false);
                kind = Some(ChartKind::Area { grouping });
                break;
            }
            "pieChart" | "pie3DChart" | "doughnutChart" => {
                let hole_pct = if ch.tag_name().name() == "doughnutChart" {
                    c_val_attr(ch, "holeSize")
                        .and_then(|s| s.parse::<f64>().ok())
                        .unwrap_or(50.0)
                } else {
                    0.0
                };
                series = parse_series_list(ch, &palette, theme, false);
                kind = Some(ChartKind::Pie { hole_pct });
                break;
            }
            "scatterChart" => {
                series = parse_series_list(ch, &palette, theme, true);
                kind = Some(ChartKind::Scatter);
                break;
            }
            _ => {}
        }
    }

    let kind = kind?;
    if series.is_empty() {
        return None;
    }

    // Внешняя рамка (в Word по умолчанию тонкая светло-серая #BFBFBF, если явно не задано a:noFill на a:ln)
    let outer_no_border = child_ns(root, C_NS, "spPr")
        .and_then(|sp| child_ns(sp, A_NS, "ln"))
        .and_then(|ln| child_ns(ln, A_NS, "noFill"))
        .is_some();

    let font_fam = crate::wmf::svg_font_family_stack_with_defaults("Calibri", &["Arial"]);
    let mut svg = String::with_capacity(8192);
    let _ = write!(
        svg,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.2}pt\" height=\"{h:.2}pt\" viewBox=\"0 0 {w:.2} {h:.2}\">\n"
    );
    let _ = writeln!(
        svg,
        "  <rect x=\"0.5\" y=\"0.5\" width=\"{:.2}\" height=\"{:.2}\" fill=\"#FFFFFF\" stroke=\"{}\" stroke-width=\"0.75\"/>",
        (w - 1.0).max(1.0),
        (h - 1.0).max(1.0),
        if outer_no_border { "none" } else { "#BFBFBF" }
    );

    let chart_style = sparse_column.is_some();
    let default_tick_sz = (h * 0.034).clamp(7.0, 9.0);
    let val_tick_sz = if chart_style {
        child_ns(plot_area, C_NS, "valAx")
            .and_then(chart_text_size)
            .unwrap_or(default_tick_sz)
    } else {
        default_tick_sz
    };
    let cat_tick_sz = if chart_style {
        child_ns(plot_area, C_NS, "catAx")
            .and_then(chart_text_size)
            .unwrap_or(default_tick_sz)
    } else {
        default_tick_sz
    };
    let title_h = draw_chart_title(&mut svg, chart, theme, w, h).unwrap_or(12.0);
    let show_legend = has_legend && (!series.is_empty());
    let legend_items: Vec<(String, String)> = match kind {
        ChartKind::Pie { .. } => {
            let s0 = &series[0];
            let n = s0.values.len();
            (0..n)
                .map(|i| {
                    let lbl = s0
                        .categories
                        .get(i)
                        .filter(|s| !s.is_empty())
                        .cloned()
                        .unwrap_or_else(|| format!("{}", i + 1));
                    (lbl, palette[i % palette.len()].clone())
                })
                .collect()
        }
        _ => series
            .iter()
            .map(|s| (s.name.clone(), s.color.clone()))
            .collect(),
    };

    let max_leg_chars = legend_items
        .iter()
        .map(|(n, _)| n.chars().count())
        .max()
        .unwrap_or(6);
    let leg_side_w = if show_legend && matches!(legend_pos, "r" | "l" | "tr") {
        ((max_leg_chars as f64) * 5.2 + 28.0).clamp(52.0, w * 0.28)
    } else {
        0.0
    };
    let leg_bot_h = if show_legend && matches!(legend_pos, "b") {
        22.0
    } else {
        0.0
    };
    let leg_top_h = if show_legend && matches!(legend_pos, "t") {
        20.0
    } else {
        0.0
    };


    let is_pie = matches!(kind, ChartKind::Pie { .. });
    let is_horizontal_bar = matches!(
        kind,
        ChartKind::Bar {
            horizontal: true,
            ..
        }
    );
    let pad_left = if is_pie {
        16.0
    } else if is_horizontal_bar {
        68.0
    } else {
        36.0
    } + if legend_pos == "l" { leg_side_w } else { 0.0 };
    let pad_right = 14.0
        + if matches!(legend_pos, "r" | "tr") {
            leg_side_w
        } else {
            0.0
        };
    let pad_top = title_h + leg_top_h + 6.0;
    let hbar_bottom_extra = if is_horizontal_bar
        && !val_ax.as_ref().is_some_and(|a| a.deleted)
        && show_legend
        && legend_pos == "b"
    {
        4.5
    } else {
        0.0
    };
    let pad_bottom = if chart_style {
        cat_tick_sz * 2.55
    } else if is_pie {
        16.0
    } else {
        30.0
    } + leg_bot_h
        + hbar_bottom_extra;

    let chart_box = Rect {
        x: 0.0,
        y: 0.0,
        w,
        h,
    };
    let plot = saved_inner_plot(plot_area, chart_box).unwrap_or(Rect {
        x: pad_left,
        y: pad_top,
        w: (w - pad_left - pad_right).max(40.0),
        h: (h - pad_top - pad_bottom).max(30.0),
    });
    let Rect {
        x: px0,
        y: py0,
        w: pw,
        h: ph,
    } = plot;
    let implicit_grid = GridLines::implicit(theme);
    let value_grid = val_ax.as_ref().map_or(&implicit_grid, |a| &a.grid);

    let tick_sz = default_tick_sz;

    // Отрисовка по типу диаграммы
    match kind {
        ChartKind::Pie { hole_pct } => {
            let s0 = &series[0];
            let sum: f64 = s0.values.iter().map(|v| v.abs()).sum();
            if sum > 0.0 {
                let cx = px0 + pw * 0.5;
                let cy = py0 + ph * 0.5;
                let r_out = (pw.min(ph) * 0.45).max(15.0);
                let r_in = r_out * (hole_pct / 100.0).clamp(0.0, 0.85);
                let mut angle = -std::f64::consts::FRAC_PI_2;
                for (i, &val) in s0.values.iter().enumerate() {
                    let frac = val.abs() / sum;
                    if frac <= 0.0 {
                        continue;
                    }
                    let sweep = frac * 2.0 * std::f64::consts::PI;
                    let a1 = angle;
                    let a2 = angle + sweep;
                    let col = &palette[i % palette.len()];
                    let large = if sweep > std::f64::consts::PI { 1 } else { 0 };
                    let x1 = cx + r_out * a1.cos();
                    let y1 = cy + r_out * a1.sin();
                    let x2 = cx + r_out * a2.cos();
                    let y2 = cy + r_out * a2.sin();
                    if r_in > 1.0 {
                        let ix1 = cx + r_in * a2.cos();
                        let iy1 = cy + r_in * a2.sin();
                        let ix2 = cx + r_in * a1.cos();
                        let iy2 = cy + r_in * a1.sin();
                        let _ = writeln!(
                            svg,
                            "  <path d=\"M {x1:.2} {y1:.2} A {r_out:.2} {r_out:.2} 0 {large} 1 {x2:.2} {y2:.2} L {ix1:.2} {iy1:.2} A {r_in:.2} {r_in:.2} 0 {large} 0 {ix2:.2} {iy2:.2} Z\" fill=\"{col}\" stroke=\"#FFFFFF\" stroke-width=\"1\"/>"
                        );
                    } else {
                        let _ = writeln!(
                            svg,
                            "  <path d=\"M {cx:.2} {cy:.2} L {x1:.2} {y1:.2} A {r_out:.2} {r_out:.2} 0 {large} 1 {x2:.2} {y2:.2} Z\" fill=\"{col}\" stroke=\"#FFFFFF\" stroke-width=\"1\"/>"
                        );
                    }
                    if s0.show_val || s0.show_percent {
                        let mid = (a1 + a2) * 0.5;
                        let lr = if r_in > 1.0 {
                            (r_out + r_in) * 0.5
                        } else {
                            r_out * 0.65
                        };
                        let lx = cx + lr * mid.cos();
                        let ly = cy + lr * mid.sin();
                        let lbl = if s0.show_percent {
                            format!("{:.0}%", frac * 100.0)
                        } else {
                            fmt_tick(val)
                        };
                        let _ = writeln!(
                            svg,
                            "  <text x=\"{lx:.2}\" y=\"{ly:.2}\" dy=\"0.35em\" font-family=\"{font_fam}\" font-size=\"{tick_sz:.1}\" fill=\"#FFFFFF\" font-weight=\"bold\" text-anchor=\"middle\">{}</text>",
                            xml_escape(&lbl)
                        );
                    }
                    angle = a2;
                }
            }
        }
        ChartKind::Scatter => {
            let mut xmin = f64::INFINITY;
            let mut xmax = f64::NEG_INFINITY;
            let mut ymin = f64::INFINITY;
            let mut ymax = f64::NEG_INFINITY;
            for s in &series {
                for &x in &s.x_values {
                    xmin = xmin.min(x);
                    xmax = xmax.max(x);
                }
                for &y in &s.values {
                    ymin = ymin.min(y);
                    ymax = ymax.max(y);
                }
            }
            if !xmin.is_finite() {
                xmin = 0.0;
                xmax = 1.0;
            }
            if !ymin.is_finite() {
                ymin = 0.0;
                ymax = 1.0;
            }
            let (xlo, xhi, xstep) = nice_axis_bounds(xmin, xmax, None, None, None);
            let (ylo, yhi, ystep) = nice_axis_bounds(
                ymin,
                ymax,
                val_ax.as_ref().and_then(|a| a.min),
                val_ax.as_ref().and_then(|a| a.max),
                val_ax.as_ref().and_then(|a| a.major_unit),
            );
            value_grid.draw_linear(&mut svg, plot, false, (ylo, yhi, ystep), false);
            for yv in axis_ticks(ylo, yhi, ystep, 128) {
                let y = py0 + ph - ((yv - ylo) / (yhi - ylo)) * ph;
                let _ = writeln!(
                    svg,
                    "  <text x=\"{:.2}\" y=\"{y:.2}\" dy=\"0.35em\" font-family=\"{font_fam}\" font-size=\"{tick_sz:.1}\" fill=\"#595959\" text-anchor=\"end\">{}</text>",
                    px0 - 5.0,
                    xml_escape(&fmt_tick(yv))
                );
            }
            for xv in axis_ticks(xlo, xhi, xstep, 128) {
                let x = px0 + ((xv - xlo) / (xhi - xlo)) * pw;
                let _ = writeln!(
                    svg,
                    "  <text x=\"{x:.2}\" y=\"{:.2}\" font-family=\"{font_fam}\" font-size=\"{tick_sz:.1}\" fill=\"#595959\" text-anchor=\"middle\">{}</text>",
                    py0 + ph + tick_sz + 4.0,
                    xml_escape(&fmt_tick(xv))
                );
            }
            for s in &series {
                let n = s.x_values.len().min(s.values.len());
                for i in 0..n {
                    let x = px0 + ((s.x_values[i] - xlo) / (xhi - xlo)) * pw;
                    let y = py0 + ph - ((s.values[i] - ylo) / (yhi - ylo)) * ph;
                    let _ = writeln!(
                        svg,
                        "  <circle cx=\"{x:.2}\" cy=\"{y:.2}\" r=\"2.8\" fill=\"{}\"/>",
                        s.color
                    );
                }
            }
        }
        ChartKind::Bar {
            horizontal,
            ref grouping,
            gap_width_pct,
        } => {
            let n_cats = series
                .iter()
                .map(|s| s.values.len().max(s.categories.len()))
                .max()
                .unwrap_or(0);
            if n_cats == 0 {
                return None;
            }
            let cats: Vec<String> = (0..n_cats)
                .map(|i| {
                    series
                        .iter()
                        .find_map(|s| s.categories.get(i).filter(|c| !c.is_empty()).cloned())
                        .unwrap_or_else(|| format!("{}", i + 1))
                })
                .collect();

            let slot_count = sparse_column.as_ref().map_or(n_cats, |c| c.count.max(n_cats));
            let is_stacked = grouping == "stacked" || grouping == "percentStacked";
            let is_pct = grouping == "percentStacked";

            let (mut dmin, mut dmax) = (0.0_f64, 0.0_f64);
            if is_pct {
                dmin = 0.0;
                dmax = 100.0;
            } else if is_stacked {
                for ci in 0..n_cats {
                    let mut pos_s = 0.0;
                    let mut neg_s = 0.0;
                    for s in &series {
                        let v = *s.values.get(ci).unwrap_or(&0.0);
                        if v >= 0.0 {
                            pos_s += v;
                        } else {
                            neg_s += v;
                        }
                    }
                    dmax = dmax.max(pos_s);
                    dmin = dmin.min(neg_s);
                }
            } else {
                for s in &series {
                    for &v in &s.values {
                        dmax = dmax.max(v);
                        dmin = dmin.min(v);
                    }
                }
            }

            let axis_min = val_ax.as_ref().and_then(|a| a.min);
            let axis_max = val_ax.as_ref().and_then(|a| a.max);
            let explicit_step = val_ax.as_ref().and_then(|a| a.major_unit);
            let axis_step = explicit_step.or_else(|| {
                sparse_column.as_ref()?;
                let span = axis_max.unwrap_or(dmax) - axis_min.unwrap_or(dmin);
                let intervals = (ph / (val_tick_sz * 1.6)).floor().max(2.0);
                (span > 0.0).then(|| nice_axis_step(span, intervals))
            });
            let (vlo, vhi, vstep) = if is_pct {
                (0.0, 100.0, 20.0)
            } else {
                nice_axis_bounds(
                    dmin,
                    dmax,
                    axis_min,
                    axis_max,
                    axis_step,
                )
            };

            let val_del = val_ax.as_ref().map(|a| a.deleted).unwrap_or(false);
            let cat_del = cat_ax.as_ref().map(|a| a.deleted).unwrap_or(false);
            value_grid.draw_linear(&mut svg, plot, horizontal, (vlo, vhi, vstep), false);

            if !horizontal {
                let px0 = if chart_style {
                    let label_chars = fmt_tick(vhi).len().max(fmt_tick(vlo).len()) as f64;
                    val_tick_sz * (label_chars * 0.51 + 1.65) + if legend_pos == "l" { leg_side_w } else { 0.0 }
                } else {
                    px0
                };
                let pw = if chart_style {
                    (w - px0 - cat_tick_sz * 1.22 - leg_side_w).max(40.0)
                } else {
                    pw
                };
                // Вертикальные столбцы (Column Chart — классический вид Excel/Word)
                for v in axis_ticks(vlo, vhi, vstep, 128) {
                    let y = py0 + ph - ((v - vlo) / (vhi - vlo)) * ph;
                    if !val_del {
                        let lbl = if is_pct {
                            format!("{:.0}%", v)
                        } else {
                            fmt_tick(v)
                        };
                        let _ = writeln!(
                            svg,
                            "  <text x=\"{:.2}\" y=\"{y:.2}\" dy=\"0.35em\" font-family=\"{font_fam}\" font-size=\"{val_tick_sz:.1}\" fill=\"#404040\" text-anchor=\"end\">{}</text>",
                            px0 - if chart_style { val_tick_sz * 0.92 } else { 5.0 },
                            xml_escape(&lbl)
                        );
                    }
                }
                if !chart_style
                    && let Some(stroke) = val_ax
                        .as_ref()
                        .filter(|a| !a.deleted)
                        .and_then(|a| a.stroke.as_ref())
                {
                    stroke.line(&mut svg, (px0, py0), (px0, py0 + ph));
                }

                let y_zero = py0 + ph - ((0.0 - vlo) / (vhi - vlo)) * ph;
                let cat_w = pw / (slot_count as f64);
                let gap_ratio = (gap_width_pct / 100.0).clamp(0.2, 4.0);
                let n_ser = series.len().max(1);

                for ci in 0..n_cats {
                    let cat_x0 = px0 + (ci as f64) * cat_w;
                    if is_stacked {
                        let bar_w = cat_w / (1.0 + gap_ratio * 0.6);
                        let bx = cat_x0 + (cat_w - bar_w) * 0.5;
                        let total_abs: f64 = if is_pct {
                            series
                                .iter()
                                .map(|s| s.values.get(ci).copied().unwrap_or(0.0).abs())
                                .sum::<f64>()
                                .max(1e-9)
                        } else {
                            1.0
                        };
                        let mut acc_pos = 0.0;
                        let mut acc_neg = 0.0;
                        for s in &series {
                            let raw = *s.values.get(ci).unwrap_or(&0.0);
                            let val = if is_pct { raw / total_abs * 100.0 } else { raw };
                            let (v0, v1) = if val >= 0.0 {
                                let a = acc_pos;
                                acc_pos += val;
                                (a, acc_pos)
                            } else {
                                let a = acc_neg;
                                acc_neg += val;
                                (acc_neg, a)
                            };
                            let y_top = py0 + ph - ((v1 - vlo) / (vhi - vlo)) * ph;
                            let y_bot = py0 + ph - ((v0 - vlo) / (vhi - vlo)) * ph;
                            let bh = (y_bot - y_top).max(0.5);
                            let _ = writeln!(
                                svg,
                                "  <rect x=\"{bx:.2}\" y=\"{y_top:.2}\" width=\"{bar_w:.2}\" height=\"{bh:.2}\" fill=\"{}\"/>",
                                s.color
                            );
                        }
                    } else {
                        let bar_w = cat_w / (n_ser as f64 + gap_ratio);
                        let group_w = bar_w * (n_ser as f64);
                        let gx0 = cat_x0 + (cat_w - group_w) * 0.5;
                        for (si, s) in series.iter().enumerate() {
                            let val = if let Some(cache) = &sparse_column {
                                let Some(&value) = cache.values.get(&ci) else {
                                    continue;
                                };
                                value
                            } else {
                                *s.values.get(ci).unwrap_or(&0.0)
                            };
                            let y_val = py0 + ph - ((val - vlo) / (vhi - vlo)) * ph;
                            let y_top = y_val.min(y_zero);
                            let bh = (y_val - y_zero).abs().max(0.5);
                            let bx = gx0 + (si as f64) * bar_w;
                            let _ = writeln!(
                                svg,
                                "  <rect x=\"{bx:.2}\" y=\"{y_top:.2}\" width=\"{bar_w:.2}\" height=\"{bh:.2}\" fill=\"{}\"/>",
                                s.color
                            );
                            let label = if let Some(cache) = &sparse_column {
                                cache.point_label(ci, val, s.show_val)
                            } else {
                                s.show_val.then(|| fmt_tick(val))
                            };
                            if let Some(label) = label {
                                let label_size = sparse_column.as_ref()
                                    .and_then(|cache| cache.labels)
                                    .and_then(chart_text_size)
                                    .unwrap_or_else(|| (tick_sz - 0.8).max(6.0));
                                let _ = writeln!(
                                    svg,
                                    "  <text x=\"{:.2}\" y=\"{:.2}\" font-family=\"{font_fam}\" font-size=\"{:.1}\" fill=\"#404040\" text-anchor=\"middle\">{}</text>",
                                    bx + bar_w * 0.5,
                                    y_top - if chart_style { label_size * 0.43 } else { 2.5 },
                                    label_size,
                                    xml_escape(&label)
                                );
                            }
                        }
                    }

                    let label = if chart_style {
                        series[0].categories.get(ci).map(String::as_str).unwrap_or("")
                    } else {
                        &cats[ci]
                    };
                    if !cat_del && !label.is_empty() {
                        let cx = cat_x0 + cat_w * 0.5;
                        let _ = writeln!(
                            svg,
                            "  <text x=\"{cx:.2}\" y=\"{:.2}\" font-family=\"{font_fam}\" font-size=\"{cat_tick_sz:.1}\" fill=\"#404040\" text-anchor=\"middle\">{}</text>",
                            py0 + ph + cat_tick_sz + 5.0,
                            xml_escape(label)
                        );
                    }
                }
            } else {
                // Горизонтальные полосы (Bar Chart)
                for v in axis_ticks(vlo, vhi, vstep, 128) {
                    let x = px0 + ((v - vlo) / (vhi - vlo)) * pw;
                    if !val_del {
                        let tick_y = (py0 + ph + tick_sz + 4.0).min(h - 2.0);
                        let _ = writeln!(
                            svg,
                            "  <text x=\"{x:.2}\" y=\"{tick_y:.2}\" font-family=\"{font_fam}\" font-size=\"{tick_sz:.1}\" fill=\"#404040\" text-anchor=\"middle\">{}</text>",
                            xml_escape(&fmt_tick(v))
                        );
                    }
                }
                let x_zero = px0 + ((0.0_f64.clamp(vlo, vhi) - vlo) / (vhi - vlo)) * pw;
                let cat_h = ph / (n_cats as f64);
                let n_ser = series.len().max(1);
                let gap_ratio = (gap_width_pct / 100.0).clamp(0.2, 4.0);
                for ci in 0..n_cats {
                    // По ECMA-376/Excel горизонтальный barChart при minMax рисует категории снизу вверх.
                    let cat_y0 = py0 + ((n_cats - 1 - ci) as f64) * cat_h;
                    let bar_h = cat_h / (n_ser as f64 + gap_ratio);
                    let group_h = bar_h * (n_ser as f64);
                    let gy0 = cat_y0 + (cat_h - group_h) * 0.5;
                    for (si, s) in series.iter().enumerate() {
                        let val = *s.values.get(ci).unwrap_or(&0.0);
                        let x_val = px0 + ((val - vlo) / (vhi - vlo)) * pw;
                        let x_left = x_val.min(x_zero);
                        let bw = (x_val - x_zero).abs().max(0.5);
                        let by = gy0 + ((n_ser - 1 - si) as f64) * bar_h;
                        let _ = writeln!(
                            svg,
                            "  <rect x=\"{x_left:.2}\" y=\"{by:.2}\" width=\"{bw:.2}\" height=\"{bar_h:.2}\" fill=\"{}\"/>",
                            s.color
                        );
                    }
                    if !cat_del {
                        let _ = writeln!(
                            svg,
                            "  <text x=\"{:.2}\" y=\"{:.2}\" dy=\"0.35em\" font-family=\"{font_fam}\" font-size=\"{tick_sz:.1}\" fill=\"#404040\" text-anchor=\"end\">{}</text>",
                            px0 - 5.0,
                            cat_y0 + cat_h * 0.5,
                            xml_escape(&cats[ci])
                        );
                    }
                }
            }
        }
        ChartKind::Line { ref grouping } | ChartKind::Area { ref grouping } => {
            let is_area = matches!(kind, ChartKind::Area { .. });
            let _ = grouping;
            let n_cats = series
                .iter()
                .map(|s| s.values.len().max(s.categories.len()))
                .max()
                .unwrap_or(0);
            if n_cats == 0 {
                return None;
            }
            let cats: Vec<String> = (0..n_cats)
                .map(|i| {
                    series
                        .iter()
                        .find_map(|s| s.categories.get(i).filter(|c| !c.is_empty()).cloned())
                        .unwrap_or_else(|| format!("{}", i + 1))
                })
                .collect();
            let mut dmin = 0.0_f64;
            let mut dmax = 0.0_f64;
            for s in &series {
                for &v in &s.values {
                    dmin = dmin.min(v);
                    dmax = dmax.max(v);
                }
            }
            let (vlo, vhi, vstep) = nice_axis_bounds(
                dmin,
                dmax,
                val_ax.as_ref().and_then(|a| a.min),
                val_ax.as_ref().and_then(|a| a.max),
                val_ax.as_ref().and_then(|a| a.major_unit),
            );
            value_grid.draw_linear(&mut svg, plot, false, (vlo, vhi, vstep), false);
            for v in axis_ticks(vlo, vhi, vstep, 128) {
                let y = py0 + ph - ((v - vlo) / (vhi - vlo)) * ph;
                let _ = writeln!(
                    svg,
                    "  <line x1=\"{px0:.2}\" y1=\"{y:.2}\" x2=\"{:.2}\" y2=\"{y:.2}\" stroke=\"#D9D9D9\" stroke-width=\"0.6\"/>",
                    px0 + pw
                );
                let _ = writeln!(
                    svg,
                    "  <text x=\"{:.2}\" y=\"{y:.2}\" dy=\"0.35em\" font-family=\"{font_fam}\" font-size=\"{tick_sz:.1}\" fill=\"#404040\" text-anchor=\"end\">{}</text>",
                    px0 - 5.0,
                    xml_escape(&fmt_tick(v))
                );
            }
            let cat_w = pw / (n_cats as f64);
            let y_base = py0 + ph - ((0.0 - vlo) / (vhi - vlo)) * ph;
            for ci in 0..n_cats {
                let cx = px0 + (ci as f64 + 0.5) * cat_w;
                let _ = writeln!(
                    svg,
                    "  <text x=\"{cx:.2}\" y=\"{:.2}\" font-family=\"{font_fam}\" font-size=\"{tick_sz:.1}\" fill=\"#404040\" text-anchor=\"middle\">{}</text>",
                    py0 + ph + tick_sz + 5.0,
                    xml_escape(&cats[ci])
                );
            }
            for s in &series {
                if s.values.is_empty() {
                    continue;
                }
                let mut pts = Vec::new();
                for (ci, &val) in s.values.iter().enumerate() {
                    let x = px0 + (ci as f64 + 0.5) * cat_w;
                    let y = py0 + ph - ((val - vlo) / (vhi - vlo)) * ph;
                    pts.push((x, y));
                }
                let pts_str: String = pts
                    .iter()
                    .map(|(x, y)| format!("{x:.2},{y:.2}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                if is_area && pts.len() >= 2 {
                    let first_x = pts[0].0;
                    let last_x = pts[pts.len() - 1].0;
                    let _ = writeln!(
                        svg,
                        "  <polygon points=\"{first_x:.2},{y_base:.2} {pts_str} {last_x:.2},{y_base:.2}\" fill=\"{}\" fill-opacity=\"0.35\"/>",
                        s.color
                    );
                }
                let _ = writeln!(
                    svg,
                    "  <polyline points=\"{pts_str}\" fill=\"none\" stroke=\"{}\" stroke-width=\"1.8\"/>",
                    s.color
                );
                if !is_area && s.line_markers {
                    let radius = s.marker_size.map_or(2.4, |size| f64::from(size) * 0.5);
                    for (x, y) in pts {
                        let _ = writeln!(
                            svg,
                            "  <circle cx=\"{x:.2}\" cy=\"{y:.2}\" r=\"{radius:.2}\" fill=\"{}\"/>",
                            s.color
                        );
                    }
                }
            }
        }
    }

    // Отрисовка легенды
    if show_legend && !legend_items.is_empty() {
        let leg_sz = (tick_sz - 0.5).clamp(6.8, 8.5);
        if matches!(legend_pos, "r" | "tr" | "l") {
            let lx = if legend_pos == "l" {
                10.0
            } else {
                w - leg_side_w + 6.0
            };
            let row_h = (leg_sz + 5.5).max(13.0);
            let total_h = (legend_items.len() as f64) * row_h;
            let start_y = py0 + ((ph - total_h) * 0.5).max(4.0);
            for (i, (name, color)) in legend_items.iter().enumerate() {
                let ry = start_y + (i as f64) * row_h;
                let _ = writeln!(
                    svg,
                    "  <rect x=\"{lx:.2}\" y=\"{:.2}\" width=\"6.5\" height=\"6.5\" fill=\"{color}\"/>",
                    ry - 3.25
                );
                let _ = writeln!(
                    svg,
                    "  <text x=\"{:.2}\" y=\"{ry:.2}\" dy=\"0.35em\" font-family=\"{font_fam}\" font-size=\"{leg_sz:.1}\" fill=\"#404040\">{}</text>",
                    lx + 10.5,
                    xml_escape(name)
                );
            }
        } else {
            // Сверху или снизу в одну строку
            let ly = if legend_pos == "t" {
                title_h + 10.0
            } else {
                h - 10.0
            };
            let step_x = (w - 30.0) / (legend_items.len() as f64);
            for (i, (name, color)) in legend_items.iter().enumerate() {
                let lx = 18.0 + (i as f64) * step_x;
                let _ = writeln!(
                    svg,
                    "  <rect x=\"{lx:.2}\" y=\"{:.2}\" width=\"6.5\" height=\"6.5\" fill=\"{color}\"/>",
                    ly - 3.25
                );
                let _ = writeln!(
                    svg,
                    "  <text x=\"{:.2}\" y=\"{ly:.2}\" dy=\"0.35em\" font-family=\"{font_fam}\" font-size=\"{leg_sz:.1}\" fill=\"#404040\">{}</text>",
                    lx + 10.0,
                    xml_escape(name)
                );
            }
        }
    }

    svg.push_str("</svg>\n");
    Some(svg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_categories_retain_label_spacing() {
        for (cache, expected) in [("strCache", " 2024 "), ("strLit", " 2024 "), ("numCache", "2024")] {
            let xml = format!(
                r#"<c:cat xmlns:c="{C_NS}"><c:{cache}>
                    <c:pt idx="0"><c:v> 2024 </c:v></c:pt>
                    <c:pt idx="2"><c:v>   </c:v></c:pt>
                </c:{cache}></c:cat>"#
            );
            let doc = Document::parse(&xml).unwrap();
            assert_eq!(extract_str_points(doc.root_element()), [expected, "", ""]);
        }
    }

    #[test]
    fn automatic_lower_bound_respects_an_authored_upper_bound() {
        assert_eq!(
            nice_axis_bounds(2.0, 10.0, None, Some(-3.0), Some(1.0)),
            (-4.0, -3.0, 1.0)
        );
    }

    #[test]
    fn implicit_single_series_uses_its_monochromatic_style_accent() {
        let xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"
            xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"
            xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006"
            xmlns:c14="http://schemas.microsoft.com/office/drawing/2007/8/2/chart">
          <mc:AlternateContent>
            <mc:Choice Requires="c14"><c14:style val="107"/></mc:Choice>
            <mc:Fallback><c:style val="7"/></mc:Fallback>
          </mc:AlternateContent>
          <c:chart><c:plotArea><c:barChart><c:ser><c:idx val="0"/></c:ser></c:barChart></c:plotArea></c:chart>
        </c:chartSpace>"#;
        let theme = crate::styles::parse_theme(&HashMap::new());
        let palette = chart_palette(&theme);
        let color = |xml: &str| {
            let document = Document::parse(xml).unwrap();
            let group = desc_ns(document.root_element(), C_NS, "barChart").unwrap();
            parse_series_list(group, &palette, &theme, false)[0].color.clone()
        };
        assert_eq!(color(xml), palette[4]);
        let explicit = xml.replace(
            r#"<c:idx val="0"/>"#,
            r#"<c:spPr><a:solidFill><a:srgbClr val="238AD3"/></a:solidFill></c:spPr>"#,
        );
        assert_eq!(color(&explicit), "#238AD3");
        let varying = xml.replace("<c:barChart>", r#"<c:barChart><c:varyColors val="1"/>"#);
        assert_eq!(color(&varying), palette[0]);
    }


    #[test]
    fn render_chart_svg_wraps_long_title_into_multiple_text_nodes() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart"
              xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <c:chart>
    <c:title><c:tx><c:rich><a:p><a:r><a:t>Очень длинный заголовок столбчатой диаграммы для проверки автоматического переноса строк внутри SVG viewBox</a:t></a:r></a:p></c:rich></c:tx></c:title>
    <c:plotArea>
      <c:barChart>
        <c:barDir val="col"/>
        <c:grouping val="clustered"/>
        <c:ser>
          <c:idx val="0"/><c:order val="0"/>
          <c:tx><c:v>Показатель</c:v></c:tx>
          <c:cat><c:strRef><c:strCache><c:pt idx="0"><c:v>2024</c:v></c:pt><c:pt idx="1"><c:v>2025</c:v></c:pt></c:strCache></c:strRef></c:cat>
          <c:val><c:numRef><c:numCache><c:pt idx="0"><c:v>10</c:v></c:pt><c:pt idx="1"><c:v>25</c:v></c:pt></c:numCache></c:numRef></c:val>
        </c:ser>
      </c:barChart>
    </c:plotArea>
  </c:chart>
</c:chartSpace>"#;
        let theme = crate::styles::parse_theme(&HashMap::new());
        let svg = render_chart_svg(xml.as_bytes(), &theme, 260.0, 180.0)
            .expect("valid bar chart must produce SVG");
        let bold_title_lines = svg.matches("font-weight=\"bold\"").count();
        assert!(
            bold_title_lines >= 2,
            "long chart title must render as >=2 bold <text> lines, got {bold_title_lines}:\n{svg}"
        );
    }

    #[test]
    fn chart_title_inherits_default_text_and_respects_run_overrides() {
        let chart = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}">
            <c:chart><c:title><c:tx><c:rich><a:p><a:pPr><a:defRPr sz="1400" b="0">
            <a:solidFill><a:srgbClr val="595959"/></a:solidFill></a:defRPr></a:pPr>
            <a:r><a:t>First </a:t></a:r>
            <a:r><a:rPr i="1" b="1"><a:latin typeface="+mj-lt"/></a:rPr><a:t>run</a:t></a:r>
            <a:br/><a:r><a:t>Second line</a:t></a:r>
            </a:p></c:rich></c:tx></c:title></c:chart></c:chartSpace>"#
        );
        let doc = Document::parse(&chart).unwrap();
        let mut theme = crate::styles::parse_theme(&HashMap::new());
        theme.minor_latin = "Aptos".to_owned();
        theme.major_latin = "Aptos Display".to_owned();
        let mut svg = "<svg>".to_owned();
        draw_chart_title(
            &mut svg,
            child_ns(doc.root_element(), C_NS, "chart").unwrap(),
            &theme,
            320.0,
            180.0,
        )
        .unwrap();
        svg.push_str("</svg>");
        let doc = Document::parse(&svg).unwrap();
        let lines: Vec<_> = doc
            .root_element()
            .children()
            .filter(Node::is_element)
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text(), Some("First "));
        assert_eq!(lines[1].text(), Some("Second line"));
        assert_eq!(lines[0].attribute("font-weight"), Some("normal"));
        assert_eq!(lines[0].attribute("font-size"), Some("14.00"));
        assert_eq!(lines[0].attribute("fill"), Some("#595959"));
        assert!(
            lines[0]
                .attribute("font-family")
                .unwrap()
                .starts_with("Aptos,")
        );
        let span = lines[0].children().find(Node::is_element).unwrap();
        assert_eq!(span.text(), Some("run"));
        assert_eq!(span.attribute("font-weight"), Some("bold"));
        assert_eq!(span.attribute("font-style"), Some("italic"));
        assert!(
            span.attribute("font-family")
                .unwrap()
                .starts_with("Aptos Display,")
        );
    }

    #[test]
    fn render_chart_svg_returns_none_for_malformed_or_empty_xml() {
        let theme = crate::styles::parse_theme(&HashMap::new());
        assert!(render_chart_svg(b"not xml", &theme, 200.0, 150.0).is_none());
        assert!(render_chart_svg(b"<c:chartSpace/>", &theme, 200.0, 150.0).is_none());
    }

    #[test]
    fn nice_axis_bounds_matches_excel_headroom_threshold() {
        assert_eq!(nice_axis_bounds(3.0, 78.0, None, None, None), (0.0, 90.0, 10.0));
        assert_eq!(nice_axis_bounds(0.0, 118.0, None, None, None), (0.0, 140.0, 20.0));
        assert_eq!(nice_axis_bounds(0.0, 100.0, None, None, None), (0.0, 120.0, 20.0));
        assert_eq!(nice_axis_bounds(0.0, 95.0, None, None, None), (0.0, 100.0, 10.0));
        assert_eq!(
            nice_axis_bounds_with_mode(2.0, 136.0, None, None, None, true),
            (0.0, 140.0, 20.0)
        );
        assert_eq!(
            nice_axis_bounds_with_mode(20.4, 90.0, None, None, None, true),
            (0.0, 90.0, 10.0)
        );
    }

    #[test]
    fn horizontal_bar_chart_with_bottom_legend_leaves_room_above_bottom_edge() {
        let theme = crate::styles::parse_theme(&HashMap::new());
        let xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <c:chart>
    <c:autoTitleDeleted val="1"/>
    <c:plotArea>
      <c:barChart>
        <c:barDir val="bar"/><c:grouping val="clustered"/>
        <c:ser>
          <c:idx val="0"/><c:order val="0"/>
          <c:tx><c:v>Series A</c:v></c:tx>
          <c:cat><c:strRef><c:strCache>
            <c:pt idx="0"><c:v>Alpha</c:v></c:pt>
            <c:pt idx="1"><c:v>Beta</c:v></c:pt>
            <c:pt idx="2"><c:v>Gamma</c:v></c:pt>
            <c:pt idx="3"><c:v>Delta</c:v></c:pt>
            <c:pt idx="4"><c:v>Epsilon</c:v></c:pt>
          </c:strCache></c:strRef></c:cat>
          <c:val><c:numRef><c:numCache>
            <c:pt idx="0"><c:v>10</c:v></c:pt>
            <c:pt idx="1"><c:v>20</c:v></c:pt>
            <c:pt idx="2"><c:v>30</c:v></c:pt>
            <c:pt idx="3"><c:v>25</c:v></c:pt>
            <c:pt idx="4"><c:v>15</c:v></c:pt>
          </c:numCache></c:numRef></c:val>
        </c:ser>
        <c:axId val="1"/><c:axId val="2"/>
      </c:barChart>
      <c:catAx><c:axId val="1"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="l"/><c:crossAx val="2"/></c:catAx>
      <c:valAx><c:axId val="2"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="b"/><c:crossAx val="1"/></c:valAx>
    </c:plotArea>
    <c:legend><c:legendPos val="b"/><c:overlay val="0"/></c:legend>
  </c:chart>
</c:chartSpace>"#;
        let h = 253.05;
        let svg = render_chart_svg(xml.as_bytes(), &theme, 464.39, h).unwrap();
        let extract_y = |label: &str| -> f64 {
            let needle = format!(">{label}</text>");
            let end = svg.find(&needle).unwrap_or_else(|| panic!("missing label {label}"));
            let tag_start = svg[..end].rfind("<text").unwrap();
            let tag = &svg[tag_start..end];
            let y_idx = tag.find(" y=\"").unwrap() + 4;
            let y_end = tag[y_idx..].find('"').unwrap() + y_idx;
            tag[y_idx..y_end].parse::<f64>().unwrap()
        };
        let y_eps = extract_y("Epsilon");
        let y_del = extract_y("Delta");
        let pitch = y_del - y_eps;
        assert!(
            pitch < 39.8,
            "horizontal bar chart pitch too tall ({pitch:.2}pt); bottom axis pad must match Excel"
        );
        let y_alpha = extract_y("Alpha");
        assert!(
            y_alpha < h - 40.0,
            "lowest category label too close to chart bottom: {y_alpha:.2}"
        );
    }

    #[test]
    fn chartex_space_returns_none_gracefully_without_panicking() {
        let xml = r#"<cx:chartSpace xmlns:cx="http://schemas.microsoft.com/office/drawing/2014/chartex">
            <cx:chart><cx:plotArea><cx:plotAreaRegion><cx:series layoutId="waterfall"/></cx:plotAreaRegion></cx:plotArea></cx:chart>
        </cx:chartSpace>"#;
        let theme = crate::styles::parse_theme(&HashMap::new());
        assert!(render_chart_svg(xml.as_bytes(), &theme, 320.0, 200.0).is_none());
    }

    #[test]
    fn multi_level_string_cache_categories_render_hierarchical_labels() {
        let theme = crate::styles::parse_theme(&HashMap::new());
        let xml = r#"<c:chartSpace xmlns:c="http://schemas.openxmlformats.org/drawingml/2006/chart" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main">
  <c:chart>
    <c:autoTitleDeleted val="1"/>
    <c:plotArea>
      <c:barChart>
        <c:barDir val="col"/><c:grouping val="clustered"/>
        <c:ser>
          <c:idx val="0"/><c:order val="0"/>
          <c:tx><c:v>Revenue</c:v></c:tx>
          <c:cat><c:multiLvlStrRef><c:multiLvlStrCache>
            <c:ptCount val="4"/>
            <c:lvl>
              <c:pt idx="0"><c:v>Q1</c:v></c:pt>
              <c:pt idx="1"><c:v>Q2</c:v></c:pt>
              <c:pt idx="2"><c:v>Q3</c:v></c:pt>
              <c:pt idx="3"><c:v>Q4</c:v></c:pt>
            </c:lvl>
            <c:lvl>
              <c:pt idx="0"><c:v>2025</c:v></c:pt>
              <c:pt idx="2"><c:v>2026</c:v></c:pt>
            </c:lvl>
          </c:multiLvlStrCache></c:multiLvlStrRef></c:cat>
          <c:val><c:numRef><c:numCache>
            <c:pt idx="0"><c:v>10</c:v></c:pt>
            <c:pt idx="1"><c:v>15</c:v></c:pt>
            <c:pt idx="2"><c:v>20</c:v></c:pt>
            <c:pt idx="3"><c:v>25</c:v></c:pt>
          </c:numCache></c:numRef></c:val>
        </c:ser>
        <c:axId val="1"/><c:axId val="2"/>
      </c:barChart>
      <c:catAx><c:axId val="1"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="b"/><c:crossAx val="2"/></c:catAx>
      <c:valAx><c:axId val="2"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:delete val="0"/><c:axPos val="l"/><c:crossAx val="1"/></c:valAx>
    </c:plotArea>
  </c:chart>
</c:chartSpace>"#;
        let svg = render_chart_svg(xml.as_bytes(), &theme, 400.0, 220.0)
            .expect("multi-level bar chart must render");
        assert!(svg.contains("Q1 2025"), "expected merged Q1 2025 label: {svg}");
        assert!(svg.contains("Q3 2026"), "expected merged Q3 2026 label: {svg}");
        assert!(svg.contains(">Q2<"), "expected Q2 label: {svg}");
    }
}
