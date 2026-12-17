//! DrawingML chart groups with formatted axes, labels, legends and error bars.

use super::appearance::{
    GridLines, OuterShadow, Rect, ShapeFill, Stroke, TextStyle, axis_ticks, draw_chart_background,
    draw_chart_title, draw_grid, draw_shape_background, emit_shape_fill_paint, font_width,
    next_chart_def_id, read_sp_fill, saved_inner_plot, saved_manual_box, solid_fill_color,
};
use super::features::{
    DataLabels, ErrorAxis, ErrorBars, LabelPosition, LabelVisual, cache_format, format_value,
    is_date, number_format,
};
use super::{
    A_NS, AxisSpec, C_NS, Series, c_bool_attr, c_val_attr, child_ns, extract_num_points,
    extract_str_points, is_ns, next_nice_step, nice_axis_bounds_with_mode, parse_axis,
    parse_series_list_blanks, resolve_drawing_color, xml_escape,
};
use crate::styles::Theme;
use roxmltree::Node;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::f64::consts::{FRAC_PI_2, TAU};
use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Bar,
    Line,
    Area,
    Scatter,
    Bubble,
    Radar,
    Pie,
    SplitPie,
}

fn kind(n: Node) -> Option<Kind> {
    if n.tag_name().namespace() != Some(C_NS) {
        return None;
    }
    Some(match n.tag_name().name() {
        "barChart" | "bar3DChart" => Kind::Bar,
        "lineChart" | "line3DChart" => Kind::Line,
        "areaChart" | "area3DChart" => Kind::Area,
        "scatterChart" => Kind::Scatter,
        "bubbleChart" => Kind::Bubble,
        "radarChart" => Kind::Radar,
        "pieChart" | "pie3DChart" | "doughnutChart" => Kind::Pie,
        "ofPieChart" => Kind::SplitPie,
        _ => return None,
    })
}

#[derive(Clone, Copy)]
enum Trend {
    Linear,
    Exponential,
    MovingAverage(usize),
}

fn trend(n: Node) -> Option<Trend> {
    Some(match c_val_attr(n, "trendlineType")? {
        "linear" => Trend::Linear,
        "exp" => Trend::Exponential,
        "movingAvg" => Trend::MovingAverage(
            c_val_attr(n, "period")
                .and_then(|s| s.parse().ok())
                .unwrap_or(2)
                .max(2),
        ),
        _ => return None,
    })
}

struct PlotSeries<'a> {
    data: Series,
    colors: HashMap<usize, String>,
    series_fill: Option<ShapeFill>,
    point_fills: HashMap<usize, ShapeFill>,
    series_shadow: Option<OuterShadow>,
    point_shadows: HashMap<usize, OuterShadow>,
    point_strokes: HashMap<usize, Stroke>,
    point_no_stroke: HashSet<usize>,
    series_no_stroke: bool,
    series_explosion: f64,
    point_explosions: HashMap<usize, f64>,
    sizes: Vec<f64>,
    trends: Vec<Trend>,
    labels: DataLabels<'a>,
    errors: Vec<ErrorBars>,
    line_stroke: Option<Stroke>,
    smooth: bool,
    bar_stroke: Option<Stroke>,
}

impl PlotSeries<'_> {
    fn color(&self, i: usize) -> &str {
        self.colors.get(&i).unwrap_or(&self.data.color)
    }

    fn fill_for(&self, i: usize) -> Option<&ShapeFill> {
        self.point_fills.get(&i).or(self.series_fill.as_ref())
    }

    fn shadow_for(&self, i: usize) -> Option<&OuterShadow> {
        self.point_shadows.get(&i).or(self.series_shadow.as_ref())
    }

    fn explosion_for(&self, i: usize) -> f64 {
        self.point_explosions
            .get(&i)
            .copied()
            .unwrap_or(self.series_explosion)
    }
}

struct Group<'a, 'i> {
    node: Node<'a, 'i>,
    kind: Kind,
    series: Vec<PlotSeries<'a>>,
    x_axis: &'a str,
    y_axis: &'a str,
    x_format: Option<&'a str>,
    y_format: Option<&'a str>,
    date1904: bool,
    drop_lines: Option<Stroke>,
}

impl Group<'_, '_> {
    fn numeric_x(&self) -> bool {
        matches!(self.kind, Kind::Scatter | Kind::Bubble)
    }

    fn horizontal(&self) -> bool {
        self.kind == Kind::Bar && c_val_attr(self.node, "barDir") == Some("bar")
    }

    fn stacked(&self) -> bool {
        matches!(
            c_val_attr(self.node, "grouping"),
            Some("stacked" | "percentStacked")
        )
    }

    fn values(&self) -> Vec<Vec<f64>> {
        let mut result: Vec<_> = self.series.iter().map(|s| s.data.values.clone()).collect();
        if c_val_attr(self.node, "grouping") == Some("percentStacked") {
            let columns = result.iter().map(Vec::len).max().unwrap_or(0);
            for i in 0..columns {
                let (positive, negative) = signed_totals(&result, i);
                for v in result.iter_mut().filter_map(|s| s.get_mut(i)) {
                    let denominator = if *v >= 0.0 { positive } else { -negative };
                    if denominator > 0.0 {
                        *v /= denominator;
                    }
                }
            }
        }
        result
    }

    fn percent_stacked(&self) -> bool {
        c_val_attr(self.node, "grouping") == Some("percentStacked")
    }

    fn is_3d(&self) -> bool {
        matches!(
            self.node.tag_name().name(),
            "bar3DChart" | "line3DChart" | "area3DChart"
        )
    }

    fn errors(&self, axis: ErrorAxis) -> impl Iterator<Item = f64> + '_ {
        self.series.iter().flat_map(move |ser| {
            let values = if axis == ErrorAxis::X {
                &ser.data.x_values
            } else {
                &ser.data.values
            };
            ser.errors
                .iter()
                .filter(move |e| e.axis == axis)
                .flat_map(move |e| {
                    values
                        .iter()
                        .enumerate()
                        .filter(|(_, value)| value.is_finite())
                        .flat_map(move |(i, &value)| {
                            let (lo, hi) = e.limits(i, value);
                            [lo, hi]
                        })
                })
        })
    }

    fn y_domain(&self) -> Vec<f64> {
        let values = self.values();
        if self.stacked() {
            let columns = values.iter().map(Vec::len).max().unwrap_or(0);
            (0..columns)
                .flat_map(|i| {
                    let (a, b) = signed_totals(&values, i);
                    [a, b]
                })
                .collect()
        } else {
            values.into_iter().flatten().collect()
        }
    }
}

fn signed_totals(values: &[Vec<f64>], i: usize) -> (f64, f64) {
    values
        .iter()
        .filter_map(|s| s.get(i))
        .filter(|v| v.is_finite())
        .fold((0.0, 0.0), |(pos, neg), &v| {
            if v >= 0.0 {
                (pos + v, neg)
            } else {
                (pos, neg + v)
            }
        })
}

fn parse_group<'a, 'i>(
    node: Node<'a, 'i>,
    kind: Kind,
    axes: &HashMap<&str, Node<'a, 'i>>,
    theme: &Theme,
    palette: &[String],
    date1904: bool,
    blanks_as_zero: bool,
) -> Group<'a, 'i> {
    let numeric_x = matches!(kind, Kind::Scatter | Kind::Bubble);
    let ids: Vec<_> = node
        .children()
        .filter(|n| is_ns(*n, C_NS, "axId"))
        .filter_map(|n| n.attribute("val"))
        .collect();
    let y_axis = ids
        .iter()
        .copied()
        .find(|id| {
            axes.get(id).is_some_and(|&n| {
                is_ns(n, C_NS, "valAx")
                    && (!numeric_x || matches!(c_val_attr(n, "axPos"), Some("l" | "r")))
            })
        })
        .or_else(|| ids.get(1).copied())
        .unwrap_or("");
    let x_axis = ids.iter().copied().find(|id| *id != y_axis).unwrap_or("");
    let source_format = |names: &[&str]| {
        node.children()
            .filter(|n| is_ns(*n, C_NS, "ser"))
            .find_map(|ser| {
                names
                    .iter()
                    .find_map(|name| child_ns(ser, C_NS, name).and_then(cache_format))
            })
    };
    let x_format = axes
        .get(x_axis)
        .and_then(|&n| number_format(n))
        .or_else(|| source_format(&["xVal", "cat"]));
    let y_format = axes
        .get(y_axis)
        .and_then(|&n| number_format(n))
        .or_else(|| source_format(&["yVal", "val"]));
    let smooth_default = match kind {
        Kind::Line => c_bool_attr(node, "smooth", false),
        Kind::Scatter => matches!(c_val_attr(node, "scatterStyle"), Some("smooth" | "smoothMarker")),
        _ => false,
    };
    let series = parse_series_list_blanks(node, palette, theme, numeric_x, blanks_as_zero)
        .into_iter()
        .zip(node.children().filter(|n| is_ns(*n, C_NS, "ser")))
        .filter(|(data, _)| data.values.iter().any(|v| v.is_finite()))
        .map(|(mut data, ser)| {
            let cat_format = axes
                .get(x_axis)
                .and_then(|&n| number_format(n))
                .or_else(|| child_ns(ser, C_NS, "cat").and_then(cache_format));
            if let Some(code) = cat_format {
                for label in &mut data.categories {
                    if let Ok(value) = label.parse() {
                        *label = format_value(value, Some(code), date1904);
                    }
                }
            }
            let labels = DataLabels::new(
                node,
                ser,
                matches!(kind, Kind::Pie | Kind::SplitPie),
                date1904,
                theme,
            );
            let line_stroke = Stroke::series_line(ser, theme, &data.color);
            let bar_stroke = (kind == Kind::Bar)
                .then(|| Stroke::border(ser, theme))
                .flatten();
            let errors = ser
                .children()
                .filter(|n| is_ns(*n, C_NS, "errBars"))
                .filter_map(|n| ErrorBars::parse_styled(n, &data.x_values, &data.values, theme))
                .collect();
            let colors = ser
                .children()
                .filter(|n| is_ns(*n, C_NS, "dPt"))
                .filter_map(|p| {
                    let index = c_val_attr(p, "idx")?.parse().ok()?;
                    let sp = child_ns(p, C_NS, "spPr")?;
                    let color = child_ns(sp, A_NS, "solidFill")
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
                        })?;
                    Some((index, color))
                })
                .collect();
            let series_fill = read_sp_fill(ser, theme);
            let series_shadow = OuterShadow::read(ser, theme);
            let series_no_stroke = child_ns(ser, C_NS, "spPr")
                .and_then(|sp| child_ns(sp, A_NS, "ln"))
                .is_some_and(|ln| child_ns(ln, A_NS, "noFill").is_some());
            let point_fills: HashMap<usize, ShapeFill> = ser
                .children()
                .filter(|n| is_ns(*n, C_NS, "dPt"))
                .filter_map(|p| {
                    let index = c_val_attr(p, "idx")?.parse().ok()?;
                    Some((index, read_sp_fill(p, theme)?))
                })
                .collect();
            let point_shadows: HashMap<usize, OuterShadow> = ser
                .children()
                .filter(|n| is_ns(*n, C_NS, "dPt"))
                .filter_map(|p| {
                    let index = c_val_attr(p, "idx")?.parse().ok()?;
                    Some((index, OuterShadow::read(p, theme)?))
                })
                .collect();
            let point_strokes = ser
                .children()
                .filter(|n| is_ns(*n, C_NS, "dPt"))
                .filter_map(|p| {
                    let index = c_val_attr(p, "idx")?.parse().ok()?;
                    Some((index, Stroke::border(p, theme)?))
                })
                .collect();
            let point_no_stroke: HashSet<usize> = ser
                .children()
                .filter(|n| is_ns(*n, C_NS, "dPt"))
                .filter_map(|p| {
                    let index = c_val_attr(p, "idx")?.parse().ok()?;
                    let no_fill = child_ns(p, C_NS, "spPr")
                        .and_then(|sp| child_ns(sp, A_NS, "ln"))
                        .is_some_and(|ln| child_ns(ln, A_NS, "noFill").is_some());
                    no_fill.then_some(index)
                })
                .collect();
            let series_explosion = c_val_attr(ser, "explosion")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(0.0)
                .clamp(0.0, 200.0);
            let point_explosions: HashMap<usize, f64> = ser
                .children()
                .filter(|n| is_ns(*n, C_NS, "dPt"))
                .filter_map(|p| {
                    let index = c_val_attr(p, "idx")?.parse().ok()?;
                    let exp = c_val_attr(p, "explosion")?
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite())?
                        .clamp(0.0, 200.0);
                    Some((index, exp))
                })
                .collect();
            let sizes = child_ns(ser, C_NS, "bubbleSize")
                .map(extract_num_points)
                .unwrap_or_default();
            let trends = ser
                .children()
                .filter(|n| is_ns(*n, C_NS, "trendline"))
                .filter_map(trend)
                .collect();
            PlotSeries {
                data,
                colors,
                series_fill,
                point_fills,
                series_shadow,
                point_shadows,
                point_strokes,
                point_no_stroke,
                series_no_stroke,
                series_explosion,
                point_explosions,
                sizes,
                trends,
                labels,
                errors,
                line_stroke,
                smooth: c_bool_attr(ser, "smooth", smooth_default),
                bar_stroke,
            }
        })
        .collect();
    Group {
        node,
        kind,
        series,
        x_axis,
        y_axis,
        x_format,
        y_format,
        date1904,
        drop_lines: child_ns(node, C_NS, "dropLines").and_then(|n| Stroke::axis(n, theme)),
    }
}

fn orientation(axis: Option<Node>) -> bool {
    axis.and_then(|n| child_ns(n, C_NS, "scaling"))
        .and_then(|n| c_val_attr(n, "orientation"))
        == Some("maxMin")
}

struct Scale {
    lo: f64,
    hi: f64,
    step: f64,
    base: Option<f64>,
    reverse: bool,
    axis: Option<AxisSpec>,
    picture: Option<String>,
    date1904: bool,
    labels: bool,
    tick_style: TextStyle,
    data_min: f64,
    data_max: f64,
    explicit_min: Option<f64>,
    explicit_max: Option<f64>,
    is_3d: bool,
}

impl Scale {
    #[cfg(test)]
    fn new(node: Option<Node>, v: impl IntoIterator<Item = f64>) -> Self {
        let theme = crate::styles::parse_theme(&HashMap::new());
        Self::formatted(node, v, None, false, false, false, &theme)
    }

    fn formatted(
        node: Option<Node>,
        v: impl IntoIterator<Item = f64>,
        source: Option<&str>,
        date1904: bool,
        normalized: bool,
        is_3d: bool,
        theme: &Theme,
    ) -> Self {
        let picture = node.and_then(number_format).or(source);
        let date = picture.is_some_and(is_date);
        let labels = node.and_then(|n| c_val_attr(n, "tickLblPos")) != Some("none");
        let base = node
            .and_then(|n| child_ns(n, C_NS, "scaling"))
            .and_then(|n| c_val_attr(n, "logBase"))
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|b| (2.0..=1000.0).contains(b));
        let axis = node.map(|n| parse_axis(n, theme));
        let convert = |v: f64| {
            if !v.is_finite() {
                return None;
            }
            match base {
                Some(b) if v > 0.0 => Some(v.log(b)),
                Some(_) => None,
                None => Some(v),
            }
        };
        let (a, b) = v
            .into_iter()
            .filter_map(convert)
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), v| {
                (a.min(v), b.max(v))
            });
        let min = if a.is_finite() { a } else { 0.0 };
        let max = if b.is_finite() { b } else { 1.0 };
        let explicit_min = axis.as_ref().and_then(|a| a.min).and_then(convert);
        let explicit_max = axis.as_ref().and_then(|a| a.max).and_then(convert);
        let eff_explicit_min = explicit_min.or_else(|| {
            if date {
                Some(min.floor())
            } else {
                normalized.then_some(min.min(0.0).round())
            }
        });
        let eff_explicit_max = explicit_max.or_else(|| {
            if date {
                Some(max.ceil().max(min.floor() + 1.0))
            } else {
                normalized.then_some(max.max(0.0).round())
            }
        });
        let (lo, hi, step) = if base.is_some() {
            let mut lo = explicit_min.unwrap_or(min.floor());
            let mut hi = explicit_max.unwrap_or(max.ceil());
            if hi <= lo {
                if explicit_max.is_some() && explicit_min.is_none() {
                    lo = hi - 1.0;
                } else {
                    hi = lo + 1.0;
                }
            }
            (lo, hi, ((hi - lo) / 8.0).ceil().max(1.0))
        } else {
            nice_axis_bounds_with_mode(
                min,
                max,
                eff_explicit_min,
                eff_explicit_max,
                axis.as_ref().and_then(|a| a.major_unit),
                is_3d,
            )
        };
        Self {
            lo,
            hi,
            step,
            base,
            reverse: orientation(node),
            axis,
            picture: picture.map(str::to_owned),
            date1904,
            labels,
            tick_style: TextStyle::read(node, theme, 10.0, false),
            data_min: min,
            data_max: max,
            explicit_min: eff_explicit_min,
            explicit_max: eff_explicit_max,
            is_3d,
        }
    }

    /// Coarsens an automatic major unit when vertical axis ticks and gridlines would
    /// crowd inside a short plot area (matching Excel/Word's major-unit step-up).
    fn coarsen_for_height(&mut self, plot_h: f64) {
        if !plot_h.is_finite() || plot_h <= 1.0 {
            return;
        }
        let min_gap = if plot_h < 38.0 {
            (self.tick_style.size * 1.65).max(16.0)
        } else {
            // At normal plot heights a line box and its small interline gap
            // are sufficient. An extra third of the font size can double the
            // major unit and enlarge the data range even when the labels fit.
            (self.tick_style.size * 1.15).max(12.0)
        };
        self.coarsen_to_intervals(plot_h / min_gap);
    }

    fn coarsen_for_width(&mut self, plot_w: f64) {
        if !plot_w.is_finite() || plot_w <= 1.0 {
            return;
        }
        // Horizontal value axes need room between the ends of adjacent labels.
        // Keep up to six intervals even when the plot is compact.
        let min_gap = (self.width() + 4.0).max(self.tick_style.size * 4.0);
        let intervals = (plot_w / min_gap).floor().clamp(6.0, 10.0);
        self.coarsen_to_intervals(intervals);
    }

    fn coarsen_to_intervals(&mut self, limit: f64) {
        if self.base.is_some()
            || self.axis.as_ref().is_some_and(|a| a.major_unit.is_some() || a.deleted)
        {
            return;
        }
        let limit = limit.max(1.0);
        for _ in 0..8 {
            let intervals = ((self.hi - self.lo) / self.step).round();
            if intervals <= limit {
                break;
            }
            let next_step = next_nice_step(self.step);
            if let Some(exp_max) = self.explicit_max {
                let ratio = (exp_max - self.lo) / next_step;
                if (ratio - ratio.round()).abs() > 1e-5 {
                    break;
                }
            }
            let (lo, hi, step) = nice_axis_bounds_with_mode(
                self.data_min,
                self.data_max,
                self.explicit_min,
                self.explicit_max,
                Some(next_step),
                self.is_3d,
            );
            if step <= self.step * 1.001 {
                break;
            }
            self.lo = lo;
            self.hi = hi;
            self.step = step;
        }
    }

    fn text(&self, value: f64) -> String {
        if self.picture.is_none() && value != 0.0 && !(0.001..=100_000_000.0).contains(&value.abs())
        {
            format!("{value:.0e}")
        } else {
            format_value(value, self.picture.as_deref(), self.date1904)
        }
    }

    fn width(&self) -> f64 {
        if !self.labels || self.axis.as_ref().is_some_and(|a| a.deleted) {
            return 0.0;
        }
        self.ticks()
            .map(|(v, _)| {
                self.text(v)
                    .chars()
                    .map(|ch| match ch {
                        '0'..='9' => 0.507,
                        '.' | ',' => 0.252,
                        _ => glyph_width(ch),
                    })
                    .sum::<f64>()
                    * self.tick_style.size
            })
            .fold(0.0, f64::max)
    }

    fn fraction(&self, y: f64) -> Option<f64> {
        let v = match self.base {
            Some(b) if y > 0.0 => y.log(b),
            Some(_) => return None,
            None => y,
        };
        let f = (v - self.lo) / (self.hi - self.lo);
        f.is_finite()
            .then_some(if self.reverse { 1.0 - f } else { f })
    }

    fn zero(&self) -> f64 {
        self.fraction(0.0)
            .map_or(if self.reverse { 1.0 } else { 0.0 }, |f| f.clamp(0.0, 1.0))
    }

    fn ticks(&self) -> impl Iterator<Item = (f64, f64)> + '_ {
        let start = if self.base.is_some() {
            self.lo.ceil()
        } else {
            self.lo
        };
        axis_ticks(start, self.hi, self.step, 128).filter_map(|t| {
            let v = self.base.map_or(t, |b| b.powf(t));
            self.fraction(v).map(|f| (v, f))
        })
    }
}

type Point = (f64, f64);

fn line(svg: &mut String, a: Point, b: Point, color: &str) {
    let _ = write!(
        svg,
        r#"<line x1="{:.2}" y1="{:.2}" x2="{:.2}" y2="{:.2}" stroke="{color}" stroke-width="0.8"/>"#,
        a.0, a.1, b.0, b.1
    );
}

fn label(svg: &mut String, s: &str, (x, y): Point, font: f64, anchor: &str, rotation: i32) {
    let rotation = if rotation == 0 {
        String::new()
    } else {
        format!(r#" transform="rotate({rotation} {x:.2} {y:.2})""#)
    };
    let _ = write!(
        svg,
        r##"<text x="{x:.2}" y="{y:.2}" fill="#334155" font-size="{font:.1}" text-anchor="{anchor}"{rotation}>{}</text>"##,
        xml_escape(s)
    );
}

fn label_width(s: &str, size: f64) -> f64 {
    s.chars().map(|ch| glyph_width(ch) * size).sum()
}

fn glyph_width(ch: char) -> f64 {
    match ch {
        ' ' | '.' | ',' | ':' | 'i' | 'l' | 'I' | '!' | '|' => 0.34,
        'M' | 'W' | 'm' | 'w' | 'Ш' | 'Щ' | 'Ж' | 'Ы' => 0.88,
        _ => 0.62,
    }
}

fn fit_label(s: &str, width: f64, size: f64) -> String {
    if label_width(s, size) <= width {
        return s.to_owned();
    }
    let mut used = label_width("…", size);
    let mut out = String::new();
    for ch in s.chars() {
        used += glyph_width(ch) * size;
        if used > width {
            break;
        }
        out.push(ch);
    }
    out.push('…');
    out
}

fn series_line_path(points: &[(usize, Point)], stroke: &Stroke, smooth: bool) -> String {
    let Some(&(_, (x, y))) = points.first() else {
        return String::new();
    };
    let mut svg = String::new();
    if smooth && points.len() > 2 {
        let _ = write!(svg, r#"<path d="M {x:.2} {y:.2}"#);
        for (index, segment) in points.windows(2).enumerate() {
            let (a, b) = (segment[0].1, segment[1].1);
            if a == b {
                continue;
            }
            let before = points[index.saturating_sub(1)].1;
            let after = points.get(index + 2).map_or(b, |point| point.1);
            // Convert the Catmull-Rom segment through both data points to cubic controls.
            let c1 = (a.0 + (b.0 - before.0) / 6.0, a.1 + (b.1 - before.1) / 6.0);
            let c2 = (b.0 - (after.0 - a.0) / 6.0, b.1 - (after.1 - a.1) / 6.0);
            let _ = write!(
                svg,
                " C {:.2} {:.2} {:.2} {:.2} {:.2} {:.2}",
                c1.0, c1.1, c2.0, c2.1, b.0, b.1
            );
        }
    } else {
        let _ = write!(svg, r#"<polyline points="{x:.2},{y:.2}"#);
        for &(_, (x, y)) in &points[1..] {
            let _ = write!(svg, " {x:.2},{y:.2}");
        }
    }
    svg.push_str(r#"" fill="none" fill-opacity="0.25""#);
    stroke.write_svg_attrs(&mut svg);
    svg.push_str("/>");
    svg
}

fn path(
    svg: &mut String,
    pts: impl IntoIterator<Item = Point>,
    color: &str,
    fill: &str,
    close: bool,
    trend: bool,
) {
    let mut coordinates = String::new();
    for (x, y) in pts {
        let _ = write!(coordinates, "{x:.2},{y:.2} ");
    }
    if coordinates.is_empty() {
        return;
    }
    let tag = if close { "polygon" } else { "polyline" };
    let dash = if trend {
        r#" stroke-dasharray="4 2""#
    } else {
        ""
    };
    let _ = write!(
        svg,
        r#"<{tag} points="{}" stroke="{color}" stroke-width="1.6" fill="{fill}" fill-opacity="0.25"{dash}/>"#,
        coordinates.trim_end()
    );
}

fn circle(svg: &mut String, (x, y): Point, r: f64, color: &str) {
    let _ = write!(
        svg,
        r#"<circle cx="{x:.2}" cy="{y:.2}" r="{r:.2}" fill="{color}"/>"#
    );
}

fn category_names(groups: &[Group]) -> Vec<String> {
    let count = groups
        .iter()
        .flat_map(|g| &g.series)
        .map(|s| s.data.categories.len().max(s.data.values.len()))
        .max()
        .unwrap_or(0);
    (0..count)
        .map(|i| {
            groups
                .iter()
                .flat_map(|g| &g.series)
                .find_map(|s| s.data.categories.get(i).filter(|s| !s.is_empty()).cloned())
                .unwrap_or_else(|| (i + 1).to_string())
        })
        .collect()
}

fn trend_points(kind: Trend, points: &[Point]) -> Vec<Point> {
    if let Trend::MovingAverage(n) = kind {
        return points
            .windows(n)
            .map(|w| (w[n - 1].0, w.iter().map(|p| p.1).sum::<f64>() / n as f64))
            .collect();
    }
    let exp = matches!(kind, Trend::Exponential);
    let data: Vec<_> = points
        .iter()
        .copied()
        .filter(|p| !exp || p.1 > 0.0)
        .map(|(x, y)| (x, if exp { y.ln() } else { y }))
        .collect();
    if data.len() < 2 {
        return Vec::new();
    }
    let count = data.len() as f64;
    let x0 = data.iter().map(|p| p.0).sum::<f64>() / count;
    let y0 = data.iter().map(|p| p.1).sum::<f64>() / count;
    let variance = data.iter().map(|p| (p.0 - x0).powi(2)).sum::<f64>();
    if variance == 0.0 {
        return Vec::new();
    }
    let slope = data.iter().map(|p| (p.0 - x0) * (p.1 - y0)).sum::<f64>() / variance;
    let (min, max) = data
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), p| {
            (a.min(p.0), b.max(p.0))
        });
    let n = if exp { 24 } else { 1 };
    (0..=n)
        .map(|i| {
            let x = min + (max - min) * f64::from(i) / f64::from(n);
            let y = y0 + slope * (x - x0);
            (x, if exp { y.exp() } else { y })
        })
        .collect()
}

fn numeric_axis(
    svg: &mut String,
    plot: Rect,
    scale: &Scale,
    horizontal: bool,
    right: bool,
    grid: &GridLines,
    gutter: f64,
) {
    if scale.axis.as_ref().is_some_and(|a| a.deleted) {
        return;
    }
    let side = if right { plot.right() } else { plot.x };
    let ticks: Vec<_> = scale.ticks().collect();
    let style = &scale.tick_style;
    let stride = if horizontal {
        (ticks.len() as f64 * (scale.width() + 4.0) / plot.w)
            .ceil()
            .max(1.0) as usize
    } else if ticks.len() > 2 && plot.h > 0.0 {
        let min_step_px = style.size * 1.15;
        let step_px = plot.h / (ticks.len() - 1) as f64;
        if step_px < min_step_px {
            (min_step_px / step_px.max(0.5)).ceil() as usize
        } else {
            1
        }
    } else {
        1
    };
    if scale.base.is_some() {
        if let Some(pen) = &grid.major {
            draw_grid(svg, plot, horizontal, pen, ticks.iter().map(|(_, f)| *f));
        }
    } else {
        grid.draw_linear(
            svg,
            plot,
            horizontal,
            (scale.lo, scale.hi, scale.step),
            scale.reverse,
        );
    }
    let title = scale.axis.as_ref().and_then(|a| a.title.as_ref());
    let gap = style.size * 0.93;
    let tick_width = scale.width();
    let tick_mark = scale
        .axis
        .as_ref()
        .and_then(|a| a.major_tick_mark.as_deref());
    let tick_color = scale
        .axis
        .as_ref()
        .and_then(|a| a.stroke.as_ref())
        .map_or("#595959", |s| s.color.as_str());
    for (index, (value, f)) in ticks.into_iter().enumerate() {
        let text = scale.text(value);
        if horizontal {
            let x = plot.x + f * plot.w;
            if let Some(mark) = tick_mark {
                let (y0, y1) = match mark {
                    "in" => (plot.bottom() - 2.55, plot.bottom()),
                    "cross" => (plot.bottom() - 2.0, plot.bottom() + 2.0),
                    _ => (plot.bottom(), plot.bottom() + 2.55),
                };
                line(svg, (x, y0), (x, y1), tick_color);
            }
            if scale.labels && index % stride == 0 {
                style.label(
                    svg,
                    &text,
                    (x, plot.bottom() + style.size * 1.58),
                    "middle",
                    0,
                );
            }
        } else {
            let y = plot.bottom() - f * plot.h;
            if let Some(mark) = tick_mark {
                let dir = if right { 1.0 } else { -1.0 };
                let (x0, x1) = match mark {
                    "in" => (side - dir * 2.55, side),
                    "cross" => (side - dir * 2.0, side + dir * 2.0),
                    _ => (side, side + dir * 2.55),
                };
                line(svg, (x0, y), (x1, y), tick_color);
            }
            let (dx, align) = if right { (gap, "start") } else { (-gap, "end") };
            if scale.labels && index % stride == 0 {
                let space = gutter
                    - gap
                    - title.map_or(0.0, |t| t.size() * t.axis_lines(plot.h) as f64 + 6.0);
                let text = if space < tick_width {
                    fit_label(&text, space, style.size)
                } else {
                    text
                };
                style.label(svg, &text, (side + dx, y + style.size * 0.287), align, 0);
            }
        }
    }
    let (a, b) = if horizontal {
        ((plot.x, plot.bottom()), (plot.right(), plot.bottom()))
    } else {
        ((side, plot.y), (side, plot.bottom()))
    };
    if let Some(axis) = &scale.axis {
        if let Some(stroke) = &axis.stroke {
            stroke.line(svg, a, b);
        }
    } else {
        line(svg, a, b, "#8493A4");
    }
    if let Some(title) = title {
        let offset = tick_width + gap + 5.8;
        let (width, point, angle) = if horizontal {
            (
                plot.w,
                (
                    plot.center().0,
                    plot.bottom() + style.size * 1.58 + title.size() * 1.47,
                ),
                0,
            )
        } else if right {
            (plot.h, (side + offset, plot.center().1), 90)
        } else {
            (plot.h, (side - offset, plot.center().1), -90)
        };
        title.draw_axis(svg, point, width, angle);
    }
}

struct Coordinates<'a> {
    plot: Rect,
    cat_count: usize,
    reverse_categories: bool,
    horizontal: bool,
    mid_cat: bool,
    between_categories: bool,
    bar_depth: Option<(f64, f64)>,
    x: Option<&'a Scale>,
    y: &'a Scale,
}

impl Coordinates<'_> {
    fn category(&self, i: f64) -> f64 {
        let f = if self.mid_cat && self.cat_count > 1 {
            i / (self.cat_count - 1) as f64
        } else {
            (i + 0.5) / self.cat_count as f64
        };
        if self.reverse_categories { 1.0 - f } else { f }
    }

    fn category_ticks(&self) -> impl Iterator<Item = f64> + '_ {
        let end = self.cat_count + usize::from(self.between_categories);
        let offset = if self.between_categories { 0.5 } else { 0.0 };
        (0..end).map(move |i| self.category(i as f64 - offset))
    }

    fn point(&self, category: f64, value: f64) -> Point {
        if self.horizontal {
            // With minMax orientation the first horizontal bar is at the bottom.
            (
                self.plot.x + value * self.plot.w,
                self.plot.bottom() - category * self.plot.h,
            )
        } else {
            (
                self.plot.x + category * self.plot.w,
                self.plot.bottom() - value * self.plot.h,
            )
        }
    }

    fn scaled(&self, x: f64, y: f64) -> Option<Point> {
        let category = if let Some(scale) = self.x {
            scale.fraction(x)?
        } else {
            self.category(x)
        };
        Some(self.point(category, self.y.fraction(y)?))
    }
}

struct PointLabel {
    text: String,
    base: Point,
    end: Point,
    position: LabelPosition,
    horizontal: bool,
    visual: LabelVisual,
}

impl PointLabel {
    fn draw(self, svg: &mut String, frame: Rect, chart_box: Rect) {
        let font = self.visual.text.as_ref().map_or(8.2, |t| t.size);
        let max_lines = ((frame.h - 4.0) / (font + 2.0)).floor().max(1.0) as usize;
        let lines: Vec<_> = self
            .text
            .lines()
            .take(max_lines)
            .map(|s| fit_label(s, frame.w - 6.0, font))
            .collect();
        let est_width = lines
            .iter()
            .map(|s| label_width(s, font))
            .fold(0.0, f64::max);
        let font_data = self.visual.text.as_ref().and_then(|s| s.font_data());
        let face = font_data
            .as_deref()
            .and_then(|d| ttf_parser::Face::parse(d, 0).ok());
        let width = if self.visual.callout.is_some() {
            est_width
        } else {
            lines
                .iter()
                .map(|s| {
                    font_width(s, font, face.as_ref()).unwrap_or_else(|| label_width(s, font))
                })
                .fold(0.0, f64::max)
        };
        let height = lines.len() as f64 * (font + 2.0);
        let (mut x, mut y) = match self.position {
            LabelPosition::Right => (self.end.0 + width * 0.5 + 8.0, self.end.1),
            LabelPosition::Left => (self.end.0 - width * 0.5 - 8.0, self.end.1),
            LabelPosition::Top => (self.end.0, self.end.1 - height * 0.5 - 3.0),
            LabelPosition::Bottom => (self.end.0, self.end.1 + height * 0.5 + 3.0),
            _ => {
                let (base, end, padding) = if self.horizontal {
                    (self.base.0, self.end.0, width / 2.0 + 3.0)
                } else {
                    (self.base.1, self.end.1, height / 2.0 + 3.0)
                };
                let inner = padding.min((end - base).abs() * 0.5);
                let sign = (end - base).signum();
                let projected = match self.position {
                    LabelPosition::Outside => end + sign * padding,
                    LabelPosition::InsideEnd => end - sign * inner,
                    LabelPosition::Center => (base + end) / 2.0,
                    LabelPosition::InsideBase => base + sign * inner,
                    _ => end,
                };
                if self.horizontal {
                    (projected, self.end.1)
                } else {
                    (self.end.0, projected)
                }
            }
        };
        let callout_size = self.visual.callout.map(|_| {
            let bw = (width * 1.32 + 12.0).max(width + 10.0);
            let bh = (height * 1.32 + 8.0).max(height + 8.0);
            (bw, bh)
        });
        if let Some((dx, dy, is_edge)) = self.visual.manual_offset {
            if is_edge {
                x = chart_box.x + dx * chart_box.w + width * 0.5;
                y = chart_box.y + dy * chart_box.h + height * 0.5;
            } else {
                // For callouts, Excel clamps the automatic anchor inside chart_box before
                // applying the user's factor-mode drag offset.
                if let Some((bw, bh)) = callout_size {
                    let hx = (bw * 0.5 + 1.0).min(chart_box.w * 0.5);
                    let hy = (bh * 0.5 + 1.0).min(chart_box.h * 0.5);
                    x = x.clamp(chart_box.x + hx, chart_box.right() - hx);
                    y = y.clamp(chart_box.y + hy, chart_box.bottom() - hy);
                }
                x += dx * chart_box.w;
                y += dy * chart_box.h;
            }
        }
        let clamp_box = if self.visual.manual_offset.is_some() {
            chart_box
        } else {
            frame
        };
        let (x_inset, y_inset) = if let Some((bw, bh)) = callout_size {
            ((bw * 0.5 + 1.0).min(clamp_box.w * 0.5), (bh * 0.5 + 1.0).min(clamp_box.h * 0.5))
        } else {
            ((width / 2.0 + 2.0).min(clamp_box.w / 2.0), (height / 2.0 + 2.0).min(clamp_box.h / 2.0))
        };
        let x = x.max(clamp_box.x + x_inset).min(clamp_box.right() - x_inset);
        let cy = y.max(clamp_box.y + y_inset).min(clamp_box.bottom() - y_inset);
        if let Some((adj1, adj2)) = self.visual.callout
            && (self.visual.fill.is_some() || self.visual.border.is_some())
        {
            let (bw, bh) = callout_size.unwrap();
            let rx = bw * 0.5;
            let ry = bh * 0.5;
            let bg_rect = Rect {
                x: x - rx,
                y: cy - ry,
                w: bw,
                h: bh,
            };
            let fill_paint = self.visual.fill.as_ref().and_then(|f| {
                let id = next_chart_def_id("lblBg");
                emit_shape_fill_paint(svg, &id, bg_rect, f)
            });
            let (fill_attr, fill_op) = match &fill_paint {
                Some((p, op)) => (p.as_str(), *op),
                None => ("none", 1.0),
            };
            let tip_x = x + adj1 * bw;
            let tip_y = cy + adj2 * bh;
            let ang = ((tip_y - cy) / ry.max(1.0)).atan2((tip_x - x) / rx.max(1.0));
            let spread = 0.22_f64;
            let a1 = ang - spread;
            let a2 = ang + spread;
            let (p1x, p1y) = (x + rx * a1.cos(), cy + ry * a1.sin());
            let (p2x, p2y) = (x + rx * a2.cos(), cy + ry * a2.sin());
            let _ = write!(
                svg,
                r#"<path d="M {p2x:.2} {p2y:.2} A {rx:.2} {ry:.2} 0 1 1 {p1x:.2} {p1y:.2} L {tip_x:.2} {tip_y:.2} Z" fill="{fill_attr}""#
            );
            if fill_paint.is_some() && fill_op < 0.999 {
                let _ = write!(svg, r#" fill-opacity="{fill_op:.4}""#);
            }
            if let Some(border) = &self.visual.border {
                border.write_svg_attrs(svg);
            }
            svg.push_str("/>");
        } else if self.visual.fill.is_some() || self.visual.border.is_some() {
            let pad_x = 3.0;
            let pad_y = 2.0;
            let bw = width + pad_x * 2.0;
            let bh = height + pad_y * 2.0;
            let bg_rect = Rect {
                x: x - bw * 0.5,
                y: cy - bh * 0.5,
                w: bw,
                h: bh,
            };
            let fill_paint = self.visual.fill.as_ref().and_then(|f| {
                let id = next_chart_def_id("lblBg");
                emit_shape_fill_paint(svg, &id, bg_rect, f)
            });
            if fill_paint.is_some() || self.visual.border.is_some() {
                if let Some(sh) = &self.visual.shadow {
                    let mut mask = String::new();
                    let _ = write!(
                        mask,
                        r##"<rect x="{:.2}" y="{:.2}" width="{bw:.2}" height="{bh:.2}" rx="1.5" fill="#000000"/>"##,
                        bg_rect.x, bg_rect.y
                    );
                    sh.draw_behind(svg, bg_rect, &mask);
                }
                let (fill_attr, fill_op) = match &fill_paint {
                    Some((p, op)) => (p.as_str(), *op),
                    None => ("none", 1.0),
                };
                let _ = write!(
                    svg,
                    r#"<rect x="{:.2}" y="{:.2}" width="{bw:.2}" height="{bh:.2}" rx="1.5" fill="{fill_attr}""#,
                    bg_rect.x,
                    bg_rect.y,
                );
                if fill_paint.is_some() && fill_op < 0.999 {
                    let _ = write!(svg, r#" fill-opacity="{fill_op:.4}""#);
                }
                if let Some(border) = &self.visual.border {
                    border.write_svg_attrs(svg);
                }
                svg.push_str("/>");
            }
        }
        let top = cy - height / 2.0 + font;
        for (row, text) in lines.iter().enumerate() {
            let pos = (x, top + row as f64 * (font + 2.0));
            if let Some(style) = &self.visual.text {
                style.label(svg, text, pos, "middle", 0);
            } else {
                label(svg, text, pos, font, "middle", 0);
            }
        }
    }
}

fn draw_error(
    svg: &mut String,
    error: &ErrorBars,
    c: &Coordinates,
    values: (f64, f64),
    i: usize,
    pos: (f64, f64),
) {
    let (x, y) = values;
    let (cat, end) = pos;
    let (a, b, across) = match error.axis {
        ErrorAxis::X => {
            let Some(scale) = c.x else { return };
            let (lo, hi) = error.limits(i, x);
            let (Some(lo), Some(hi)) = (scale.fraction(lo), scale.fraction(hi)) else {
                return;
            };
            (c.point(lo, end), c.point(hi, end), !c.horizontal)
        }
        ErrorAxis::Y => {
            let (lo, hi) = error.limits(i, y);
            let (Some(lo), Some(hi)) = (c.y.fraction(lo), c.y.fraction(hi)) else {
                return;
            };
            (c.point(cat, lo), c.point(cat, hi), c.horizontal)
        }
    };
    let draw_seg = |svg: &mut String, p1: Point, p2: Point| {
        if let Some(st) = &error.stroke {
            st.line(svg, p1, p2);
        } else {
            line(svg, p1, p2, "#404040");
        }
    };
    draw_seg(svg, a, b);
    let (low_cap, high_cap) = error.caps();
    for (p, show) in [(a, low_cap), (b, high_cap)] {
        if show {
            let (dx, dy) = if across { (0.0, 3.0) } else { (3.0, 0.0) };
            draw_seg(svg, (p.0 - dx, p.1 - dy), (p.0 + dx, p.1 + dy));
        }
    }
}

fn draw_group(svg: &mut String, group: &Group, c: &Coordinates, labels: &mut Vec<PointLabel>) {
    let mut positive = vec![0.0; c.cat_count];
    let mut negative = positive.clone();
    let max_size = group
        .series
        .iter()
        .flat_map(|s| &s.sizes)
        .filter(|v| v.is_finite())
        .map(|v| v.abs())
        .fold(0.0, f64::max);
    let negative_bubbles = c_bool_attr(group.node, "showNegBubbles", false);
    let size_scale = c_val_attr(group.node, "bubbleScale")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(100.0)
        .clamp(0.0, 300.0)
        / 100.0;
    let gap = c_val_attr(group.node, "gapWidth")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(150.0)
        .clamp(0.0, 500.0)
        / 100.0;
    let bars = if group.stacked() {
        1
    } else {
        group.series.len()
    };
    let overlap = if group.kind == Kind::Bar && !group.stacked() && bars > 1 {
        c_val_attr(group.node, "overlap")
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
            .clamp(-100.0, 100.0)
            / 100.0
    } else {
        0.0
    };
    let eff_bars = if bars > 1 {
        (bars as f64 - (bars - 1) as f64 * overlap).max(0.2)
    } else {
        bars as f64
    };
    let fraction = 1.0 / c.cat_count as f64 / (eff_bars + gap).max(0.1);
    let step_fraction = fraction * (1.0 - overlap);
    let values: Vec<_> = group.series.iter().map(|s| s.data.values.clone()).collect();
    let shares: Vec<_> = (0..c.cat_count)
        .map(|i| signed_totals(&values, i))
        .collect();
    let scatter_style = c_val_attr(group.node, "scatterStyle").unwrap_or("marker");
    let trace_start = svg.len();
    let mut drop_lines = String::new();
    for (j, (ser, normalized)) in group.series.iter().zip(group.values()).enumerate() {
        let mut errors = String::new();
        let mut points = Vec::new();
        let mut bottoms = Vec::new();
        let mut data = Vec::new();
        for (i, &y) in normalized.iter().enumerate().filter(|(_, y)| y.is_finite()) {
            let x = if group.numeric_x() {
                let Some(&x) = ser.data.x_values.get(i).filter(|x| x.is_finite()) else {
                    continue;
                };
                x
            } else {
                i as f64
            };
            data.push((x, y));
            let mut y_draw = y;
            let mut from = c.y.zero();
            if group.stacked() {
                let sum = if y >= 0.0 {
                    &mut positive[i]
                } else {
                    &mut negative[i]
                };
                from = c.y.fraction(*sum).unwrap_or(from);
                *sum += y;
                y_draw = *sum;
            }
            let Some(p) = c.scaled(x, y_draw) else {
                continue;
            };
            let end_fraction = c.y.fraction(y_draw).unwrap();
            let slot = if group.stacked() { 0 } else { j };
            let category_fraction = if group.kind == Kind::Bar {
                c.category(x) + (slot as f64 - (bars - 1) as f64 * 0.5) * step_fraction
            } else if let Some(scale) = c.x {
                scale.fraction(x).unwrap()
            } else {
                c.category(x)
            };
            let between = c.point(category_fraction, from);
            let end = c.point(category_fraction, end_fraction);
            match group.kind {
                Kind::Bar => {
                    let rect = if c.horizontal {
                        let height = fraction * c.plot.h;
                        Rect {
                            x: between.0.min(end.0),
                            y: between.1 - height * 0.5,
                            w: (between.0 - end.0).abs(),
                            h: height,
                        }
                    } else {
                        let width = fraction * c.plot.w;
                        Rect {
                            x: between.0 - width * 0.5,
                            y: between.1.min(end.1),
                            w: width,
                            h: (between.1 - end.1).abs(),
                        }
                    };
                    if rect.w > 0.01 && rect.h > 0.01 {
                        if let Some(sh) = ser.shadow_for(i) {
                            let mut mask = String::new();
                            rect.draw(&mut mask, "#000000");
                            sh.draw_behind(svg, rect, &mask);
                        }
                    }
                    if let Some(fill) = ser.fill_for(i) {
                        let id = next_chart_def_id("barFill");
                        if let Some((paint, opacity)) = emit_shape_fill_paint(svg, &id, rect, fill) {
                            rect.draw_with_opacity(svg, &paint, opacity);
                        }
                    } else {
                        rect.draw(svg, ser.color(i));
                    }
                    if let Some(stroke) = ser.point_strokes.get(&i).or(ser.bar_stroke.as_ref()) {
                        stroke.draw_rect_border(svg, rect);
                    }
                    if let Some((dx3, dy3)) = c.bar_depth
                        && !c.horizontal
                        && rect.w > 0.5
                        && rect.h > 0.5
                    {
                        let base_col = ser.color(i);
                        let top_col = darken_hex(base_col, 0.88);
                        let side_col = darken_hex(base_col, 0.70);
                        let stroke_attr = ser
                            .point_strokes
                            .get(&i)
                            .or(ser.bar_stroke.as_ref())
                            .map(|st| {
                                format!(
                                    r#" stroke="{}" stroke-width="{:.2}""#,
                                    st.color,
                                    st.width.max(0.5)
                                )
                            })
                            .unwrap_or_default();
                        let (x0, y0, x1, y1) = (rect.x, rect.y, rect.right(), rect.bottom());
                        // Top face of 3D column.
                        let _ = write!(
                            svg,
                            r#"<polygon points="{x0:.2},{y0:.2} {:.2},{:.2} {:.2},{:.2} {x1:.2},{y0:.2}" fill="{top_col}"{stroke_attr}/>"#,
                            x0 + dx3,
                            y0 - dy3,
                            x1 + dx3,
                            y0 - dy3,
                        );
                        // Side face of 3D column (right when dx3 >= 0, left otherwise).
                        let sx = if dx3 >= 0.0 { x1 } else { x0 };
                        let _ = write!(
                            svg,
                            r#"<polygon points="{sx:.2},{y0:.2} {:.2},{:.2} {:.2},{:.2} {sx:.2},{y1:.2}" fill="{side_col}"{stroke_attr}/>"#,
                            sx + dx3,
                            y0 - dy3,
                            sx + dx3,
                            y1 - dy3,
                        );
                    }
                }
                Kind::Bubble => {
                    if let Some(&v) = ser.sizes.get(i) {
                        if v.is_finite()
                            && (v > 0.0 || v < 0.0 && negative_bubbles)
                            && max_size > 0.0
                        {
                            let relative = (v.abs() / max_size).sqrt();
                            let r = relative * c.plot.w.min(c.plot.h) * 0.11 * size_scale;
                            circle(svg, p, r, ser.color(i));
                        }
                    }
                }
                Kind::Scatter => points.push((i, p)),
                Kind::Line | Kind::Area => {
                    if let Some(stroke) = &group.drop_lines {
                        stroke.line(&mut drop_lines, p, c.point(category_fraction, c.y.zero()));
                    }
                    points.push((i, p));
                    bottoms.push(c.point(c.category(x), from));
                }
                _ => {}
            }
            for error in &ser.errors {
                draw_error(
                    &mut errors,
                    error,
                    c,
                    (x, y_draw),
                    i,
                    (category_fraction, end_fraction),
                );
            }
            let value = ser.data.values[i];
            let (positive, negative) = shares[i];
            let denominator = if value < 0.0 { -negative } else { positive };
            let share = (denominator > 0.0).then(|| value.abs() / denominator);
            let category = ser.data.categories.get(i).map_or("", String::as_str);
            if c.plot.x <= end.0
                && end.0 <= c.plot.right()
                && c.plot.y <= end.1
                && end.1 <= c.plot.bottom()
            {
                if let Some((text, position)) =
                    ser.labels.at(i, category, &ser.data.name, value, share)
                {
                    let base = if group.kind == Kind::Bar || group.stacked() {
                        between
                    } else {
                        (end.0, end.1 + 2.5)
                    };
                    let anchor = if position == LabelPosition::Outside && group.kind != Kind::Bar {
                        let sign = (end_fraction - from).signum();
                        let length = if c.horizontal { c.plot.w } else { c.plot.h };
                        let depth = if c.horizontal {
                            label_width(&text, 8.2) + 6.0
                        } else {
                            16.0
                        };
                        let mut offset = 0.0_f64;
                        for error in ser.errors.iter().filter(|e| e.axis == ErrorAxis::Y) {
                            let (low, high) = error.limits(i, y_draw);
                            if let (Some(low), Some(high)) = (c.y.fraction(low), c.y.fraction(high))
                            {
                                let low = (low.clamp(0.0, 1.0) - end_fraction) * sign * length;
                                let high = (high.clamp(0.0, 1.0) - end_fraction) * sign * length;
                                if high.max(low) >= 3.0 && high.min(low) <= depth {
                                    offset = offset.max(high.max(low));
                                }
                            }
                        }
                        c.point(category_fraction, end_fraction + sign * offset / length)
                    } else {
                        end
                    };
                    let visual = ser.labels.visual(i);
                    let eff_pos = if matches!(group.kind, Kind::Line | Kind::Scatter)
                        && matches!(visual.manual_offset, Some((_, _, false)))
                        && !visual.explicit_position
                    {
                        // OOXML/Excel default data-label anchor on line/scatter series is `r`
                        // (right of point, centered vertically on the point), so factor-mode
                        // manualLayout offsets are measured from that anchor.
                        LabelPosition::Right
                    } else {
                        position
                    };
                    labels.push(PointLabel {
                        text,
                        base,
                        end: anchor,
                        position: eff_pos,
                        horizontal: c.horizontal,
                        visual,
                    });
                }
            }
        }
        if group.kind == Kind::Area {
            path(
                svg,
                points.iter().map(|p| p.1).chain(bottoms.into_iter().rev()),
                "none",
                &ser.data.color,
                true,
                false,
            );
        }
        if (matches!(group.kind, Kind::Line | Kind::Area)
            || group.kind == Kind::Scatter && !matches!(scatter_style, "marker" | "none"))
            && let Some(stroke) = &ser.line_stroke
        {
            let series_path = series_line_path(
                &points,
                stroke,
                ser.smooth && matches!(group.kind, Kind::Line | Kind::Scatter),
            );
            if let Some(sh) = &ser.series_shadow
                    && points.len() >= 2
            {
                let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
                let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
                for &(_, (px, py)) in &points {
                    min_x = min_x.min(px);
                    max_x = max_x.max(px);
                    min_y = min_y.min(py);
                    max_y = max_y.max(py);
                }
                let bbox = Rect {
                    x: min_x,
                    y: min_y,
                    w: (max_x - min_x).max(1.0),
                    h: (max_y - min_y).max(1.0),
                };
                sh.draw_behind(svg, bbox, &series_path);
            }
            svg.push_str(&series_path);
        }
        for (i, p) in points {
            let radius = if group.kind == Kind::Line {
                ser.data.line_markers.then(|| {
                    ser.data.marker_size.map_or(2.6, |size| f64::from(size) * 0.5)
                })
            } else {
                (group.kind == Kind::Scatter && scatter_style.contains("arker")
                    || ser.colors.contains_key(&i)).then_some(2.6)
            };
            if let Some(radius) = radius {
                circle(svg, p, radius, ser.color(i));
            }
        }
        svg.push_str(&errors);
        for &t in &ser.trends {
            let vals = trend_points(t, &data);
            path(
                svg,
                vals.iter().filter_map(|&(x, y)| c.scaled(x, y)),
                &ser.data.color,
                "none",
                false,
                true,
            );
        }
    }
    svg.insert_str(trace_start, &drop_lines);
}

const AXIS_FONT: f64 = 8.2;

struct CategoryLayout<'a> {
    rotation: i32,
    wrap: bool,
    stride: usize,
    height: f64,
    widest: f64,
    style: &'a TextStyle,
    face: Option<ttf_parser::Face<'a>>,
}

impl CategoryLayout<'_> {
    fn measure(&self, text: &str) -> f64 {
        font_width(text, self.style.size, self.face.as_ref())
            .unwrap_or_else(|| label_width(text, self.style.size))
    }

    fn fit(&self, text: &str, available: f64) -> String {
        if self.measure(text) <= available {
            text.to_owned()
        } else {
            fit_label(text, available, self.style.size)
        }
    }
}

fn category_label_lines(text: &str, width: f64, measure: &impl Fn(&str) -> f64) -> Vec<String> {
    let mut lines = Vec::new();
    for line in text.split('\n') {
        if line.trim().is_empty() {
            lines.push(String::new());
        } else {
            lines.extend(wrap_legend(line, width, measure));
        }
    }
    lines
}

const DEFAULT_HORIZONTAL_LABEL_GAP_PT: f64 = 4.0;

fn horizontal_category_label_gap(axis: Option<Node>) -> f64 {
    let offset = axis
        .and_then(|node| c_val_attr(node, "lblOffset"))
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|&value| value <= 1000)
        .unwrap_or(100);
    DEFAULT_HORIZONTAL_LABEL_GAP_PT * f64::from(offset) / 100.0
}

fn axis_text_rotation(axis: Option<Node>) -> Option<i32> {
    let raw = axis
        .and_then(|n| child_ns(n, C_NS, "txPr"))
        .and_then(|tx| child_ns(tx, A_NS, "bodyPr"))
        .and_then(|bp| bp.attribute("rot"))
        .and_then(|v| v.parse::<i32>().ok())?;
    // В OOXML ChartML rot="-60000000" (-1000°) обозначает автоматический поворот (Auto).
    if raw <= -50_000_000 || raw >= 50_000_000 {
        return None;
    }
    Some((raw / 60_000).clamp(-90, 90))
}

#[cfg(test)]
fn category_layout<'a>(
    labels: &[String],
    pitch: f64,
    max_height: f64,
    style: &'a TextStyle,
    font: Option<&'a [u8]>,
    explicit_rot: Option<i32>,
) -> CategoryLayout<'a> {
    category_layout_with_skip(labels, pitch, max_height, style, font, explicit_rot, None)
}

fn category_layout_with_skip<'a>(
    labels: &[String],
    pitch: f64,
    max_height: f64,
    style: &'a TextStyle,
    font: Option<&'a [u8]>,
    explicit_rot: Option<i32>,
    explicit_skip: Option<usize>,
) -> CategoryLayout<'a> {
    let skip = explicit_skip.unwrap_or(1).max(1);
    let eff_pitch = pitch * skip as f64;
    let face = font.and_then(|data| ttf_parser::Face::parse(data, 0).ok());
    let size = style.size;
    let measure =
        |s: &str| font_width(s, size, face.as_ref()).unwrap_or_else(|| label_width(s, size));
    let has_explicit_nl = labels.iter().any(|s| s.contains('\n'));
    let widest = labels
        .iter()
        .flat_map(|s| s.split('\n'))
        .map(|s| measure(s.trim()))
        .fold(0.0, f64::max);
    let available = (eff_pitch - 4.0).max(1.0);
    let single = size * 1.58;
    let double = single + size * 1.22;
    if let Some(rot) = explicit_rot {
        if rot != 0 {
            let rad = f64::from(rot.abs()).to_radians();
            let height = widest * rad.sin() + size * rad.cos() + 6.0;
            // При наклоне расстояние вдоль оси X между соседними подписями ограничивается
            // проекцией высоты строки: size / sin(|rot|).
            let slot_need = (size / rad.sin().max(0.25)).min(widest);
            let auto_stride = ((slot_need + 2.0) / pitch).ceil().max(1.0) as usize;
            return CategoryLayout {
                rotation: rot,
                wrap: false,
                stride: auto_stride.max(skip),
                height: height.min(max_height).max(single),
                widest,
                style,
                face,
            };
        }
    }
    let wrap = has_explicit_nl
        || (widest > available
            && max_height >= double
            && labels.iter().all(|s| {
                let lines = category_label_lines(s, available, &measure);
                lines.len() <= 2 && lines.iter().all(|line| measure(line) <= available)
            }));
    // В MS Word/Excel автоповорот подписей категории использует -45° (влево-вниз),
    // когда все подписи помещаются без пропуска (`size * 1.42 + 2.0 <= eff_pitch`).
    // Если под -45° пришлось бы прореживать категории, а вертикально (-90°) они плотнее
    // (как в Excel на графиках с 15-30 узкими категориями), выбираем -90°.
    let (rotation, width, height) = if widest <= available && !has_explicit_nl {
        (0, widest, single)
    } else if wrap {
        let max_lines = labels
            .iter()
            .map(|s| category_label_lines(s, available, &measure).len().clamp(1, 3))
            .max()
            .unwrap_or(2);
        let h = single + (max_lines.saturating_sub(1)) as f64 * size * 1.22;
        (0, widest.min(available), h)
    } else if explicit_rot == Some(0) {
        (0, widest, single)
    } else if size * 1.42 + 2.0 <= eff_pitch && widest * 0.71 + single <= max_height + 6.0 {
        (-45, size * 1.42, widest * 0.71 + single)
    } else {
        (-90, size * 1.05, widest + size * 1.22)
    };
    let auto_stride = if rotation == -90 {
        (width / pitch).ceil().max(1.0) as usize
    } else {
        ((width + 2.0) / pitch).ceil().max(1.0) as usize
    };
    let stride = if skip > 1 {
        auto_stride.div_ceil(skip) * skip
    } else {
        auto_stride
    };
    CategoryLayout {
        rotation,
        wrap,
        stride,
        height: height.min(max_height).max(single),
        widest,
        style,
        face,
    }
}

#[allow(clippy::too_many_arguments)]
fn categories_axis(
    svg: &mut String,
    c: &Coordinates,
    node: Option<Node>,
    axis: Option<&AxisSpec>,
    labels: &[String],
    layout: &CategoryLayout,
    left: f64,
    frame_bottom: f64,
    has_zero_gridline: bool,
    has_data_table: bool,
) {
    if axis.is_some_and(|a| a.deleted) {
        return;
    }
    let plot = c.plot;
    let title = axis.and_then(|a| a.title.as_ref());
    if let Some(pen) = axis.and_then(|a| a.grid.major.as_ref()) {
        draw_grid(svg, plot, !c.horizontal, pen, c.category_ticks());
    }
    let style = layout.style;
    let stride = if c.horizontal {
        node.and_then(|n| c_val_attr(n, "tickLblSkip"))
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&skip| skip > 0)
            .unwrap_or_else(|| {
                (style.size * 1.22 * labels.len() as f64 / plot.h).ceil().max(1.0) as usize
            })
    } else {
        layout.stride
    };
    let pitch = plot.w * stride as f64 / c.cat_count as f64;
    let horizontal_gap = horizontal_category_label_gap(node);
    let tick_mark = axis.and_then(|a| a.major_tick_mark.as_deref());
    let tick_color = axis
        .and_then(|a| a.stroke.as_ref())
        .map_or("#595959", |s| s.color.as_str());
    let draw_axis_line = tick_mark.is_some() || c.horizontal || !has_zero_gridline;
    if draw_axis_line {
        let (a, b) = if c.horizontal {
            ((plot.x, plot.y), (plot.x, plot.bottom()))
        } else {
            ((plot.x, plot.bottom()), (plot.right(), plot.bottom()))
        };
        if let Some(stroke) = axis.and_then(|a| a.stroke.as_ref()) {
            stroke.line(svg, a, b);
        } else if tick_mark.is_some() {
            line(svg, a, b, tick_color);
        }
    }
    if let Some(mark) = tick_mark {
        // OOXML ChartML: `tickMarkSkip` defaults to 1 independently of `tickLblSkip`.
        let mark_skip = node
            .and_then(|n| c_val_attr(n, "tickMarkSkip"))
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|&v| v >= 1)
            .unwrap_or(1);
        if c.horizontal {
            for tick in c.category_ticks().step_by(mark_skip) {
                let y = plot.bottom() - plot.h * tick;
                let (x0, x1) = match mark {
                    "in" => (plot.x, plot.x + 2.55),
                    "cross" => (plot.x - 2.0, plot.x + 2.0),
                    _ => (plot.x - 2.55, plot.x),
                };
                line(svg, (x0, y), (x1, y), tick_color);
            }
        } else {
            for tick in c.category_ticks().step_by(mark_skip) {
                let x = plot.x + plot.w * tick;
                let (y0, y1) = match mark {
                    "in" => (plot.bottom() - 2.55, plot.bottom()),
                    "cross" => (plot.bottom() - 2.0, plot.bottom() + 2.0),
                    _ => (plot.bottom(), plot.bottom() + 2.55),
                };
                line(svg, (x, y0), (x, y1), tick_color);
            }
        }
    }
    if !has_data_table && node.and_then(|n| c_val_attr(n, "tickLblPos")) != Some("none") {
        let outline_diagonal = if !c.horizontal && layout.rotation % 90 != 0 {
            let rad = f64::from(layout.rotation.abs()).to_radians();
            let aabb_x = layout.widest * rad.cos() + style.size * rad.sin();
            aabb_x > pitch * 0.92
        } else {
            false
        };
        for (i, text) in labels.iter().enumerate().step_by(stride) {
            let f = c.category(i as f64);
            if c.horizontal {
                let gutter = (left - horizontal_gap - title.map_or(4.0, |t| t.size() + 6.0))
                    .max(1.0);
                let x = plot.x - horizontal_gap;
                let y = plot.bottom() - plot.h * f + style.size * 0.287;
                if !text.contains('\n') && layout.measure(text) <= gutter {
                    style.label(svg, text, (x, y), "end", 0);
                    continue;
                }

                let line_pitch = style.size * 1.22;
                let slot_height = plot.h * stride as f64 / c.cat_count as f64;
                let max_lines = ((slot_height / line_pitch).floor() as usize).max(1);
                let lines = category_label_lines(text, gutter, &|part| layout.measure(part));
                if lines.len() > max_lines {
                    style.label(svg, &layout.fit(&lines.join(" "), gutter), (x, y), "end", 0);
                    continue;
                }
                let top = y - line_pitch * (lines.len().saturating_sub(1) as f64) * 0.5;
                for (line_index, line) in lines.iter().enumerate() {
                    style.label(
                        svg,
                        &layout.fit(line, gutter),
                        (x, top + line_pitch * line_index as f64),
                        "end",
                        0,
                    );
                }
            } else {
                let x = plot.x + plot.w * f;
                if layout.rotation != 0 {
                    let rad = f64::from(layout.rotation.abs()).to_radians();
                    let sin_r = rad.sin().max(0.25);
                    let cos_r = rad.cos();
                    let (anchor, available) = if layout.rotation < 0 {
                        let by_h = (layout.height - 6.0).max(10.0) / sin_r;
                        let by_x = if cos_r > 0.05 {
                            (x - 2.0).max(10.0) / cos_r
                        } else {
                            f64::INFINITY
                        };
                        ("end", by_h.min(by_x))
                    } else {
                        let by_h = (layout.height - 6.0).max(10.0) / sin_r;
                        let by_x = if cos_r > 0.05 {
                            (plot.right() + 3.0 - x).max(10.0) / cos_r
                        } else {
                            f64::INFINITY
                        };
                        ("start", by_h.min(by_x))
                    };
                    let fitted = layout.fit(text, available);
                    let cap_h = style.size * 0.72;
                    let sign = if layout.rotation < 0 { 1.0 } else { -1.0 };
                    let pos = (
                        x + sign * cap_h * 0.5 * sin_r,
                        plot.bottom() + style.size * 0.85 + cap_h * cos_r,
                    );
                    if !outline_diagonal
                        || !style.label_outlined(
                            svg,
                            &fitted,
                            pos,
                            anchor,
                            layout.rotation,
                            layout.face.as_ref(),
                        )
                    {
                        style.label(svg, &fitted, pos, anchor, layout.rotation);
                    }
                } else {
                    let rows = if layout.wrap || text.contains('\n') {
                        category_label_lines(text, (pitch - 4.0).max(1.0), &|part| layout.measure(part))
                    } else {
                        vec![text.clone()]
                    };
                    for (row, text) in rows.iter().take(3).enumerate() {
                        style.label(
                            svg,
                            &layout.fit(text, pitch - 4.0),
                            (x, plot.bottom() + style.size * (1.58 + row as f64 * 1.22)),
                            "middle",
                            0,
                        );
                    }
                }
            }
        }
    }
    if let Some(title) = title {
        if c.horizontal {
            title.draw_axis(svg, (plot.x - left + title.size(), plot.center().1), plot.h, -90);
        } else {
            let min_y = plot.bottom() + layout.height + title.size() * 0.65;
            let ideal_y = plot.bottom() + layout.height + title.size() * 1.47;
            let max_y = frame_bottom - 1.5;
            if max_y >= min_y {
                let y = ideal_y.min(max_y);
                title.draw_axis(svg, (plot.center().0, y), plot.w, 0);
            }
        }
    }
}

struct DataTable<'a, 'i> {
    node: Node<'a, 'i>,
    style: TextStyle,
    rows: usize,
}

impl DataTable<'_, '_> {
    fn height(&self) -> f64 {
        (self.rows + 1) as f64 * self.row_height()
    }

    fn row_height(&self) -> f64 {
        self.style.size * 1.15 + 1.5
    }

    fn draw(
        &self,
        svg: &mut String,
        groups: &[Group],
        names: &[String],
        plot: Rect,
        left: f64,
        reverse: bool,
        theme: &Theme,
    ) {
        let row_height = self.row_height();
        let top = plot.bottom() + 1.0;
        let right = plot.right();
        let bottom = top + self.height();
        let pitch = plot.w / names.len() as f64;
        let value_x = |col| plot.x + (col as f64 + 0.5) * pitch;
        let column = |i| if reverse { names.len() - 1 - i } else { i };
        let row_y = |row| top + row as f64 * row_height + self.style.size;
        let fit = |text: &str, width| fit_label(text, width, self.style.size);
        let pen = Stroke::axis(self.node, theme);
        let mut rule = |p1, p2| {
            if let Some(pen) = &pen {
                pen.line(svg, p1, p2);
            }
        };
        if c_bool_attr(self.node, "showOutline", false) {
            for (p1, p2) in [
                ((left, top), (right, top)),
                ((right, top), (right, bottom)),
                ((right, bottom), (left, bottom)),
                ((left, bottom), (left, top)),
            ] {
                rule(p1, p2);
            }
        }
        if c_bool_attr(self.node, "showHorzBorder", false) {
            for row in 1..=self.rows {
                let y = top + row as f64 * row_height;
                rule((left, y), (right, y));
            }
        }
        if c_bool_attr(self.node, "showVertBorder", false) {
            for col in 0..names.len() {
                let x = plot.x + col as f64 * pitch;
                rule((x, top), (x, bottom));
            }
        }
        for (i, label) in names.iter().enumerate() {
            let text = fit(label, pitch - 2.0);
            self.style.label(svg, &text, (value_x(column(i)), row_y(0)), "middle", 0);
        }
        let show_keys = c_bool_attr(self.node, "showKeys", false);
        let rows = groups.iter().flat_map(|group| {
            group.series.iter().map(move |series| (group, series))
        });
        for (i, (group, series)) in rows.enumerate() {
            let y = row_y(i + 1);
            let name_x = if show_keys {
                let size = self.style.size * 0.6;
                Rect { x: left + 2.0, y: y - size, w: size, h: size }.draw(svg, &series.data.color);
                left + size + 4.0
            } else {
                left + 2.0
            };
            let name = fit(&series.data.name, plot.x - name_x - 2.0);
            self.style.label(svg, &name, (name_x, y), "start", 0);
            for (col, &value) in series.data.values.iter().take(names.len()).enumerate() {
                if value.is_finite() {
                    let display = format_value(value, group.y_format, group.date1904);
                    let text = fit(&display, pitch - 2.0);
                    self.style.label(svg, &text, (value_x(column(col)), y), "middle", 0);
                }
            }
        }
    }
}

fn cartesian(
    svg: &mut String,
    plot_node: Node,
    groups: &[Group],
    axes: &HashMap<&str, Node>,
    frame: Rect,
    chart_box: Rect,
    saved_plot: Option<Rect>,
    theme: &Theme,
) {
    let names = category_names(groups);
    let primary = &groups[0];
    let horizontal = groups.iter().any(Group::horizontal);
    let mut ys: BTreeMap<&str, (Vec<f64>, Option<&str>)> = BTreeMap::new();
    let mut xs: BTreeMap<&str, (Vec<f64>, Option<&str>)> = BTreeMap::new();
    for g in groups {
        let (points, picture) = ys.entry(g.y_axis).or_default();
        points.extend(g.y_domain());
        if !g.stacked() {
            points.extend(g.errors(ErrorAxis::Y));
        }
        *picture = picture
            .or(g.y_format)
            .or_else(|| g.percent_stacked().then_some("0%"));
        if g.numeric_x() {
            let (points, picture) = xs.entry(g.x_axis).or_default();
            points.extend(
                g.series
                    .iter()
                    .flat_map(|s| s.data.x_values.iter())
                    .copied(),
            );
            points.extend(g.errors(ErrorAxis::X));
            *picture = picture.or(g.x_format);
        }
    }
    let make_scales = |domains: BTreeMap<_, (Vec<_>, Option<&str>)>, is_y| -> BTreeMap<_, _> {
        domains
            .into_iter()
            .map(|(id, (points, picture))| {
                let axis_groups_3d = is_y
                    && groups.iter().any(|g| g.y_axis == id)
                    && groups
                        .iter()
                        .filter(|g| g.y_axis == id)
                        .all(Group::is_3d);
                (
                    id,
                    Scale::formatted(
                        axes.get(id).copied(),
                        points,
                        picture,
                        primary.date1904,
                        is_y && groups
                            .iter()
                            .filter(|g| g.y_axis == id)
                            .all(Group::percent_stacked),
                        axis_groups_3d,
                        theme,
                    ),
                )
            })
            .collect()
    };
    let mut y_scales = make_scales(ys, true);
    let x_scales = make_scales(xs, false);
    let cat_node = axes.get(primary.x_axis).copied();
    let cat_axis = cat_node.map(|n| parse_axis(n, theme));
    let cat_title = cat_axis.as_ref().and_then(|a| a.title.as_ref());
    let cat_style = TextStyle::read(cat_node, theme, 10.0, false);
    let cat_font = cat_style.font_data();
    let is_right = |id, scale: &Scale| {
        id != primary.y_axis || scale.axis.as_ref().is_some_and(|a| a.ax_pos == "r")
    };
    let mut left: f64 = 10.0;
    let mut right: f64 = 10.0;
    let mut axis_bottom: f64 = 16.0;
    for (&id, scale) in &y_scales {
        let title = scale.axis.as_ref().and_then(|a| a.title.as_ref());
        if horizontal {
            left = left.max(scale.width() * 0.5 + 7.0);
            right = right.max(scale.width() * 0.5 + 10.0);
            axis_bottom = axis_bottom.max(
                scale.tick_style.size * 1.58
                    + title.map_or(9.5, |t| t.size() * 1.47 + 9.5),
            );
        } else {
            let size = scale.tick_style.size;
            let title_width = title.map_or_else(
                || {
                    scale
                        .axis
                        .as_ref()
                        .and_then(|a| a.placeholder_title_size)
                        .map_or(0.0, |sz| sz * 1.22 + 9.2)
                },
                |t| t.size() * 1.22 * t.axis_lines(frame.h * 0.90) as f64 + 9.2,
            );
            let width = scale.width() + size * 0.93 + 5.5 + title_width;
            if is_right(id, scale) {
                right = right.max(width);
            } else {
                left = left.max(width);
            }
        }
    }
    if horizontal {
        let cat_face = cat_font
            .as_deref()
            .and_then(|data| ttf_parser::Face::parse(data, 0).ok());
        let width = names
            .iter()
            .flat_map(|text| text.split('\n'))
            .map(|s| {
                font_width(s, cat_style.size, cat_face.as_ref())
                    .unwrap_or_else(|| label_width(s, cat_style.size))
            })
            .fold(0.0, f64::max);
        let gap_adjustment = horizontal_category_label_gap(cat_node) - DEFAULT_HORIZONTAL_LABEL_GAP_PT;
        left = left.max(width + cat_title.map_or(14.0, |t| t.size() + 17.0) + gap_adjustment);
    }
    if let Some(scale) = x_scales.get(primary.x_axis) {
        left = left.max(scale.width() * 0.5 + 7.0);
        right = right.max(scale.width() * 0.5 + 7.0);
        axis_bottom = cat_title.map_or(16.0, |t| t.size() + 18.0);
    }
    let data_table = child_ns(plot_node, C_NS, "dTable")
        .filter(|_| !horizontal && !primary.numeric_x() && !names.is_empty())
        .map(|node| DataTable {
            node,
            style: TextStyle::read(Some(node), theme, 8.0, false),
            rows: groups.iter().map(|g| g.series.len()).sum(),
        })
        .filter(|table| {
            let room = saved_plot.map_or(frame.h * 0.60, |plot| {
                chart_box.bottom() - plot.bottom() - 1.0
            });
            table.height() <= room
        });
    if let Some(table) = &data_table {
        let name_width = groups.iter().flat_map(|g| &g.series)
            .map(|s| label_width(&s.data.name, table.style.size))
            .fold(0.0, f64::max);
        left = left.max(name_width + table.style.size + 6.0);
    }
    let left_cap = if horizontal { frame.w * 0.44 } else { frame.w * 0.36 };
    let left = left.min(left_cap);
    let right = right.min(frame.w * 0.34);
    let width = saved_plot.map_or(frame.w - left - right, |plot| plot.w);
    let has_bars = groups.iter().any(|g| g.kind == Kind::Bar);
    let crossing = axes
        .get(primary.y_axis)
        .and_then(|n| c_val_attr(*n, "crossBetween"));
    let mid_cat = !has_bars && crossing == Some("midCat");
    let between_categories = has_bars && crossing == Some("between");
    let explicit_skip = cat_node
        .and_then(|n| c_val_attr(n, "tickLblSkip"))
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&v| v >= 2);
    let pitch = if mid_cat && names.len() > 1 {
        width / (names.len() - 1) as f64
    } else {
        width / names.len().max(1) as f64
    };
    let layout = category_layout_with_skip(
        &names,
        pitch,
        frame.h * 0.42,
        &cat_style,
        cat_font.as_deref(),
        axis_text_rotation(cat_node),
        explicit_skip,
    );
    let bottom = if horizontal || primary.numeric_x() {
        axis_bottom
    } else {
        layout.height + cat_title.map_or(4.0, |t| t.size() * 1.47 + 10.75)
    };
    let bottom = data_table.as_ref().map_or(bottom, |table| bottom.max(table.height() + 1.0));
    let mut raw_plot =
        saved_plot.unwrap_or_else(|| frame.inset(left, 10.0, right, bottom.min(frame.h * 0.60)));
    // When `crossBetween="midCat"` places the final category directly on `plot.right()`,
    // Excel shrinks the inner plot width so the last X tick label stays inside the chart frame.
    if mid_cat && saved_plot.is_some() && !horizontal && !names.is_empty() {
        let last_lbl = names.last().map_or("", String::as_str);
        let cat_face = cat_font
            .as_deref()
            .and_then(|data| ttf_parser::Face::parse(data, 0).ok());
        let last_w = font_width(last_lbl, cat_style.size, cat_face.as_ref())
            .unwrap_or_else(|| label_width(last_lbl, cat_style.size));
        let max_right = chart_box.right() - last_w * 0.5 - 5.5;
        if raw_plot.right() > max_right {
            raw_plot.w = (max_right - raw_plot.x).max(20.0);
        }
    }
    // For tilted 3D column/bar charts (`rotX != 0 || rotY != 0`), apply view3D `hPercent`
    // aspect framing and oblique 3D depth extrusion.
    let chart_el = plot_node.parent_element();
    let all_3d_col = !horizontal && groups.iter().all(|g| g.is_3d() && g.kind == Kind::Bar);
    let view3d = chart_el.and_then(|c| child_ns(c, C_NS, "view3D"));
    let (plot, wall_depth, bar_depth) = if all_3d_col
        && let Some(v3d) = view3d
    {
        let rot_x = c_val_attr(v3d, "rotX")
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(15.0);
        let rot_y = c_val_attr(v3d, "rotY")
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(20.0);
        if rot_x.abs() > 0.5 || rot_y.abs() > 0.5 {
            let h_pct = c_val_attr(v3d, "hPercent")
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|v| (20.0..=200.0).contains(v));
            let dx3 = (raw_plot.w * 0.025 * (rot_y / 20.0).clamp(-1.5, 1.5)).clamp(-16.0, 16.0);
            let dy3 = (raw_plot.h * 0.028 * (rot_x / 15.0).clamp(-1.5, 1.5)).clamp(-12.0, 12.0);
            let max_w = (raw_plot.w - dx3.abs()).max(10.0);
            let max_h = (raw_plot.h - dy3.abs()).max(10.0);
            let (fw, fh) = if let Some(hp) = h_pct {
                let ratio = hp / 100.0;
                let w_by_h = max_h / ratio;
                if w_by_h < max_w {
                    (w_by_h, max_h)
                } else {
                    (max_w, max_w * ratio)
                }
            } else {
                (max_w, max_h)
            };
            let fx = raw_plot.x + (raw_plot.w - fw - dx3.abs()) * 0.5 + (-dx3).max(0.0);
            let fy = raw_plot.y + (raw_plot.h - fh - dy3.abs()) * 0.5 + dy3.max(0.0);
            (
                Rect {
                    x: fx,
                    y: fy,
                    w: fw,
                    h: fh,
                },
                Some((dx3, dy3)),
                Some((dx3 * 0.58, dy3 * 0.58)),
            )
        } else {
            (raw_plot, None, None)
        }
    } else {
        (raw_plot, None, None)
    };
    let data_table = data_table.filter(|table| {
        plot.bottom() + 1.0 + table.height() <= chart_box.bottom()
            && plot.w / names.len() as f64 >= table.style.size
            && left >= table.style.size
    });
    for scale in y_scales.values_mut() {
        if horizontal {
            scale.coarsen_for_width(plot.w);
        } else {
            scale.coarsen_for_height(plot.h);
        }
    }
    if let Some((dx3, dy3)) = wall_depth {
        let back = Rect {
            x: plot.x + dx3,
            y: plot.y - dy3,
            w: plot.w,
            h: plot.h,
        };
        if let Some(wall) = chart_el.and_then(|c| child_ns(c, C_NS, "backWall")) {
            draw_shape_background(svg, wall, back, theme, "backWallBg");
        }
        // Left side wall and floor perspective quads.
        let _ = write!(
            svg,
            r##"<polygon points="{:.2},{:.2} {:.2},{:.2} {:.2},{:.2} {:.2},{:.2}" fill="#A6A6A6" stroke="#595959" stroke-width="0.6"/>"##,
            plot.x,
            plot.y,
            back.x,
            back.y,
            back.x,
            back.bottom(),
            plot.x,
            plot.bottom(),
        );
        let _ = write!(
            svg,
            r##"<polygon points="{:.2},{:.2} {:.2},{:.2} {:.2},{:.2} {:.2},{:.2}" fill="#BFBFBF" stroke="#595959" stroke-width="0.6"/>"##,
            plot.x,
            plot.bottom(),
            back.x,
            back.bottom(),
            back.right(),
            back.bottom(),
            plot.right(),
            plot.bottom(),
        );
    } else if !draw_shape_background(svg, plot_node, plot, theme, "plotBg") {
        if let Some(wall) = chart_el.and_then(|chart| child_ns(chart, C_NS, "backWall")) {
            draw_shape_background(svg, wall, plot, theme, "backWallBg");
        }
    }
    let left = (plot.x - frame.x).max(0.0);
    let right = (frame.right() - plot.right()).max(0.0);
    let coordinates = |g: &Group| Coordinates {
        plot,
        cat_count: names.len().max(1),
        horizontal,
        mid_cat,
        between_categories,
        bar_depth,
        x: x_scales.get(g.x_axis),
        reverse_categories: orientation(axes.get(g.x_axis).copied()),
        y: &y_scales[g.y_axis],
    };
    let implicit_grid = GridLines::implicit(theme);
    let no_grid = GridLines::default();
    for (&id, scale) in &y_scales {
        let at_right = is_right(id, scale);
        numeric_axis(
            svg,
            plot,
            scale,
            horizontal,
            at_right,
            scale.axis.as_ref().map_or(
                if id == primary.y_axis {
                    &implicit_grid
                } else {
                    &no_grid
                },
                |a| &a.grid,
            ),
            if at_right { right } else { left },
        );
    }
    if let Some(scale) = x_scales.get(primary.x_axis) {
        numeric_axis(
            svg,
            plot,
            scale,
            true,
            false,
            scale.axis.as_ref().map_or(&no_grid, |a| &a.grid),
            left,
        );
    } else {
        let has_zero_gridline = y_scales.get(primary.y_axis).is_some_and(|scale| {
            let grid = scale.axis.as_ref().map_or(&implicit_grid, |a| &a.grid);
            grid.major.is_some()
        });
        categories_axis(
            svg,
            &coordinates(primary),
            cat_node,
            cat_axis.as_ref(),
            &names,
            &layout,
            left,
            frame.bottom(),
            has_zero_gridline,
            data_table.is_some(),
        );
    }
    let (clip_x, clip_y, clip_w, clip_h) = if let Some((dx3, dy3)) = wall_depth {
        (
            plot.x + dx3.min(0.0) - 1.0,
            plot.y - dy3.max(0.0) - 1.0,
            plot.w + dx3.abs() + 2.0,
            plot.h + dy3.abs() + 2.0,
        )
    } else {
        (plot.x, plot.y, plot.w, plot.h)
    };
    let _ = write!(
        svg,
        r#"<defs><clipPath id="plot"><rect x="{clip_x:.3}" y="{clip_y:.3}" width="{clip_w:.3}" height="{clip_h:.3}"/></clipPath></defs><g clip-path="url(#plot)">"#
    );
    let mut labels = Vec::new();
    for g in groups {
        draw_group(svg, g, &coordinates(g), &mut labels);
    }
    svg.push_str("</g>");
    if let Some(table) = data_table {
        table.draw(svg, groups, &names, plot, frame.x, orientation(cat_node), theme);
    }
    for item in labels {
        item.draw(svg, frame, chart_box);
    }
}

fn radial(center: Point, radius: f64, fraction: f64) -> Point {
    let angle = fraction * TAU - FRAC_PI_2;
    (
        center.0 + radius * angle.cos(),
        center.1 + radius * angle.sin(),
    )
}

fn radar(
    svg: &mut String,
    group: &Group,
    axes: &HashMap<&str, Node>,
    plot: Rect,
    theme: &Theme,
) -> Option<()> {
    let categories = category_names(std::slice::from_ref(group));
    if categories.len() < 3 {
        return None;
    }
    let center = plot.center();
    let radius = (plot.w.min(plot.h) / 2.0 - 19.0).max(8.0);
    let scale = Scale::formatted(
        axes.get(group.y_axis).copied(),
        group.y_domain(),
        group.y_format,
        group.date1904,
        false,
        false,
        theme,
    );
    let reverse = orientation(axes.get(group.x_axis).copied());
    let f = |i| {
        let angle = i as f64 / categories.len() as f64;
        if reverse { -angle } else { angle }
    };
    for (_, magnitude) in scale.ticks().filter(|(_, f)| *f > 0.0) {
        path(
            svg,
            (0..categories.len()).map(|i| radial(center, radius * magnitude, f(i))),
            "#CBD5E1",
            "none",
            true,
            false,
        );
    }
    for (i, text) in categories.iter().enumerate() {
        line(svg, center, radial(center, radius, f(i)), "#CBD5E1");
        let p = radial(center, radius + 10.0, f(i));
        let align = if (p.0 - center.0).abs() < 3.0 {
            "middle"
        } else if p.0 < center.0 {
            "end"
        } else {
            "start"
        };
        let width = (plot.w - 2.0 * radius) * 0.46;
        label(
            svg,
            &fit_label(text, width, 8.2),
            (p.0, p.1 + 2.7),
            8.2,
            align,
            0,
        );
    }
    let style = c_val_attr(group.node, "radarStyle");
    for s in &group.series {
        let points: Vec<_> = s
            .data
            .values
            .iter()
            .enumerate()
            .filter_map(|(i, &v)| {
                Some((
                    i,
                    radial(center, radius * scale.fraction(v)?.clamp(0.0, 1.0), f(i)),
                ))
            })
            .collect();
        let color = &s.data.color;
        path(
            svg,
            points.iter().map(|p| p.1),
            color,
            if style == Some("filled") {
                color
            } else {
                "none"
            },
            true,
            false,
        );
        for (i, p) in points {
            if style == Some("marker") || s.colors.contains_key(&i) {
                circle(svg, p, 2.6, s.color(i));
            }
            if let Some((text, position)) =
                s.labels
                    .at(i, &categories[i], &s.data.name, s.data.values[i], None)
            {
                PointLabel {
                    text,
                    base: center,
                    end: p,
                    position,
                    horizontal: false,
                    visual: s.labels.visual(i),
                }
                .draw(svg, plot, plot);
            }
        }
    }
    Some(())
}

struct Slice<'a> {
    index: usize,
    value: f64,
    color: &'a str,
}

fn slice_paint(svg: &mut String, series: &PlotSeries, slice: &Slice, bounds: Rect) -> (String, f64) {
    if let Some(fill) = series.fill_for(slice.index) {
        let id = next_chart_def_id("pieFill");
        emit_shape_fill_paint(svg, &id, bounds, fill).unwrap_or_else(|| ("none".to_owned(), 1.0))
    } else {
        (slice.color.to_owned(), 1.0)
    }
}

fn slice_outline(series: &PlotSeries, index: usize, default: &str) -> String {
    if let Some(stroke) = series.point_strokes.get(&index) {
        let mut attrs = String::new();
        stroke.write_svg_attrs(&mut attrs);
        attrs
    } else if series.point_no_stroke.contains(&index) || series.series_no_stroke {
        String::new()
    } else {
        default.to_owned()
    }
}

fn fill_opacity(opacity: f64) -> String {
    if opacity < 0.999 {
        format!(r#" fill-opacity="{opacity:.4}""#)
    } else {
        String::new()
    }
}

#[allow(clippy::too_many_arguments)]
fn wedges(
    svg: &mut String,
    slices: &[Slice],
    center: Point,
    radius: f64,
    hole_ratio: f64,
    start: f64,
    labels: &mut Vec<PointLabel>,
    series: &PlotSeries,
    full_total: f64,
) {
    let total: f64 = slices.iter().map(|p| p.value).sum();
    if total <= 0.0 {
        return;
    }
    let max_explosion = slices
        .iter()
        .map(|s| series.explosion_for(s.index))
        .fold(0.0_f64, f64::max);
    let radius = if max_explosion > 0.0 {
        radius / (1.0 + max_explosion / 100.0)
    } else {
        radius
    };
    let mut shadow_layer = String::new();
    let mut wedge_layer = String::new();
    let mut angle = start;
    for s in slices {
        let f = s.value / total;
        let next = angle + f;
        let mid_angle = (angle + next) / 2.0;
        let slice_exp = series.explosion_for(s.index);
        let center = if slice_exp > 0.0 {
            radial(center, radius * (slice_exp / 100.0), mid_angle)
        } else {
            center
        };
        let pie_bbox = Rect {
            x: center.0 - radius,
            y: center.1 - radius,
            w: radius * 2.0,
            h: radius * 2.0,
        };
        let inner = radius * hole_ratio;
        let (fill_attr, fill_op) = slice_paint(svg, series, s, pie_bbox);
        let fill_op_attr = fill_opacity(fill_op);
        let stroke_attrs = slice_outline(series, s.index, r#" stroke="white" stroke-width="0.65""#);
        let mut geom_d = String::new();
        let mut even_odd = false;
        if f >= 1.0 - 1e-9 {
            if inner > 0.0 {
                even_odd = true;
                let _ = write!(
                    geom_d,
                    "M {:.2} {:.2} A {radius:.2} {radius:.2} 0 1 0 {:.2} {:.2} A {radius:.2} {radius:.2} 0 1 0 {:.2} {:.2} Z M {:.2} {:.2} A {inner:.2} {inner:.2} 0 1 1 {:.2} {:.2} A {inner:.2} {inner:.2} 0 1 1 {:.2} {:.2} Z",
                    center.0 + radius,
                    center.1,
                    center.0 - radius,
                    center.1,
                    center.0 + radius,
                    center.1,
                    center.0 + inner,
                    center.1,
                    center.0 - inner,
                    center.1,
                    center.0 + inner,
                    center.1
                );
            }
        } else {
            let a = radial(center, radius, angle);
            let b = radial(center, radius, next);
            let big = u8::from(f > 0.5);
            if inner > 0.0 {
                let ia = radial(center, inner, angle);
                let ib = radial(center, inner, next);
                let _ = write!(
                    geom_d,
                    "M {:.2} {:.2} A {radius:.2} {radius:.2} 0 {big} 1 {:.2} {:.2} L {:.2} {:.2} A {inner:.2} {inner:.2} 0 {big} 0 {:.2} {:.2} Z",
                    a.0, a.1, b.0, b.1, ib.0, ib.1, ia.0, ia.1
                );
            } else {
                let _ = write!(
                    geom_d,
                    "M {:.2} {:.2} L {:.2} {:.2} A {radius:.2} {radius:.2} 0 {big} 1 {:.2} {:.2} Z",
                    center.0, center.1, a.0, a.1, b.0, b.1
                );
            }
        }
        if let Some(sh) = series.shadow_for(s.index) {
            let mask = if geom_d.is_empty() {
                format!(
                    r##"<circle cx="{:.2}" cy="{:.2}" r="{radius:.2}" fill="#000000"/>"##,
                    center.0, center.1
                )
            } else if even_odd {
                format!(r##"<path d="{geom_d}" fill="#000000" fill-rule="evenodd"/>"##)
            } else {
                format!(r##"<path d="{geom_d}" fill="#000000"/>"##)
            };
            sh.draw_behind(&mut shadow_layer, pie_bbox, &mask);
        }
        if geom_d.is_empty() {
            let _ = write!(
                wedge_layer,
                r#"<circle cx="{:.2}" cy="{:.2}" r="{radius:.2}" fill="{fill_attr}"{fill_op_attr}{stroke_attrs}/>"#,
                center.0, center.1
            );
        } else if even_odd {
            let _ = write!(
                wedge_layer,
                r#"<path d="{geom_d}" fill="{fill_attr}"{fill_op_attr} fill-rule="evenodd"{stroke_attrs}/>"#
            );
        } else {
            let _ = write!(
                wedge_layer,
                r#"<path d="{geom_d}" fill="{fill_attr}"{fill_op_attr}{stroke_attrs}/>"#
            );
        }
        let name = series
            .data
            .categories
            .get(s.index)
            .map_or("", String::as_str);
        if let Some((text, position)) = series.labels.at(
            s.index,
            name,
            &series.data.name,
            s.value,
            Some(s.value / full_total),
        ) {
            let angle = (angle + next) / 2.0;
            let visual = series.labels.visual(s.index);
            let fraction = if hole_ratio > 0.0 {
                // Doughnut data labels sit centered inside the ring band; they do not have
                // an outer `bestFit` anchor.
                (1.0 + hole_ratio) * 0.5
            } else if visual.callout.is_some() {
                // Callout bubbles sit outside the pie circumference with room for the wedge pointer.
                1.48
            } else {
                let anchor_pos = if matches!(visual.manual_offset, Some((_, _, false)))
                    && !visual.explicit_position
                {
                    // OOXML/Excel pie `bestFit` factor-mode manualLayout offsets are measured
                    // from the outer label anchor (~1.14*R), not InsideEnd.
                    LabelPosition::Outside
                } else {
                    position
                };
                match anchor_pos {
                    LabelPosition::Outside => 1.14,
                    LabelPosition::InsideEnd => 0.75,
                    LabelPosition::Center => 0.54,
                    LabelPosition::InsideBase => 0.32,
                    _ => 0.75,
                }
            };
            let p = radial(center, radius * fraction, angle);
            labels.push(PointLabel {
                text,
                base: p,
                end: p,
                position: LabelPosition::Center,
                horizontal: false,
                visual,
            });
        }
        angle = next;
    }
    svg.push_str(&shadow_layer);
    svg.push_str(&wedge_layer);
}

fn darken_hex(hex: &str, factor: f64) -> String {
    let raw = hex.trim_start_matches('#');
    if raw.len() == 6 {
        if let Ok(v) = u32::from_str_radix(raw, 16) {
            let r = (f64::from((v >> 16) & 0xFF) * factor).round().clamp(0.0, 255.0) as u8;
            let g = (f64::from((v >> 8) & 0xFF) * factor).round().clamp(0.0, 255.0) as u8;
            let b = (f64::from(v & 0xFF) * factor).round().clamp(0.0, 255.0) as u8;
            return format!("#{r:02X}{g:02X}{b:02X}");
        }
    }
    hex.to_owned()
}

fn radial_xy(center: Point, rx: f64, ry: f64, fraction: f64) -> Point {
    let angle = fraction * TAU - FRAC_PI_2;
    (center.0 + rx * angle.cos(), center.1 + ry * angle.sin())
}

#[allow(clippy::too_many_arguments)]
fn wedges_3d(
    svg: &mut String,
    slices: &[Slice],
    center: Point,
    rx: f64,
    ry: f64,
    depth: f64,
    start: f64,
    labels: &mut Vec<PointLabel>,
    series: &PlotSeries,
    full_total: f64,
) {
    let total: f64 = slices.iter().map(|p| p.value).sum();
    if total <= 0.0 {
        return;
    }
    // 1. Сначала рисуем видимые передние 3D-стенки (нижняя полудуга fraction в [0.25..0.75] mod 1).
    let mut angle = start;
    for s in slices {
        let f = s.value / total;
        let next = angle + f;
        let side_opacity = match series.fill_for(s.index) {
            Some(ShapeFill::None) => 0.0,
            Some(ShapeFill::Solid(_, opacity)) => *opacity,
            _ => 1.0,
        };
        if side_opacity <= 1e-4 {
            angle = next;
            continue;
        }
        let side_color = darken_hex(s.color, 0.72);
        let side_alpha = fill_opacity(side_opacity);
        for shift in [0.0, 1.0, 2.0] {
            let lo = angle.max(0.25 + shift);
            let hi = next.min(0.75 + shift);
            if hi - lo > 1e-4 {
                let p0 = radial_xy(center, rx, ry, lo);
                let p1 = radial_xy(center, rx, ry, hi);
                let _ = write!(
                    svg,
                    r#"<path d="M {:.2} {:.2} A {rx:.2} {ry:.2} 0 0 1 {:.2} {:.2} L {:.2} {:.2} A {rx:.2} {ry:.2} 0 0 0 {:.2} {:.2} Z" fill="{side_color}"{side_alpha}/>"#,
                    p0.0,
                    p0.1,
                    p1.0,
                    p1.1,
                    p1.0,
                    p1.1 + depth,
                    p0.0,
                    p0.1 + depth,
                );
            }
        }
        angle = next;
    }
    // Top faces share the same point fill and outline as the flat pie.
    let bounds = Rect {
        x: center.0 - rx,
        y: center.1 - ry,
        w: 2.0 * rx,
        h: 2.0 * ry,
    };
    let mut angle = start;
    for s in slices {
        let f = s.value / total;
        let next = angle + f;
        let (paint, opacity) = slice_paint(svg, series, s, bounds);
        let alpha = fill_opacity(opacity);
        if f >= 1.0 - 1e-9 {
            let outline = slice_outline(series, s.index, "");
            let _ = write!(
                svg,
                r#"<ellipse cx="{:.2}" cy="{:.2}" rx="{rx:.2}" ry="{ry:.2}" fill="{paint}"{alpha}{outline}/>"#,
                center.0, center.1
            );
        } else {
            let a = radial_xy(center, rx, ry, angle);
            let b = radial_xy(center, rx, ry, next);
            let big = u8::from(f > 0.5);
            let outline = slice_outline(series, s.index, r#" stroke="white" stroke-width="0.65""#);
            let _ = write!(
                svg,
                r#"<path d="M {:.2} {:.2} L {:.2} {:.2} A {rx:.2} {ry:.2} 0 {big} 1 {:.2} {:.2} Z" fill="{paint}"{alpha}{outline}/>"#,
                center.0, center.1, a.0, a.1, b.0, b.1
            );
        }
        let name = series
            .data
            .categories
            .get(s.index)
            .map_or("", String::as_str);
        if let Some((text, position)) = series.labels.at(
            s.index,
            name,
            &series.data.name,
            s.value,
            Some(s.value / full_total),
        ) {
            let mid = (angle + next) / 2.0;
            let visual = series.labels.visual(s.index);
            let anchor_pos = if matches!(visual.manual_offset, Some((_, _, false)))
                && !visual.explicit_position
            {
                LabelPosition::Outside
            } else {
                position
            };
            let fraction = match anchor_pos {
                LabelPosition::Outside => 1.12,
                LabelPosition::InsideEnd => 0.80,
                LabelPosition::Center => 0.54,
                LabelPosition::InsideBase => 0.34,
                _ => 0.72,
            };
            let p = radial_xy(center, rx * fraction, ry * fraction, mid);
            labels.push(PointLabel {
                text,
                base: p,
                end: p,
                position: LabelPosition::Center,
                horizontal: false,
                visual,
            });
        }
        angle = next;
    }
}

#[allow(clippy::too_many_arguments)]
fn pie(
    svg: &mut String,
    chart: Node,
    group: &Group,
    palette: &[String],
    plot: Rect,
    chart_box: Rect,
    saved_plot: Option<Rect>,
    theme: &Theme,
) {
    let series = &group.series[0];
    let values: Vec<_> = series
        .data
        .values
        .iter()
        .enumerate()
        .filter(|(_, v)| v.is_finite() && **v > 0.0)
        .map(|(index, &value)| {
            let color = series
                .colors
                .get(&index)
                .unwrap_or(&palette[index % palette.len()]);
            Slice {
                index,
                value,
                color,
            }
        })
        .collect();
    let mut labels = Vec::new();
    let total: f64 = values.iter().map(|s| s.value).sum();
    let start = c_val_attr(group.node, "firstSliceAng")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0)
        / 360.0;
    let eff_plot = if let Some(mut sp) = saved_plot {
        if group.kind != Kind::SplitPie && sp.right() >= chart_box.right() - 1.0 {
            if let Some(mb) = child_ns(chart, C_NS, "legend")
                .and_then(|leg| saved_manual_box(leg, chart_box))
            {
                if mb.x > chart_box.center().0 && mb.x > sp.x + sp.h * 0.5 {
                    sp.w = (mb.x - sp.x).max(sp.h);
                }
            }
        }
        sp
    } else {
        plot
    };
    let has_outer_labels = saved_plot.is_none()
        && values.iter().any(|s| {
            let name = series
                .data
                .categories
                .get(s.index)
                .map_or("", String::as_str);
            matches!(
                series
                    .labels
                    .at(s.index, name, &series.data.name, s.value, Some(s.value / total)),
                Some((_, LabelPosition::Outside))
            )
        });
    let radius = if saved_plot.is_some() {
        eff_plot.w.min(eff_plot.h) * 0.5
    } else if has_outer_labels {
        plot.w.min(plot.h) * 0.37
    } else {
        plot.w.min(plot.h) * 0.43
    };
    let hole = c_val_attr(group.node, "holeSize")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(0.0)
        .clamp(0.0, 90.0);
    let hole_ratio = if group.node.tag_name().name() == "doughnutChart" {
        if hole > 0.0 { hole / 100.0 } else { 0.5 }
    } else {
        hole / 100.0
    };
    if group.kind != Kind::SplitPie || values.len() < 2 {
        if group.node.tag_name().name() == "pie3DChart" {
            let rot_x = child_ns(chart, C_NS, "view3D")
                .and_then(|v| c_val_attr(v, "rotX"))
                .and_then(|s| s.parse::<f64>().ok())
                .unwrap_or(30.0)
                .clamp(15.0, 80.0);
            let rx = (eff_plot.w * 0.46).min(eff_plot.h * 0.54);
            let ry = (rx * rot_x.to_radians().sin()).min(eff_plot.h * 0.44);
            let depth = (rx * 0.16 * rot_x.to_radians().cos()).clamp(4.0, 22.0);
            let center = (eff_plot.center().0, eff_plot.center().1 - depth * 0.35);
            wedges_3d(
                svg,
                &values,
                center,
                rx,
                ry,
                depth,
                start,
                &mut labels,
                series,
                total,
            );
        } else {
            wedges(
                svg,
                &values,
                eff_plot.center(),
                radius,
                hole_ratio,
                start,
                &mut labels,
                series,
                total,
            );
        }
        for item in labels {
            item.draw(svg, eff_plot, chart_box);
        }
        return;
    }
    let other_idx = series.data.values.len();
    let pos = c_val_attr(group.node, "splitPos")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(2.0);
    let cutoff = values.len().saturating_sub(pos.max(1.0) as usize).max(1);
    let custom: Vec<usize> = child_ns(group.node, C_NS, "custSplit")
        .into_iter()
        .flat_map(|n| n.children())
        .filter(|n| is_ns(*n, C_NS, "secondPiePt"))
        .filter_map(|n| n.attribute("val")?.parse().ok())
        .collect();
    let (left, right): (Vec<_>, Vec<_>) = values.into_iter().enumerate().partition(|(i, s)| {
        match c_val_attr(group.node, "splitType") {
            Some("cust") => !custom.contains(&s.index),
            Some("val") => s.value >= pos,
            Some("percent") => s.value * 100.0 / total >= pos,
            _ => *i < cutoff,
        }
    });
    let mut left: Vec<_> = left.into_iter().map(|(_, s)| s).collect();
    let right: Vec<_> = right.into_iter().map(|(_, s)| s).collect();
    if left.is_empty() || right.is_empty() {
        left.extend(right);
        wedges(
            svg,
            &left,
            eff_plot.center(),
            radius,
            0.0,
            start,
            &mut labels,
            series,
            total,
        );
        for item in labels {
            item.draw(svg, eff_plot, chart_box);
        }
        return;
    }
    let other: f64 = right.iter().map(|s| s.value).sum();
    let size = c_val_attr(group.node, "secondPieSize")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(75.0)
        .clamp(30.0, 100.0)
        / 100.0;
    let gap_pct = c_val_attr(group.node, "gapWidth")
        .and_then(|s| s.parse::<f64>().ok())
        .unwrap_or(100.0)
        .clamp(0.0, 500.0)
        / 100.0;
    let bar = c_val_attr(group.node, "ofPieType") == Some("bar");
    let second_w_ratio = if bar { size } else { 2.0 * size };
    let gap_ratio = 0.5 * gap_pct;
    let total_ratio = 2.0 + gap_ratio + second_w_ratio;
    let max_r1_by_h = if saved_plot.is_some() {
        eff_plot.h * 0.5
    } else {
        eff_plot.h * 0.45
    };
    let r1 = max_r1_by_h.min(eff_plot.w / total_ratio);
    let r2 = r1 * size;
    let gap = r1 * gap_ratio;
    let second_w = if bar { r2 } else { 2.0 * r2 };
    let total_w = 2.0 * r1 + gap + second_w;
    let left_x = eff_plot.x + (eff_plot.w - total_w) * 0.5;
    let c1 = (left_x + r1, eff_plot.center().1);
    let second_left = c1.0 + r1 + gap;
    let c2 = (second_left + second_w * 0.5, eff_plot.center().1);
    let ser_stroke = child_ns(group.node, C_NS, "serLines")
        .and_then(|n| Stroke::border(n, theme))
        .unwrap_or_else(|| Stroke {
            width: 0.75,
            color: "#7F7F7F".to_owned(),
            opacity: 1.0,
            gradient: None,
            dash: Vec::new(),
            round_cap: false,
        });
    for sign in [-1.0_f64, 1.0_f64] {
        let (p1, p2) = if bar {
            let end = (second_left, c2.1 + sign * r2);
            let dx = end.0 - c1.0;
            let dy = end.1 - c1.1;
            let d = dx.hypot(dy);
            let start_pt = if d > r1 + 0.5 {
                let ang = dy.atan2(dx) + sign * (r1 / d).acos();
                (c1.0 + r1 * ang.cos(), c1.1 + r1 * ang.sin())
            } else {
                (c1.0 + r1 * 0.68, c1.1 + sign * r1 * 0.55)
            };
            (start_pt, end)
        } else {
            let d = (c2.0 - c1.0).max(1.0);
            let cos_t = ((r1 - r2) / d).clamp(-1.0, 1.0);
            let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
            (
                (c1.0 + r1 * cos_t, c1.1 + sign * r1 * sin_t),
                (c2.0 + r2 * cos_t, c2.1 + sign * r2 * sin_t),
            )
        };
        ser_stroke.line(svg, p1, p2);
    }
    let other_color = series
        .colors
        .get(&other_idx)
        .map(String::as_str)
        .unwrap_or("#AEBBCB");
    left.push(Slice {
        index: other_idx,
        value: other,
        color: other_color,
    });
    wedges(
        svg,
        &left,
        c1,
        r1,
        0.0,
        0.25 + other / total / 2.0,
        &mut labels,
        series,
        total,
    );
    if bar {
        let mut y = c2.1 - r2;
        for s in &right {
            let h = 2.0 * r2 * s.value / other;
            let segment = Rect {
                x: second_left,
                y,
                w: r2,
                h,
            };
            if let Some(shadow) = series.shadow_for(s.index) {
                let mut mask = String::new();
                segment.draw(&mut mask, "#000000");
                shadow.draw_behind(svg, segment, &mask);
            }
            let (paint, opacity) = slice_paint(svg, series, s, segment);
            segment.draw_with_opacity(svg, &paint, opacity);
            if let Some(stroke) = series.point_strokes.get(&s.index) {
                stroke.draw_rect_border(svg, segment);
            }
            let name = series
                .data
                .categories
                .get(s.index)
                .map_or("", String::as_str);
            if let Some((text, _position)) = series.labels.at(
                s.index,
                name,
                &series.data.name,
                s.value,
                Some(s.value / total),
            ) {
                let p = (c2.0, y + h * 0.5);
                labels.push(PointLabel {
                    text,
                    base: p,
                    end: p,
                    position: LabelPosition::Center,
                    horizontal: false,
                    visual: series.labels.visual(s.index),
                });
            }
            y += h;
        }
    } else {
        wedges(svg, &right, c2, r2, 0.0, start, &mut labels, series, total);
    }
    for item in labels {
        item.draw(svg, eff_plot, chart_box);
    }
}

struct LegendItem<'a> {
    name: &'a str,
    color: &'a str,
    line: Option<&'a Stroke>,
    marker: bool,
}

fn draw_legend_swatch(svg: &mut String, item: &LegendItem, x: f64, y_base: f64, swatch_w: f64, font_size: f64) {
    if let Some(stroke) = item.line {
        let ym = y_base - font_size * 0.32;
        let gap = if swatch_w >= 26.0 { 2.8 } else { 2.1 };
        let line_len = (swatch_w - gap).max(8.0);
        stroke.swatch_line(svg, (x, ym), (x + line_len, ym));
        if item.marker {
            circle(svg, (x + line_len * 0.5, ym), 2.3, item.color);
        }
    } else {
        let sq = (font_size * 0.52).clamp(4.0, 5.5);
        Rect {
            x,
            y: y_base - sq - font_size * 0.08,
            w: sq,
            h: sq,
        }
        .draw(svg, item.color);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_legend(
    svg: &mut String,
    chart: Node,
    chart_box: Rect,
    frame: Rect,
    items: &mut [LegendItem],
    theme: &Theme,
    plot: Option<Rect>,
    horizontal_bars: bool,
    reverse_column_stack: bool,
) -> Rect {
    let Some(legend) = child_ns(chart, C_NS, "legend").filter(|_| !items.is_empty()) else {
        return frame;
    };
    let manual_box = saved_manual_box(legend, chart_box);
    let position = c_val_attr(legend, "legendPos").unwrap_or("r");
    let side = if let Some(mb) = manual_box {
        mb.w < mb.h * 1.8
    } else {
        matches!(position, "l" | "r" | "tr")
    };
    let style = TextStyle::read(Some(legend), theme, 10.0, false);
    let font = style.font_data();
    let face = font
        .as_deref()
        .and_then(|data| ttf_parser::Face::parse(data, 0).ok());
    let measure = |text: &str| {
        font_width(text, style.size, face.as_ref()).unwrap_or_else(|| label_width(text, style.size))
    };
    let line_height = style.size * 1.22;
    let has_line = items.iter().any(|it| it.line.is_some());
    let has_dashed_line = items
        .iter()
        .any(|it| it.line.is_some_and(|s| !s.dash.is_empty()));
    let sq = (style.size * 0.52).clamp(4.0, 5.5);
    // Word/Excel renders solid line legend keys at 19.2pt + ~2.1pt gap and extends
    // them to 25.2pt + ~2.8pt gap whenever any series uses a dashed stroke.
    let line_swatch_w = if has_dashed_line { 28.0 } else { 21.3 };
    let swatch_width = if has_line { line_swatch_w } else { sq + 3.0 };

    // Горизонтальная легенда (b/t или широкий manualLayout): компактный центрированный поток строк.
    if !side {
        let area = manual_box.unwrap_or(frame);
        let max_row_w = (area.w - 4.0).max(30.0);
        let sum_items_w: f64 = items.iter().map(|it| swatch_width + measure(it.name)).sum();
        let n_gaps = items.len().saturating_sub(1) as f64;
        let item_gap = if has_dashed_line {
            (style.size * 1.25).clamp(10.0, 17.5)
        } else if has_line {
            let base_gap = 6.5;
            if n_gaps > 0.0
                && sum_items_w + base_gap * n_gaps > max_row_w * 0.88
                && sum_items_w + 4.0 * n_gaps <= max_row_w
            {
                ((max_row_w - 8.0 - sum_items_w) / n_gaps).clamp(4.1, base_gap)
            } else {
                base_gap
            }
        } else {
            8.5
        };
        let single_row_w = sum_items_w + item_gap * n_gaps;
        if let Some(mb) = manual_box
            && items.len() >= 2
            && single_row_w > max_row_w
            && mb.h >= items.len() as f64 * (style.size * 1.08)
        {
            // Wide manualLayout box whose entries exceed one row and whose height fits
            // one entry per line: stack one entry per row without spilling below manual_box.
            draw_shape_background(svg, legend, mb, theme, "legendBg");
            let is_side_pos = matches!(position, "l" | "r" | "tr");
            let step = if is_side_pos {
                (mb.h / items.len() as f64).min(style.size * 2.2)
            } else {
                (mb.h / items.len() as f64).min(style.size * 1.32)
            };
            let stack_h = items.len() as f64 * step;
            let y_start = mb.y + ((mb.h - stack_h) * 0.5).max(0.0);
            let block_w = items
                .iter()
                .map(|it| swatch_width + measure(it.name))
                .fold(0.0, f64::max)
                .min((mb.w - 4.0).max(20.0));
            let x_block = if is_side_pos && !(has_line && block_w + 6.0 < mb.w) {
                mb.x + 1.5
            } else {
                mb.x + ((mb.w - block_w) * 0.5).max(2.0)
            };
            let avail_text = (mb.right() - x_block - swatch_width - 2.0).max(12.0);
            for (r_idx, it) in items.iter().enumerate() {
                let y = if is_side_pos {
                    y_start + (r_idx as f64 + 0.5) * step + style.size * 0.35
                } else {
                    y_start + style.size + r_idx as f64 * step
                };
                if y >= chart_box.bottom() + 2.0 {
                    break;
                }
                draw_legend_swatch(svg, it, x_block, y, swatch_width, style.size);
                let text = if measure(it.name) > avail_text + 0.5 {
                    fit_label(it.name, avail_text, style.size)
                } else {
                    it.name.to_owned()
                };
                style.label(svg, &text, (x_block + swatch_width, y), "start", 0);
            }
            if c_bool_attr(legend, "overlay", false) || plot.is_some() {
                return frame;
            }
            if mb.y > frame.center().1 {
                let cut = (frame.bottom() - mb.y + 2.0).max(0.0).min(frame.h * 0.45);
                return frame.inset(0.0, 0.0, 0.0, cut);
            }
            let cut = (mb.bottom() - frame.y + 2.0).max(0.0).min(frame.h * 0.45);
            return frame.inset(0.0, cut, 0.0, 0.0);
        }
        let max_rows = if manual_box.is_some() {
            ((area.h + 4.0) / line_height).floor().max(1.0) as usize
        } else {
            ((frame.h * 0.35 - 4.0) / line_height).floor().max(1.0) as usize
        };
        let mut rows: Vec<Vec<(usize, f64)>> = Vec::new();
        let mut cur_row: Vec<(usize, f64)> = Vec::new();
        let mut cur_w = 0.0;
        for (idx, it) in items.iter().enumerate() {
            let iw = (swatch_width + measure(it.name)).min(max_row_w);
            let needed = if cur_row.is_empty() { iw } else { cur_w + item_gap + iw };
            if !cur_row.is_empty() && needed > max_row_w && rows.len() + 1 < max_rows {
                rows.push(std::mem::take(&mut cur_row));
                cur_row.push((idx, iw));
                cur_w = iw;
            } else {
                cur_row.push((idx, iw));
                cur_w = needed;
            }
        }
        if !cur_row.is_empty() {
            rows.push(cur_row);
        }
        let bottom_extra = if manual_box.is_none() && position != "t" {
            if has_line {
                14.0
            } else if !horizontal_bars {
                11.5
            } else {
                6.0
            }
        } else {
            6.0
        };
        let height = rows.len() as f64 * line_height + bottom_extra;
        let y_start = if let Some(mb) = manual_box {
            mb.y + ((mb.h - rows.len() as f64 * line_height) * 0.5).max(0.0)
        } else if position == "t" {
            frame.y
        } else {
            let y_pad = if has_line {
                4.0
            } else if !horizontal_bars {
                5.5
            } else {
                0.0
            };
            (frame.bottom() - height + y_pad).max(frame.y)
        };
        let bg_box = manual_box.unwrap_or(Rect {
            x: area.x,
            y: y_start,
            w: area.w,
            h: height,
        });
        draw_shape_background(svg, legend, bg_box, theme, "legendBg");
        let max_cols = rows.iter().map(Vec::len).max().unwrap_or(1);
        if let Some(mb) = manual_box
            && rows.len() >= 2
            && max_cols >= 2
        {
            // Multi-row multi-column bottom/top manualLayout legend: Excel lays entries out
            // on a uniform column grid so columns align vertically across rows.
            let col_w = mb.w / max_cols as f64;
            let max_item_w = items
                .iter()
                .map(|it| swatch_width + measure(it.name))
                .fold(0.0, f64::max)
                .min(col_w - 2.0);
            let col_pad = ((col_w - max_item_w) * 0.5).max(2.0).min(col_w * 0.25);
            let step_y = (mb.h / rows.len() as f64).clamp(style.size * 1.08, style.size * 1.85);
            let grid_h = rows.len() as f64 * step_y;
            let y0 = mb.y + ((mb.h - grid_h) * 0.5).max(0.0);
            let avail_text = (col_w - col_pad - swatch_width - 2.0).max(12.0);
            for (r_idx, row) in rows.iter().enumerate() {
                let y = y0 + style.size + (step_y - style.size) * 0.22 + r_idx as f64 * step_y;
                if y >= chart_box.bottom() + 2.0 {
                    break;
                }
                for (c_idx, &(idx, _)) in row.iter().enumerate() {
                    let it = &items[idx];
                    let x = mb.x + c_idx as f64 * col_w + col_pad;
                    draw_legend_swatch(svg, it, x, y, swatch_width, style.size);
                    let text = if measure(it.name) > avail_text + 0.5 {
                        fit_label(it.name, avail_text, style.size)
                    } else {
                        it.name.to_owned()
                    };
                    style.label(svg, &text, (x + swatch_width, y), "start", 0);
                }
            }
        } else {
            for (r_idx, row) in rows.iter().enumerate() {
                let row_w: f64 = row.iter().map(|(_, w)| *w).sum::<f64>()
                    + item_gap * row.len().saturating_sub(1) as f64;
                let mut x = area.x + ((area.w - row_w) * 0.5).max(4.0);
                let y = y_start + style.size + 1.5 + r_idx as f64 * line_height;
                if y >= chart_box.bottom() + 2.0 {
                    break;
                }
                for &(idx, iw) in row {
                    let it = &items[idx];
                    draw_legend_swatch(svg, it, x, y, swatch_width, style.size);
                    let avail_text = (iw - swatch_width).max(12.0);
                    let text = if measure(it.name) > avail_text + 0.5 {
                        fit_label(it.name, avail_text, style.size)
                    } else {
                        it.name.to_owned()
                    };
                    style.label(svg, &text, (x + swatch_width, y), "start", 0);
                    x += iw + item_gap;
                }
            }
        }
        if c_bool_attr(legend, "overlay", false) || plot.is_some() {
            return frame;
        }
        if let Some(mb) = manual_box {
            if mb.y > frame.center().1 {
                let cut = (frame.bottom() - mb.y + 2.0).max(0.0).min(frame.h * 0.45);
                return frame.inset(0.0, 0.0, 0.0, cut);
            }
            let cut = (mb.bottom() - frame.y + 2.0).max(0.0).min(frame.h * 0.45);
            return frame.inset(0.0, cut, 0.0, 0.0);
        }
        return if position == "t" {
            frame.inset(0.0, height, 0.0, 0.0)
        } else {
            frame.inset(0.0, 0.0, 0.0, height)
        };
    }

    let longest = items.iter().map(|it| measure(it.name)).fold(0.0, f64::max);
    let area = manual_box.unwrap_or(frame);
    let rows = if let Some(mb) = manual_box {
        (mb.h / (style.size * 1.15)).floor().max(1.0) as usize
    } else {
        ((area.h - 10.0) / line_height).floor().max(1.0) as usize
    };
    let cols = items.len().div_ceil(rows);
    let ratio = if items.len() == 1 {
        0.356
    } else if cols == 1 {
        0.245
    } else {
        0.38
    };
    let limit = if let Some(mb) = manual_box {
        mb.w
    } else {
        match (position, plot) {
            ("l", Some(plot)) => (plot.x - chart_box.x - 4.0).max(25.0),
            ("r" | "tr", Some(plot)) => (chart_box.right() - plot.right() - 4.0).max(25.0),
            _ => frame.w * ratio,
        }
    };
    let pad_side = if plot.is_some() && manual_box.is_none() {
        8.0
    } else {
        13.0
    };
    let width = if let Some(mb) = manual_box {
        mb.w.max(25.0)
    } else {
        ((longest + swatch_width + pad_side) * cols as f64).clamp(25.0, limit.max(25.0))
    };
    let cols = cols.min((width / 28.0).floor().max(1.0) as usize);
    let rows = rows.min(items.len().div_ceil(cols));
    let column_width = if manual_box.is_some() {
        (width - 2.0).max(16.0) / cols as f64
    } else {
        (width - if plot.is_some() { 4.0 } else { 8.0 }) / cols as f64
    };
    let text_width = if manual_box.is_some() {
        (column_width - swatch_width - 0.5).max(12.0)
    } else {
        (column_width - swatch_width - if plot.is_some() { 1.0 } else { 3.0 }).max(12.0)
    };
    if reverse_column_stack {
        items.reverse();
    }
    let entries: Vec<_> = items
        .iter()
        .take(cols * rows)
        .map(|it| {
            let lines = if cols == 1 {
                wrap_legend(it.name, text_width, &measure)
            } else {
                vec![it.name.to_string()]
            };
            (lines, it)
        })
        .collect();
    let max_lines = entries
        .iter()
        .map(|(lines, _)| lines.len())
        .max()
        .unwrap_or(1);
    let row_height = if let Some(mb) = manual_box {
        let ideal = line_height * max_lines as f64 + style.size * 0.35;
        let avail_per_row = (mb.h - 2.0).max(style.size) / rows.max(1) as f64;
        ideal.min(avail_per_row.max(style.size * 1.02))
    } else {
        line_height * max_lines as f64 + style.size * 0.6
    };
    let height = rows as f64 * row_height + 6.0;
    let x = if let Some(mb) = manual_box {
        mb.x
    } else if matches!(position, "r" | "tr") {
        (chart_box.right() - width - 3.0).max(frame.x)
    } else {
        frame.x
    };
    let y = if let Some(mb) = manual_box {
        mb.y
    } else {
        match position {
            "t" | "tr" => frame.y,
            "l" | "r" => frame.center().1 - height * 0.5,
            _ => frame.bottom() - height,
        }
        .max(frame.y)
    };
    draw_shape_background(
        svg,
        legend,
        manual_box.unwrap_or(Rect {
            x,
            y,
            w: width,
            h: height,
        }),
        theme,
        "legendBg",
    );
    let y_limit = manual_box.map_or(frame.bottom(), |mb| mb.bottom() + style.size * 0.45);
    let top_pad = if manual_box.is_some() { 1.0 } else { 2.0 };
    let left_pad = if let Some(mb) = manual_box {
        if has_line && cols == 1 && (longest + swatch_width) + 8.0 < mb.w {
            ((mb.w - (longest + swatch_width)) * 0.5).max(1.5).min(mb.w * 0.35)
        } else {
            1.5
        }
    } else {
        3.0
    };
    for (i, (lines, item)) in entries.iter().enumerate() {
        let (col, row) = (i / rows, i % rows);
        let x = x + left_pad + col as f64 * column_width;
        let y = y + style.size + top_pad + row as f64 * row_height;
        if y >= y_limit {
            continue;
        }
        draw_legend_swatch(svg, item, x, y, swatch_width, style.size);
        for (j, text) in lines.iter().enumerate() {
            let y = y + j as f64 * line_height;
            if y >= y_limit {
                break;
            }
            let line = if measure(text) > text_width {
                fit_label(text, text_width, style.size)
            } else {
                text.clone()
            };
            style.label(svg, &line, (x + swatch_width, y), "start", 0);
        }
    }
    if c_bool_attr(legend, "overlay", false) || plot.is_some() {
        return frame;
    }
    match position {
        "l" => frame.inset(width, 0.0, 0.0, 0.0),
        "r" | "tr" => frame.inset(0.0, 0.0, width, 0.0),
        "t" => frame.inset(0.0, height, 0.0, 0.0),
        _ => frame.inset(0.0, 0.0, 0.0, height),
    }
}

fn wrap_legend(text: &str, width: f64, measure: &impl Fn(&str) -> f64) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() {
            if measure(&line) + measure(" ") + measure(word) > width {
                lines.push(std::mem::take(&mut line));
            } else {
                line.push(' ');
            }
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

pub(super) fn render(
    chart: Node,
    plot: Node,
    theme: &Theme,
    palette: &[String],
    w: f64,
    h: f64,
) -> Option<String> {
    let nodes: Vec<_> = plot
        .children()
        .filter_map(|n| kind(n).map(|k| (n, k)))
        .collect();
    let axes: HashMap<_, _> = plot
        .children()
        .filter(|n| {
            n.tag_name().namespace() == Some(C_NS)
                && matches!(n.tag_name().name(), "catAx" | "dateAx" | "valAx")
        })
        .filter_map(|n| Some((c_val_attr(n, "axId")?, n)))
        .collect();
    let axis_title = axes.values().any(|&n| child_ns(n, C_NS, "title").is_some());
    let wide_categories = nodes.iter().any(|(node, k)| {
        !matches!(k, Kind::Pie | Kind::SplitPie)
            && node
                .children()
                .filter(|ser| is_ns(*ser, C_NS, "ser"))
                .filter_map(|ser| child_ns(ser, C_NS, "cat"))
                .any(|cat| {
                    let values = extract_str_points(cat);
                    let slot = (w - 54.0) / values.len().max(1) as f64;
                    values.iter().any(|s| label_width(s, AXIS_FONT) > slot)
                })
    });
    let chart_box = Rect {
        x: 0.0,
        y: 0.0,
        w,
        h,
    };
    let saved_plot = saved_inner_plot(plot, chart_box);
    let blanks_as_zero = c_val_attr(chart, "dispBlanksAs") == Some("zero");
    let extended = nodes.len() > 1
        || saved_plot.is_some()
        || blanks_as_zero
        || child_ns(plot, C_NS, "dTable").is_some()
        || wide_categories
        || child_ns(chart, C_NS, "legend").is_some()
        || child_ns(chart, C_NS, "backWall")
            .and_then(|bw| child_ns(bw, C_NS, "spPr"))
            .is_some()
        || axis_title
        || nodes
            .iter()
            .any(|(node, k)| matches!(k, Kind::Bubble | Kind::Radar | Kind::SplitPie)
                || matches!(k, Kind::Line | Kind::Area) && (
                    matches!(c_val_attr(*node, "grouping"), Some("stacked" | "percentStacked"))
                    || child_ns(*node, C_NS, "dropLines").is_some()
                ))
        || plot.descendants().any(|n| {
            (n.tag_name().namespace() == Some(C_NS)
                && (matches!(
                    n.tag_name().name(),
                    "dPt" | "logBase" | "trendline" | "scatterChart"
                ) || is_ns(n, C_NS, "catAx") && child_ns(n, C_NS, "majorGridlines").is_some()
                    || matches!(n.tag_name().name(), "errBars" | "dLbls" | "dateAx")
                    || is_ns(n, C_NS, "numFmt")
                        && n.attribute("formatCode")
                            .is_some_and(|s| !s.eq_ignore_ascii_case("General"))
                    || (is_ns(n, C_NS, "orientation") && n.attribute("val") == Some("maxMin"))
                    || (is_ns(n, C_NS, "overlap")
                        && n.attribute("val").is_some_and(|v| v != "0"))
                    || (is_ns(n, C_NS, "explosion")
                        && n.attribute("val").is_some_and(|v| v != "0"))))
                || is_ns(n, C_NS, "tickLblSkip")
                || is_ns(n, C_NS, "smooth")
                    && n.parent_element().is_some_and(|parent| c_bool_attr(parent, "smooth", false))
                || is_ns(n, A_NS, "pattFill")
                || (is_ns(n, A_NS, "effectLst")
                    && !n.ancestors().any(|a| a.tag_name().name() == "hiddenEffects")
                    && child_ns(n, A_NS, "outerShdw").is_some())
        });
    if !extended {
        return None;
    }
    let date1904 = c_bool_attr(chart.parent_element()?, "date1904", false);
    let groups: Vec<_> = nodes
        .into_iter()
        .map(|(n, k)| parse_group(n, k, &axes, theme, palette, date1904, blanks_as_zero))
        .filter(|g| !g.series.is_empty())
        .collect();
    let first = groups.first()?;
    let root_font = crate::wmf::svg_font_family_stack_with_defaults("Calibri", &["Arial"]);
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w:.2}pt" height="{h:.2}pt" viewBox="0 0 {w:.2} {h:.2}" font-family="{root_font}">"#
    );
    draw_chart_background(&mut svg, chart.parent_element(), chart_box, theme);
    let mut title_svg = String::new();
    let top = draw_chart_title(&mut title_svg, chart, theme, w, h).unwrap_or(1.0);
    let deleted_legend: HashSet<usize> = child_ns(chart, C_NS, "legend")
        .into_iter()
        .flat_map(|leg| leg.children())
        .filter(|n| is_ns(*n, C_NS, "legendEntry") && c_bool_attr(*n, "delete", false))
        .filter_map(|n| c_val_attr(n, "idx")?.parse::<usize>().ok())
        .collect();
    let circular = matches!(first.kind, Kind::Pie | Kind::SplitPie);
    let mut items: Vec<LegendItem<'_>> = if circular {
        let s = &first.series[0];
        s.data
            .categories
            .iter()
            .enumerate()
            .filter(|(i, _)| !deleted_legend.contains(i))
            .map(|(i, name)| LegendItem {
                name: name.as_str(),
                color: s
                    .colors
                    .get(&i)
                    .unwrap_or(&palette[i % palette.len()])
                    .as_str(),
                line: None,
                marker: false,
            })
            .collect()
    } else {
        groups
            .iter()
            .flat_map(|g| {
                let is_line = g.kind == Kind::Line;
                g.series.iter().map(move |s| LegendItem {
                    name: s.data.name.as_str(),
                    color: s.data.color.as_str(),
                    line: is_line.then_some(s.line_stroke.as_ref()).flatten(),
                    marker: is_line && s.data.line_markers,
                })
            })
            .enumerate()
            .filter(|(idx, _)| !deleted_legend.contains(idx))
            .map(|(_, item)| item)
            .collect()
    };
    if groups.len() == 1 && first.horizontal() && !orientation(axes.get(first.x_axis).copied()) {
        items.reverse();
    }
    // A side legend reads the series in the same top-down order as the stack.
    let reverse_column_stack = groups.len() == 1
        && first.kind == Kind::Bar
        && !first.horizontal()
        && first.stacked()
        && !orientation(axes.get(first.y_axis).copied());
    let frame = chart_box.inset(1.0, top, 1.0, 5.0);
    let horizontal_bars = groups.iter().any(Group::horizontal);
    let frame = draw_legend(
        &mut svg,
        chart,
        chart_box,
        frame,
        &mut items,
        theme,
        saved_plot,
        horizontal_bars,
        reverse_column_stack,
    );
    match first.kind {
        Kind::Radar => radar(&mut svg, first, &axes, frame, theme)?,
        Kind::Pie | Kind::SplitPie => pie(&mut svg, chart, first, palette, frame, chart_box, saved_plot, theme),
        _ => cartesian(&mut svg, plot, &groups, &axes, frame, chart_box, saved_plot, theme),
    }
    svg.push_str(&title_svg);
    svg.push_str("</svg>");
    Some(svg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_inner_bounds_are_relative_to_the_chart() {
        let xml = format!(
            r#"<c:plotArea xmlns:c="{C_NS}"><c:layout><c:manualLayout>
            <c:layoutTarget val="inner"/><c:xMode val="edge"/><c:yMode val="edge"/>
            <c:x val="0.1"/><c:y val="0.2"/><c:w val="0.6"/><c:h val="0.5"/>
            </c:manualLayout></c:layout></c:plotArea>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let chart = Rect { x: 0.0, y: 0.0, w: 500.0, h: 200.0 };
        let rect = saved_inner_plot(doc.root_element(), chart).unwrap();
        assert_eq!((rect.x, rect.y, rect.w, rect.h), (50.0, 40.0, 300.0, 100.0));
    }

    const SERIES: &str = r#"<c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:v>Revenue</c:v></c:tx>
      <c:dPt><c:idx val="1"/><c:spPr><a:solidFill><a:srgbClr val="D14F68"/></a:solidFill></c:spPr></c:dPt>
      <c:cat><c:strLit><c:ptCount val="3"/><c:pt idx="0"><c:v>One</c:v></c:pt>
      <c:pt idx="1"><c:v>Two</c:v></c:pt><c:pt idx="2"><c:v>Three</c:v></c:pt></c:strLit></c:cat>
      <c:val><c:numLit><c:formatCode>General</c:formatCode><c:ptCount val="3"/>
      <c:pt idx="0"><c:v>4</c:v></c:pt><c:pt idx="1"><c:v>10</c:v></c:pt><c:pt idx="2"><c:v>20</c:v></c:pt></c:numLit></c:val></c:ser>"#;

    fn svg(plot: &str) -> String {
        svg_with_legend(plot, r#"<c:legendPos val="b"/>"#)
    }

    fn svg_with_legend(plot: &str, legend: &str) -> String {
        let xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}">
            <c:chart><c:plotArea>{plot}</c:plotArea><c:legend>{legend}</c:legend></c:chart></c:chartSpace>"#
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let svg = crate::charts::render_chart_svg(xml.as_bytes(), &theme, 360.0, 220.0).unwrap();
        roxmltree::Document::parse(&svg).unwrap();
        svg
    }

    fn axis(id: i32, position: &str, title: &str, scaling: &str) -> String {
        format!(
            r#"<c:valAx><c:axId val="{id}"/><c:scaling>{scaling}</c:scaling><c:axPos val="{position}"/>
            <c:title><c:tx><c:rich><a:p><a:r><a:t>{title}</a:t></a:r></a:p></c:rich></c:tx></c:title></c:valAx>"#
        )
    }

    #[test]
    fn chart_data_table_paints_cached_values_and_category_headers() {
        let svg = svg(&format!(
            r#"<c:barChart><c:barDir val="col"/>{SERIES}</c:barChart>
                <c:dTable><c:showHorzBorder val="1"/><c:showVertBorder val="1"/>
                <c:showOutline val="1"/><c:showKeys val="1"/></c:dTable>"#,
        ));
        let doc = roxmltree::Document::parse(&svg).unwrap();
        let text_y = |label| {
            doc.descendants().filter(|node| node.has_tag_name("text") && node.text() == Some(label))
                .filter_map(|node| node.attribute("y")?.parse::<f64>().ok())
                .max_by(f64::total_cmp)
                .unwrap()
        };
        assert_eq!(text_y("One"), text_y("Three"));
        assert_eq!(text_y("4"), text_y("10"));
        assert!(text_y("4") > text_y("One"));
    }

    #[test]
    fn compact_chart_honors_table_room_below_its_saved_plot() {
        let xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart>
                <c:title><c:tx><c:rich><a:p><a:r><a:t>Summary</a:t></a:r></a:p></c:rich></c:tx></c:title>
                <c:plotArea>
                    <c:layout><c:manualLayout><c:layoutTarget val="inner"/>
                        <c:xMode val="edge"/><c:yMode val="edge"/>
                        <c:x val="0.22"/><c:y val="0.1"/><c:w val="0.74"/><c:h val="0.24"/>
                    </c:manualLayout></c:layout>
                    <c:barChart><c:barDir val="col"/>{SERIES}{SERIES}{SERIES}</c:barChart>
                    <c:dTable/>
                </c:plotArea></c:chart></c:chartSpace>"#,
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let svg = crate::charts::render_chart_svg(xml.as_bytes(), &theme, 197.0, 86.0).unwrap();
        assert_eq!(svg.matches(">Revenue</text>").count(), 3);
    }

    #[test]
    fn line_and_scatter_smoothing_follow_the_series_setting() {
        let scatter = SERIES.replace("c:val", "c:yVal").replace("c:cat", "c:xVal");
        let scatter = scatter
            .replace("c:strLit", "c:numLit")
            .replace(">One<", ">1<").replace(">Two<", ">3<").replace(">Three<", ">5<");
        for (kind, settings, series) in [
            ("lineChart", r#"<c:smooth val="1"/>"#, SERIES),
            ("scatterChart", r#"<c:scatterStyle val="smoothMarker"/>"#, &scatter),
        ] {
            let draw = |series: &str| svg(&format!("<c:{kind}>{settings}{series}</c:{kind}>"));
            let smoothed = draw(series);
            let doc = roxmltree::Document::parse(&smoothed).unwrap();
            let path = doc
                .descendants()
                .filter(|n| n.has_tag_name("path"))
                .filter_map(|n| n.attribute("d"))
                .find(|path| path.starts_with("M ") && path.matches(" C ").count() == 2)
                .expect("three data points produce two cubic segments");
            assert!(!path.contains("NaN"));
            let series = series.replace("</c:ser>", r#"<c:smooth val="0"/></c:ser>"#);
            let straight = draw(&series);
            assert!(straight.contains("<polyline points="));
            assert!(!straight.contains(" C "));
        }
    }

    #[test]
    fn smoothing_alone_enables_curves_on_a_simple_line_chart() {
        let xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}"><c:chart><c:plotArea><c:lineChart>
                <c:ser><c:val><c:numLit><c:ptCount val="3"/>
                  <c:pt idx="0"><c:v>3</c:v></c:pt>
                  <c:pt idx="1"><c:v>6</c:v></c:pt>
                  <c:pt idx="2"><c:v>4</c:v></c:pt>
                </c:numLit></c:val><c:smooth/></c:ser>
            </c:lineChart></c:plotArea></c:chart></c:chartSpace>"#,
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let smooth = crate::charts::render_chart_svg(xml.as_bytes(), &theme, 360.0, 220.0).unwrap();
        assert!(smooth.contains(r#"<path d="M "#) && smooth.matches(" C ").count() == 2);
    }

    #[test]
    fn line_series_can_hide_markers_and_keep_its_drop_lines() {
        let series = SERIES.replace(
            "<c:ser>", r#"<c:ser><c:marker><c:symbol val="none"/></c:marker>"#,
        );
        let chart = format!(r#"<c:lineChart>{series}
            <c:dropLines><c:spPr><a:ln w="12700"><a:solidFill><a:srgbClr val="689A87"/>
            </a:solidFill></a:ln></c:spPr></c:dropLines></c:lineChart>"#);
        let picture = svg(&chart);
        let doc = roxmltree::Document::parse(&picture).unwrap();
        assert_eq!(doc.descendants().filter(|n| n.has_tag_name("circle")).count(), 0);
        let lines = doc.descendants().filter(|n| {
            n.has_tag_name("line")
                && n.attribute("stroke").is_some_and(|s| s.eq_ignore_ascii_case("#689A87"))
        });
        assert_eq!(lines.count(), 3);
    }

    #[test]
    fn series_solid_paint_and_legend_use_linear_drawingml_tint() {
        let series = SERIES.replace(
            "<c:ser>",
            r#"<c:ser><c:spPr><a:solidFill><a:srgbClr val="000000">
            <a:tint val="50000"/></a:srgbClr></a:solidFill></c:spPr>"#,
        );
        let picture = svg(&format!(r#"<c:barChart><c:barDir val="col"/>{series}</c:barChart>"#));
        assert!(picture.matches(r##"fill="#BCBCBC""##).count() >= 2);
    }

    #[test]
    fn stacked_column_legend_follows_the_stack_from_top_to_bottom() {
        let top = SERIES.replace("Revenue", "Orders").replace(
            r#"<c:idx val="0"/><c:order val="0"/>"#,
            r#"<c:idx val="1"/><c:order val="1"/>"#,
        );
        for grouping in ["clustered", "stacked", "percentStacked"] {
            let plot = format!(
                r#"<c:barChart><c:barDir val="col"/><c:grouping val="{grouping}"/>
                {SERIES}{top}</c:barChart>"#
            );
            let side = svg_with_legend(&plot, r#"<c:legendPos val="r"/>"#);
            let bottom = svg(&plot);
            assert_eq!(
                side.find(">Orders</text>").unwrap() < side.find(">Revenue</text>").unwrap(),
                grouping != "clustered"
            );
            assert!(bottom.find(">Revenue</text>").unwrap() < bottom.find(">Orders</text>").unwrap());
        }
    }

    #[test]
    fn combined_chart_uses_both_axids_and_labels() {
        let bar = format!(
            r#"<c:barChart><c:barDir val="col"/>{SERIES}<c:axId val="1"/><c:axId val="2"/></c:barChart>"#
        );
        let line = format!(
            r#"<c:lineChart>{}<c:axId val="3"/><c:axId val="4"/></c:lineChart>"#,
            SERIES
                .replace("Revenue", "Orders")
                .replace("<c:idx val=\"0\"/>", "<c:idx val=\"1\"/>")
        );
        let y = axis(2, "l", "Revenue scale", "");
        let secondary = axis(
            4,
            "r",
            "Orders scale",
            r#"<c:min val="0"/><c:max val="1000"/>"#,
        );
        let chart = svg(&format!("{bar}{line}{y}{secondary}"));
        assert!(chart.contains("Revenue scale") && chart.contains("Orders scale"));
        assert!(
            chart.contains("<rect")
                && chart.contains("<polyline")
                && chart.contains(">1000</text>")
        );
    }

    #[test]
    fn category_axis_title_keeps_its_label() {
        let text = r#"<c:catAx><c:axId val="10"/><c:scaling/><c:axPos val="b"/><c:title>
            <c:tx><c:rich><a:p><a:r><a:t>Quarters</a:t></a:r></a:p></c:rich></c:tx></c:title></c:catAx>"#;
        let chart = svg(&format!(
            r#"<c:lineChart>{SERIES}<c:axId val="10"/><c:axId val="20"/></c:lineChart>{text}"#
        ));
        assert!(chart.contains(">Quarters</text>"));
    }

    #[test]
    fn grid_lines_use_drawingml_stroke_and_minor_units() {
        let chart = svg(&format!(
            r#"<c:barChart><c:barDir val="col"/>{SERIES}<c:axId val="1"/><c:axId val="2"/></c:barChart>
            <c:valAx><c:axId val="2"/><c:axPos val="l"/>
            <c:scaling><c:min val="0"/><c:max val="20"/></c:scaling>
            <c:majorGridlines><c:spPr><a:ln w="9525"><a:solidFill><a:schemeClr val="tx1">
            <a:lumMod val="15000"/><a:lumOff val="85000"/></a:schemeClr></a:solidFill></a:ln></c:spPr></c:majorGridlines>
            <c:minorGridlines/><c:spPr><a:ln><a:noFill/></a:ln></c:spPr>
            <c:majorUnit val="10"/><c:minorUnit val="2.5"/></c:valAx>"#
        ));
        let doc = roxmltree::Document::parse(&chart).unwrap();
        let lines: Vec<_> = doc
            .descendants()
            .filter(|n| n.has_tag_name("line"))
            .collect();
        let count = |color| {
            lines
                .iter()
                .filter(|n| n.attribute("stroke") == Some(color))
                .count()
        };
        assert_eq!(count("#D9D9D9"), 3);
        assert_eq!(count("#B7B7B7"), 6);
        assert_eq!(lines.len(), 9);
        assert!(
            lines
                .iter()
                .all(|n| n.attribute("stroke-width") == Some("0.75000")
                    && n.attribute("y1") == n.attribute("y2"))
        );
        let levels: std::collections::HashSet<_> =
            lines.iter().map(|n| n.attribute("y1").unwrap()).collect();
        assert_eq!(levels.len(), 9);
    }

    #[test]
    fn point_color_is_applied_to_the_selected_bar() {
        let chart = svg(&format!(
            r#"<c:barChart><c:barDir val="col"/>{SERIES}</c:barChart>"#
        ));
        assert_eq!(chart.matches("fill=\"#D14F68\"").count(), 1);
    }

    #[test]
    fn log_scale_maps_decades_to_equal_distances_and_reverses() {
        let src = format!(
            r#"<c:valAx xmlns:c="{C_NS}"><c:scaling><c:logBase val="10"/>
            <c:min val="1"/><c:max val="100"/><c:orientation val="maxMin"/></c:scaling></c:valAx>"#
        );
        let doc = roxmltree::Document::parse(&src).unwrap();
        let s = Scale::new(Some(doc.root_element()), [-4.0, 1.0, 10.0, 100.0]);
        assert_eq!(s.fraction(-1.0), None);
        assert_eq!(s.fraction(1.0), Some(1.0));
        assert!((s.fraction(10.0).unwrap() - 0.5).abs() < 1e-8);
        assert!(s.fraction(100.0).unwrap().abs() < 1e-8);
    }

    #[test]
    fn category_wrapping_uses_measured_width_and_keeps_explicit_breaks() {
        let measure = |text: &str| text.len() as f64;
        assert_eq!(
            category_label_lines("aa bbb\n\nccc ddddd e", 6.0, &measure),
            ["aa bbb", "", "ccc", "ddddd", "e"]
        );
    }

    #[test]
    fn horizontal_category_offset_scales_the_default_gap() {
        let xml = format!(
            r#"<c:catAx xmlns:c="{C_NS}"><c:lblOffset val="150"/></c:catAx>"#
        );
        let doc = roxmltree::Document::parse(&xml).unwrap();
        assert_eq!(horizontal_category_label_gap(Some(doc.root_element())), 6.0);
        assert_eq!(horizontal_category_label_gap(None), 4.0);
    }

    #[test]
    fn horizontal_value_axis_coarsens_only_automatic_major_units() {
        let mut automatic = Scale::new(None, [13.0, 45.0]);
        assert_eq!(automatic.step, 5.0);
        automatic.coarsen_for_width(290.0);
        assert_eq!(
            (automatic.lo, automatic.hi, automatic.step),
            (0.0, 50.0, 10.0),
        );

        let xml = format!(r#"<c:valAx xmlns:c="{C_NS}"><c:majorUnit val="5"/></c:valAx>"#);
        let doc = roxmltree::Document::parse(&xml).unwrap();
        let mut explicit = Scale::new(Some(doc.root_element()), [13.0, 45.0]);
        explicit.coarsen_for_width(290.0);
        assert_eq!(explicit.step, 5.0);
    }

    #[test]
    fn linear_trend_uses_data_instead_of_point_order() {
        let points = trend_points(Trend::Linear, &[(5.0, 10.0), (2.0, 4.0), (6.0, 12.0)]);
        assert!((points[0].1 - 4.0).abs() < 1e-8);
        assert!((points[1].1 - 12.0).abs() < 1e-8);
    }

    #[test]
    fn exponential_trend_fits_in_log_space() {
        let points = trend_points(Trend::Exponential, &[(0.0, 2.0), (1.0, 4.0), (2.0, 8.0)]);
        assert!((points[12].1 - 4.0).abs() < 1e-8);
    }

    #[test]
    fn moving_average_trend_uses_the_requested_period() {
        assert_eq!(
            trend_points(
                Trend::MovingAverage(2),
                &[(0.0, 2.0), (1.0, 4.0), (2.0, 8.0)]
            ),
            [(1.0, 3.0), (2.0, 6.0)]
        );
    }

    #[test]
    fn trendline_xml_enables_a_dashed_svg_path() {
        let series = SERIES.replace(
            "<c:cat>",
            r#"<c:trendline><c:trendlineType val="linear"/></c:trendline><c:cat>"#,
        );
        assert!(
            svg(&format!("<c:lineChart>{series}</c:lineChart>"))
                .contains("stroke-dasharray=\"4 2\"")
        );
    }

    #[test]
    fn bubble_areas_reflect_values() {
        let series = format!(
            r#"<c:ser><c:idx val="0"/><c:order val="0"/><c:xVal><c:numLit>
          <c:pt idx="0"><c:v>2</c:v></c:pt><c:pt idx="1"><c:v>4</c:v></c:pt></c:numLit></c:xVal>
          <c:yVal><c:numLit><c:pt idx="0"><c:v>5</c:v></c:pt><c:pt idx="1"><c:v>8</c:v></c:pt></c:numLit></c:yVal>
          <c:bubbleSize><c:numLit><c:pt idx="0"><c:v>4</c:v></c:pt><c:pt idx="1"><c:v>16</c:v></c:pt></c:numLit></c:bubbleSize></c:ser>"#
        );
        let chart = svg(&format!("<c:bubbleChart>{series}</c:bubbleChart>"));
        let doc = roxmltree::Document::parse(&chart).unwrap();
        let r: Vec<f64> = doc
            .descendants()
            .filter(|n| n.has_tag_name("circle"))
            .map(|n| n.attribute("r").unwrap().parse().unwrap())
            .collect();
        assert_eq!(r.len(), 2);
        assert!((r[1] / r[0] - 2.0).abs() < 0.01);
    }

    #[test]
    fn filled_radar_has_grid_and_data_polygons() {
        let chart = svg(&format!(
            r#"<c:radarChart><c:radarStyle val="filled"/>{SERIES}</c:radarChart>"#
        ));
        assert!(chart.matches("<polygon").count() > 2 && chart.contains(">Three</text>"));
    }

    #[test]
    fn split_pie_uses_custom_point_and_draws_connectors() {
        let chart = svg(&format!(
            r#"<c:ofPieChart><c:ofPieType val="pie"/>{SERIES}<c:splitType val="cust"/>
            <c:custSplit><c:secondPiePt val="1"/></c:custSplit></c:ofPieChart>"#
        ));
        assert_eq!(chart.matches("<line").count(), 2);
        assert!(chart.contains("<circle") && chart.contains("fill=\"#D14F68\""));
    }
    #[test]
    fn crowded_categories_can_wrap_or_rotate() {
        let theme = crate::styles::parse_theme(&HashMap::new());
        let style = TextStyle::read(None, &theme, AXIS_FONT, false);
        let wrapped = category_layout(&["Northern operations".into()], 57.0, 60.0, &style, None, None);
        assert!(wrapped.wrap);
        assert_eq!(wrapped.rotation, 0);
        assert_eq!(
            category_layout(&["Operations".into()], 50.0, 90.0, &style, None, None).rotation,
            -45
        );
        assert_eq!(
            category_layout(&["Operations".into()], 10.0, 90.0, &style, None, None).rotation,
            -90
        );
        assert_eq!(
            category_layout(&["Operations".into()], 50.0, 90.0, &style, None, Some(-45)).rotation,
            -45
        );
    }

    #[test]
    fn each_legend_position_reserves_its_own_plot_space() {
        let original = Rect {
            x: 5.0,
            y: 28.0,
            w: 260.0,
            h: 130.0,
        };
        let theme = crate::styles::parse_theme(&HashMap::new());
        let mut items = [LegendItem {
            name: "Measurements",
            color: "#123456",
            line: None,
            marker: false,
        }];
        for pos in ["t", "b", "l", "r"] {
            let xml = format!(
                "<c:chart xmlns:c='{C_NS}'><c:legend><c:legendPos val='{pos}'/></c:legend></c:chart>"
            );
            let doc = roxmltree::Document::parse(&xml).unwrap();
            let mut view = String::new();
            let plot = draw_legend(
                &mut view,
                doc.root_element(),
                original,
                original,
                &mut items,
                &theme,
                None,
                false,
                false,
            );
            assert!(view.contains(">Measurements</text>"), "{view}");
            assert!(match pos {
                "t" => plot.y > original.y && plot.bottom() == original.bottom(),
                "b" => plot.bottom() < original.bottom() && plot.y == original.y,
                "l" => plot.x > original.x && plot.right() == original.right(),
                _ => plot.right() < original.right() && plot.x == original.x,
            });
        }
    }

    #[test]
    fn chart_background_gradient_border_and_title_all_caps_render() {
        let xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}">
            <c:spPr><a:gradFill><a:gsLst>
              <a:gs pos="0"><a:srgbClr val="FFFFFF"/></a:gs>
              <a:gs pos="100000"><a:srgbClr val="D9E2F3"/></a:gs>
            </a:gsLst></a:gradFill><a:ln w="9525"><a:solidFill><a:srgbClr val="D9D9D9"/></a:solidFill></a:ln></c:spPr>
            <c:chart><c:title><c:tx><c:rich><a:bodyPr/><a:p><a:pPr><a:defRPr sz="1600" cap="all"/></a:pPr>
            <a:r><a:t>hello chart</a:t></a:r></a:p></c:rich></c:tx></c:title>
            <c:plotArea><c:pie3DChart>{SERIES}<c:dLbls><c:showPercent val="1"/></c:dLbls></c:pie3DChart></c:plotArea>
            </c:chart></c:chartSpace>"#
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let svg = crate::charts::render_chart_svg(xml.as_bytes(), &theme, 360.0, 220.0).unwrap();
        assert!(svg.contains("linearGradient id=\"chartBg\""), "{svg}");
        assert!(svg.contains(">HELLO CHART</text>"), "{svg}");
        assert!(svg.contains("stroke=\"#D9D9D9\""), "{svg}");
    }

    #[test]
    fn line_series_stroke_and_of_pie_bar_labels_render() {
        let line_ser = SERIES.replace(
            "<c:ser>",
            r#"<c:ser><c:spPr><a:ln w="38100" cap="rnd"><a:solidFill><a:srgbClr val="112233"/></a:solidFill><a:prstDash val="dash"/></a:ln></c:spPr>"#,
        );
        let line_svg = svg(&format!(r#"<c:lineChart>{line_ser}</c:lineChart>"#));
        assert!(line_svg.contains("stroke-width=\"3.00000\"") && line_svg.contains("stroke-dasharray="), "{line_svg}");

        let of_pie = svg(&format!(
            r#"<c:ofPieChart><c:ofPieType val="bar"/>{SERIES}<c:dLbls><c:showPercent val="1"/></c:dLbls>
               <c:splitType val="pos"/><c:splitPos val="1"/></c:ofPieChart>"#
        ));
        assert!(of_pie.contains("59%"), "second bar slice label must render: {of_pie}");
    }

    #[test]
    fn pie3d_and_the_split_bar_keep_point_paint() {
        let series = SERIES.replace(
            r#"<c:dPt><c:idx val="1"/><c:spPr><a:solidFill><a:srgbClr val="D14F68"/></a:solidFill></c:spPr></c:dPt>"#,
            r#"<c:dPt><c:idx val="1"/><c:spPr>
                <a:solidFill><a:srgbClr val="234567"><a:alpha val="66000"/></a:srgbClr></a:solidFill>
                <a:ln><a:noFill/></a:ln>
              </c:spPr></c:dPt>"#,
        );
        let pie = svg(&format!("<c:pie3DChart>{series}</c:pie3DChart>"));
        let fill = r##"fill="#234567" fill-opacity="0.6600""##;
        assert!(pie.contains(&format!("{fill}/>")), "{pie}");

        let split = svg(&format!(
            r#"<c:ofPieChart><c:ofPieType val="bar"/>{series}
               <c:splitType val="cust"/><c:custSplit><c:secondPiePt val="1"/></c:custSplit>
               </c:ofPieChart>"#
        ));
        assert!(
            split.split("<rect ").skip(1).any(|rect| rect.split("/>").next().unwrap().contains(fill)),
            "{split}"
        );
    }

    #[test]
    fn outside_labels_are_drawn_after_the_plot_clip() {
        let bars = r#"<c:barChart><c:barDir val="col"/><c:ser>
            <c:val><c:numLit><c:pt idx="0"><c:v>5200</c:v></c:pt></c:numLit></c:val>
            </c:ser><c:dLbls><c:dLblPos val="outEnd"/><c:showVal/><c:numFmt formatCode="$#,##0"/></c:dLbls>
            </c:barChart>"#;
        let svg = svg(bars);
        assert!(svg.rfind("</g>").unwrap() < svg.find(">$5,200</text>").unwrap());
    }

    #[test]
    fn diagonal_category_labels_outline_to_paths_when_aabbs_overlap() {
        let mut cats = String::new();
        let mut vals = String::new();
        for i in 0..14 {
            let _ = write!(cats, r#"<c:pt idx="{i}"><c:v>{}-{}</c:v></c:pt>"#, 1980 + i * 3, 1982 + i * 3);
            let _ = write!(vals, r#"<c:pt idx="{i}"><c:v>{}</c:v></c:pt>"#, 10 + i * 2);
        }
        let xml = format!(
            r#"<c:barChart><c:barDir val="col"/><c:ser><c:idx val="0"/><c:order val="0"/>
            <c:cat><c:strLit>{cats}</c:strLit></c:cat>
            <c:val><c:numLit>{vals}</c:numLit></c:val></c:ser>
            <c:axId val="1"/><c:axId val="2"/></c:barChart>
            <c:catAx><c:axId val="1"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:axPos val="b"/>
            <c:txPr><a:bodyPr rot="-2700000"/><a:lstStyle/><a:p><a:pPr><a:defRPr sz="900"/></a:pPr></a:p></c:txPr></c:catAx>
            <c:valAx><c:axId val="2"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:axPos val="l"/></c:valAx>"#
        );
        let out = svg(&xml);
        assert!(
            out.contains("rotate(-45)") && out.contains("<path d=\"M"),
            "crowded -45° category ticks should outline to vector paths: {out}"
        );
        assert!(
            !out.contains(">1980-1982</text>"),
            "outlined diagonal tick should not also emit overlapping <text>"
        );
    }

    #[test]
    fn horizontal_bar_orders_categories_bottom_up_and_applies_excel_nonzero_min() {
        let xml = format!(
            r#"<c:barChart><c:barDir val="bar"/><c:grouping val="clustered"/>
            <c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:v>First</c:v></c:tx>
            <c:cat><c:strLit><c:pt idx="0"><c:v>BottomCat</c:v></c:pt><c:pt idx="1"><c:v>MidCat</c:v></c:pt><c:pt idx="2"><c:v>TopCat</c:v></c:pt></c:strLit></c:cat>
            <c:val><c:numLit><c:pt idx="0"><c:v>72</c:v></c:pt><c:pt idx="1"><c:v>66</c:v></c:pt><c:pt idx="2"><c:v>70</c:v></c:pt></c:numLit></c:val></c:ser>
            <c:axId val="1"/><c:axId val="2"/></c:barChart>
            <c:catAx><c:axId val="1"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:axPos val="l"/></c:catAx>
            <c:valAx><c:axId val="2"/><c:scaling><c:orientation val="minMax"/></c:scaling><c:axPos val="b"/></c:valAx>"#
        );
        let out = svg(&xml);
        let doc = roxmltree::Document::parse(&out).unwrap();
        let text_y = |needle: &str| -> f64 {
            doc.descendants()
                .find(|n| n.has_tag_name("text") && n.text() == Some(needle))
                .and_then(|n| n.attribute("y"))
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap()
        };
        assert!(
            text_y("TopCat") < text_y("BottomCat"),
            "horizontal bar minMax must place cat 0 at bottom and last cat at top"
        );
        assert!(
            out.contains(">62</text>") && out.contains(">74</text>") && !out.contains(">0</text>"),
            "Excel KB 214075 auto-min should scale [66,70,72] to 62..74: {out}"
        );
    }

    #[test]
    fn deleted_legend_entry_and_crowded_vertical_axis_ticks_are_skipped() {
        let xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart><c:plotArea>
            <c:barChart><c:barDir val="col"/><c:grouping val="stacked"/>
            <c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:v>HiddenSer</c:v></c:tx>
            <c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt></c:strLit></c:cat>
            <c:val><c:numLit><c:pt idx="0"><c:v>0</c:v></c:pt></c:numLit></c:val></c:ser>
            <c:ser><c:idx val="1"/><c:order val="1"/><c:tx><c:v>VisibleSer</c:v></c:tx>
            <c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt></c:strLit></c:cat>
            <c:val><c:numLit><c:pt idx="0"><c:v>130</c:v></c:pt></c:numLit></c:val></c:ser>
            <c:axId val="1"/><c:axId val="2"/></c:barChart>
            <c:catAx><c:axId val="1"/><c:scaling/><c:axPos val="b"/></c:catAx>
            <c:valAx><c:axId val="2"/><c:scaling><c:min val="0"/><c:max val="140"/></c:scaling><c:majorUnit val="20"/><c:axPos val="l"/></c:valAx>
            </c:plotArea>
            <c:legend><c:legendPos val="b"/><c:legendEntry><c:idx val="0"/><c:delete val="1"/></c:legendEntry></c:legend>
            </c:chart></c:chartSpace>"#
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let out = crate::charts::render_chart_svg(xml.as_bytes(), &theme, 200.0, 95.0).unwrap();
        assert!(!out.contains("HiddenSer"), "deleted legendEntry must be omitted: {out}");
        assert!(out.contains("VisibleSer"), "non-deleted legendEntry must remain: {out}");
        // При plot.h ~ 45pt и 8 тиках по 10pt шаг 6.4pt < 11.5pt => часть тиков должна быть прорежена.
        let tick_count = ["0", "20", "40", "60", "80", "100", "120", "140"]
            .iter()
            .filter(|t| out.contains(&format!(">{t}</text>")))
            .count();
        assert!(tick_count < 8 && tick_count >= 3, "expected thinned vertical ticks, got {tick_count}: {out}");
    }

    #[test]
    fn manual_label_offset_centered_multiline_title_and_pattern_fill_render() {
        let xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart>
            <c:title><c:tx><c:rich><a:bodyPr anchor="ctr" anchorCtr="1"/><a:lstStyle/>
            <a:p><a:r><a:t>Long First Line Of Chart Title</a:t></a:r></a:p>
            <a:p><a:r><a:t>2026</a:t></a:r></a:p></c:rich></c:tx>
            <c:layout><c:manualLayout><c:xMode val="edge"/><c:yMode val="edge"/><c:x val="0.15"/><c:y val="0.02"/></c:manualLayout></c:layout>
            </c:title>
            <c:plotArea>
            <c:barChart><c:barDir val="col"/>
            <c:ser><c:idx val="0"/><c:order val="0"/>
            <c:dLbls><c:dLbl><c:idx val="0"/><c:layout><c:manualLayout><c:x val="0"/><c:y val="-0.10"/></c:manualLayout></c:layout><c:showVal val="1"/></c:dLbl></c:dLbls>
            <c:cat><c:strLit><c:pt idx="0"><c:v>2026</c:v></c:pt></c:strLit></c:cat>
            <c:val><c:numLit><c:pt idx="0"><c:v>10</c:v></c:pt></c:numLit></c:val></c:ser>
            <c:dLbls><c:dLblPos val="ctr"/><c:showVal val="1"/></c:dLbls>
            </c:barChart>
            <c:spPr><a:pattFill prst="pct50"><a:fgClr><a:srgbClr val="808080"/></a:fgClr><a:bgClr><a:srgbClr val="FFFFFF"/></a:bgClr></a:pattFill></c:spPr>
            </c:plotArea></c:chart></c:chartSpace>"#
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let out = crate::charts::render_chart_svg(xml.as_bytes(), &theme, 360.0, 220.0).unwrap();
        assert!(
            out.contains("<pattern id=\"plotBg\" patternUnits=\"userSpaceOnUse\"")
                && out.contains("fill=\"url(#plotBg)\""),
            "plotArea pattFill must emit SVG pattern: {out}"
        );
        assert!(
            out.contains("text-anchor=\"middle\"") && out.contains(">2026</text>"),
            "centered multiline manualLayout title must align middle: {out}"
        );
    }

    #[test]
    fn dense_categories_rotate_vertical_without_dropping_labels() {
        let mut pts = String::new();
        let mut vals = String::new();
        for i in 0..19 {
            pts.push_str(&format!(r#"<c:pt idx="{i}"><c:v>CAT{i:02}</c:v></c:pt>"#));
            vals.push_str(&format!(r#"<c:pt idx="{i}"><c:v>{}</c:v></c:pt>"#, i + 1));
        }
        let xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart><c:plotArea>
            <c:barChart><c:barDir val="col"/><c:grouping val="clustered"/>
            <c:ser><c:idx val="0"/><c:order val="0"/>
            <c:cat><c:strLit>{pts}</c:strLit></c:cat>
            <c:val><c:numLit>{vals}</c:numLit></c:val></c:ser>
            <c:axId val="1"/><c:axId val="2"/></c:barChart>
            <c:catAx><c:axId val="1"/><c:scaling/><c:axPos val="b"/></c:catAx>
            <c:valAx><c:axId val="2"/><c:scaling/><c:axPos val="l"/></c:valAx>
            </c:plotArea></c:chart></c:chartSpace>"#
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let out = crate::charts::render_chart_svg(xml.as_bytes(), &theme, 310.0, 210.0).unwrap();
        assert!(out.contains("rotate(-90 "), "expected -90 rotation: {out}");
        for i in 0..19 {
            assert!(
                out.contains(&format!(">CAT{i:02}</text>")),
                "expected all 19 labels without skipping CAT{i:02}"
            );
        }
    }

    #[test]
    fn pie_best_fit_factor_manual_layout_anchors_from_outer_edge() {
        let xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart><c:plotArea>
            <c:pieChart><c:varyColors val="1"/>
            <c:ser><c:idx val="0"/><c:order val="0"/>
              <c:dLbls>
                <c:dLbl><c:idx val="0"/><c:layout><c:manualLayout><c:x val="0.18"/><c:y val="0.0"/></c:manualLayout></c:layout>
                  <c:dLblPos val="bestFit"/><c:showCatName val="1"/><c:showPercent val="1"/></c:dLbl>
                <c:dLblPos val="bestFit"/><c:showCatName val="1"/><c:showPercent val="1"/>
              </c:dLbls>
              <c:cat><c:strLit><c:pt idx="0"><c:v>Left</c:v></c:pt><c:pt idx="1"><c:v>Right</c:v></c:pt></c:strLit></c:cat>
              <c:val><c:numLit><c:pt idx="0"><c:v>50</c:v></c:pt><c:pt idx="1"><c:v>50</c:v></c:pt></c:numLit></c:val>
            </c:ser>
            <c:firstSliceAng val="180"/>
            </c:pieChart></c:plotArea></c:chart></c:chartSpace>"#
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let out = crate::charts::render_chart_svg(xml.as_bytes(), &theme, 240.0, 200.0).unwrap();
        // Left slice (180..360 deg, center on left) shifted +0.18*240 (+43.2pt) from 1.14*R stays
        // clearly on the left side of the pie center (x=120), instead of crossing into center.
        let marker = ">Left</text>";
        let idx = out.find(marker).expect("Left label must render");
        let tag_start = out[..idx].rfind("<text ").unwrap();
        let x_pos = out[tag_start..idx]
            .split("x=\"")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap();
        assert!(x_pos < 105.0, "bestFit manualLayout pie label must stay inside left slice, got x={x_pos}: {out}");
    }

    #[test]
    fn dashed_line_legend_swatch_scales_dash_to_fit_swatch() {
        let make = |w_emu: &str, prst: &str| {
            let xml = format!(
                r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart><c:plotArea>
                <c:lineChart><c:grouping val="standard"/>
                <c:ser><c:idx val="0"/><c:order val="0"/><c:tx><c:v>Dashed</c:v></c:tx>
                <c:spPr><a:ln w="{w_emu}"><a:solidFill><a:srgbClr val="112233"/></a:solidFill><a:prstDash val="{prst}"/></a:ln></c:spPr>
                <c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt></c:strLit></c:cat>
                <c:val><c:numLit><c:pt idx="0"><c:v>1</c:v></c:pt><c:pt idx="1"><c:v>2</c:v></c:pt></c:numLit></c:val></c:ser>
                <c:axId val="1"/><c:axId val="2"/></c:lineChart>
                <c:catAx><c:axId val="1"/><c:scaling/><c:axPos val="b"/></c:catAx>
                <c:valAx><c:axId val="2"/><c:scaling/><c:axPos val="l"/></c:valAx>
                </c:plotArea><c:legend><c:legendPos val="b"/></c:legend></c:chart></c:chartSpace>"#
            );
            let theme = crate::styles::parse_theme(&HashMap::new());
            crate::charts::render_chart_svg(xml.as_bytes(), &theme, 320.0, 200.0).unwrap()
        };
        // Short dash cycle (15.75pt) fits inside the 25.2pt dashed legend swatch unscaled.
        let out_short = make("28575", "dash");
        assert!(
            out_short.contains("stroke-dasharray=\"9.00000 6.75000\""),
            "25.2pt dashed legend swatch keeps patterns whose cycle fits: {out_short}"
        );
        // Very long cycle (lgDashDot at 3pt = 45pt) must be proportionally compressed to fit.
        let out_long = make("38100", "lgDashDot");
        assert!(
            out_long.contains("stroke-dasharray=\"12.09600 4.53600 1.51200 4.53600\""),
            "dashed legend swatch should scale long dash pattern so dashes are visible: {out_long}"
        );
    }

    #[test]
    fn doughnut_factor_manual_labels_stay_centered_in_ring_and_legend_keeps_all_items() {
        let xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart><c:plotArea>
            <c:layout><c:manualLayout><c:layoutTarget val="inner"/><c:xMode val="edge"/><c:yMode val="edge"/>
              <c:x val="0.12"/><c:y val="0.30"/><c:w val="0.72"/><c:h val="0.55"/></c:manualLayout></c:layout>
            <c:doughnutChart><c:varyColors val="1"/><c:holeSize val="50"/>
            <c:ser><c:idx val="0"/><c:order val="0"/>
              <c:dLbls>
                <c:dLbl><c:idx val="0"/><c:layout><c:manualLayout><c:x val="0.01"/><c:y val="-0.005"/></c:manualLayout></c:layout>
                  <c:showCatName val="1"/><c:showPercent val="1"/></c:dLbl>
                <c:showCatName val="1"/><c:showPercent val="1"/>
              </c:dLbls>
              <c:cat><c:strLit>
                <c:pt idx="0"><c:v>Alpha</c:v></c:pt><c:pt idx="1"><c:v>Beta</c:v></c:pt>
                <c:pt idx="2"><c:v>Gamma</c:v></c:pt><c:pt idx="3"><c:v>Delta</c:v></c:pt>
                <c:pt idx="4"><c:v>Epsilon</c:v></c:pt><c:pt idx="5"><c:v>Zeta</c:v></c:pt>
              </c:strLit></c:cat>
              <c:val><c:numLit>
                <c:pt idx="0"><c:v>30</c:v></c:pt><c:pt idx="1"><c:v>20</c:v></c:pt>
                <c:pt idx="2"><c:v>15</c:v></c:pt><c:pt idx="3"><c:v>15</c:v></c:pt>
                <c:pt idx="4"><c:v>10</c:v></c:pt><c:pt idx="5"><c:v>10</c:v></c:pt>
              </c:numLit></c:val>
            </c:ser></c:doughnutChart></c:plotArea>
            <c:legend><c:legendPos val="r"/>
              <c:layout><c:manualLayout><c:xMode val="edge"/><c:yMode val="edge"/>
                <c:x val="0.80"/><c:y val="0.60"/><c:w val="0.18"/><c:h val="0.33"/></c:manualLayout></c:layout>
              <c:txPr><a:bodyPr/><a:lstStyle/><a:p><a:pPr><a:defRPr sz="900"/></a:pPr></a:p></c:txPr>
            </c:legend></c:chart></c:chartSpace>"#
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let out = crate::charts::render_chart_svg(xml.as_bytes(), &theme, 340.0, 250.0).unwrap();
        // All 6 legend items must remain visible inside the compact manual_box.
        assert!(out.contains(">Zeta</text>"), "last legend item must not be clipped: {out}");
        // Alpha label must sit inside the doughnut ring band (y around plot center ~144, not pushed out).
        let idx = out.find(">Alpha</text>").unwrap();
        let tag = &out[out[..idx].rfind("<text ").unwrap()..idx];
        let y_pos: f64 = tag.split("y=\"").nth(1).unwrap().split('"').next().unwrap().parse().unwrap();
        assert!(
            (85.0..185.0).contains(&y_pos),
            "doughnut label must remain inside ring band, got y={y_pos}: {out}"
        );
    }

    #[test]
    fn of_pie_bar_uses_ser_lines_and_backwall_renders_for_bar3d() {
        let of_pie = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart><c:plotArea>
            <c:layout><c:manualLayout><c:layoutTarget val="inner"/><c:xMode val="edge"/><c:yMode val="edge"/>
              <c:x val="0.04"/><c:y val="0.20"/><c:w val="0.80"/><c:h val="0.78"/></c:manualLayout></c:layout>
            <c:ofPieChart><c:ofPieType val="bar"/><c:varyColors val="1"/>
            <c:ser><c:idx val="0"/><c:order val="0"/>
              <c:cat><c:strLit><c:pt idx="0"><c:v>Part A</c:v></c:pt><c:pt idx="1"><c:v>Part B</c:v></c:pt></c:strLit></c:cat>
              <c:val><c:numLit><c:pt idx="0"><c:v>38</c:v></c:pt><c:pt idx="1"><c:v>62</c:v></c:pt></c:numLit></c:val>
            </c:ser>
            <c:gapWidth val="100"/><c:secondPieSize val="75"/>
            <c:serLines><c:spPr><a:ln w="9525"><a:solidFill><a:srgbClr val="556677"/></a:solidFill></a:ln></c:spPr></c:serLines>
            </c:ofPieChart></c:plotArea></c:chart></c:chartSpace>"#
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let out = crate::charts::render_chart_svg(of_pie.as_bytes(), &theme, 450.0, 220.0).unwrap();
        assert!(out.contains("stroke=\"#556677\""), "ofPieChart serLines stroke must be honored: {out}");

        let bar3d = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart>
            <c:backWall><c:spPr><a:solidFill><a:srgbClr val="C0C0C0"/></a:solidFill></c:spPr></c:backWall>
            <c:plotArea><c:bar3DChart><c:barDir val="col"/><c:grouping val="clustered"/>
            <c:ser><c:idx val="0"/><c:order val="0"/>
              <c:spPr><a:solidFill><a:srgbClr val="9999FF"/></a:solidFill>
                <a:ln w="9525"><a:solidFill><a:srgbClr val="111111"/></a:solidFill></a:ln></c:spPr>
              <c:cat><c:strLit><c:pt idx="0"><c:v>1</c:v></c:pt></c:strLit></c:cat>
              <c:val><c:numLit><c:pt idx="0"><c:v>40</c:v></c:pt></c:numLit></c:val>
            </c:ser><c:axId val="1"/><c:axId val="2"/></c:bar3DChart>
            <c:catAx><c:axId val="1"/><c:scaling/><c:axPos val="b"/></c:catAx>
            <c:valAx><c:axId val="2"/><c:scaling/><c:axPos val="l"/></c:valAx>
            </c:plotArea></c:chart></c:chartSpace>"#
        );
        let out3d = crate::charts::render_chart_svg(bar3d.as_bytes(), &theme, 320.0, 200.0).unwrap();
        assert!(out3d.contains("fill=\"#C0C0C0\""), "3D backWall fill must render: {out3d}");
        assert!(out3d.contains("stroke=\"#111111\""), "bar series explicit border stroke must render: {out3d}");
    }

    #[test]
    fn radial_circle_gradient_uses_user_space_and_centers_out_of_bounds_focus() {
        let xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart><c:plotArea>
            <c:pieChart><c:varyColors val="1"/><c:ser><c:idx val="0"/><c:order val="0"/>
              <c:dPt><c:idx val="0"/><c:spPr><a:solidFill><a:srgbClr val="4472C4"/></a:solidFill></c:spPr></c:dPt>
              <c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt></c:strLit></c:cat>
              <c:val><c:numLit><c:pt idx="0"><c:v>40</c:v></c:pt><c:pt idx="1"><c:v>60</c:v></c:pt></c:numLit></c:val>
            </c:ser></c:pieChart></c:plotArea></c:chart>
            <c:spPr><a:gradFill><a:gsLst>
              <a:gs pos="0"><a:srgbClr val="FFFFFF"/></a:gs>
              <a:gs pos="39000"><a:srgbClr val="FFFFFF"/></a:gs>
              <a:gs pos="100000"><a:srgbClr val="BFBFBF"/></a:gs>
            </a:gsLst><a:path path="circle"><a:fillToRect l="50000" t="-80000" r="50000" b="180000"/></a:path></a:gradFill></c:spPr>
            </c:chartSpace>"#
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let out = crate::charts::render_chart_svg(xml.as_bytes(), &theme, 449.4, 218.4).unwrap();
        assert!(
            out.contains(r#"gradientUnits="userSpaceOnUse" cx="224.700" cy="109.200" r="249.829""#),
            "circle radial gradient must stay circular in userSpaceOnUse: {out}"
        );
    }

    #[test]
    fn doughnut_auto_series_title_renders_above_hollow_ring() {
        let xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart>
            <c:title><c:layout><c:manualLayout><c:xMode val="edge"/><c:yMode val="edge"/>
              <c:x val="0.40"/><c:y val="0.46"/></c:manualLayout></c:layout><c:overlay val="0"/></c:title>
            <c:autoTitleDeleted val="0"/>
            <c:plotArea><c:doughnutChart><c:holeSize val="60"/>
              <c:ser><c:idx val="0"/><c:order val="0"/>
                <c:tx><c:strRef><c:strCache><c:ptCount val="1"/><c:pt idx="0"><c:v>CORE</c:v></c:pt></c:strCache></c:strRef></c:tx>
                <c:dPt><c:idx val="0"/><c:spPr><a:solidFill><a:srgbClr val="156082"/></a:solidFill></c:spPr></c:dPt>
                <c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt></c:strLit></c:cat>
                <c:val><c:numLit><c:pt idx="0"><c:v>50</c:v></c:pt><c:pt idx="1"><c:v>50</c:v></c:pt></c:numLit></c:val>
              </c:ser>
            </c:doughnutChart></c:plotArea></c:chart></c:chartSpace>"#
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let out = crate::charts::render_chart_svg(xml.as_bytes(), &theme, 200.0, 200.0).unwrap();
        let title_pos = out.find(">CORE</text>").expect("auto series title must render");
        let last_path = out.rfind("<path ").expect("doughnut arcs must render");
        assert!(
            title_pos > last_path,
            "chart title must render above doughnut ring in z-order: {out}"
        );
        assert!(
            !out.contains("<circle "),
            "doughnut center hole must remain hollow rather than painting an opaque white disk: {out}"
        );
    }

    #[test]
    fn stderr_bars_and_short_axis_coarsening_and_multiline_y_axis_title() {
        let xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart><c:plotArea>
            <c:barChart><c:barDir val="col"/><c:grouping val="clustered"/>
              <c:ser><c:idx val="0"/><c:order val="0"/>
                <c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt><c:pt idx="2"><c:v>C</c:v></c:pt><c:pt idx="3"><c:v>D</c:v></c:pt></c:strLit></c:cat>
                <c:val><c:numLit><c:pt idx="0"><c:v>4.3</c:v></c:pt><c:pt idx="1"><c:v>2.5</c:v></c:pt><c:pt idx="2"><c:v>3.5</c:v></c:pt><c:pt idx="3"><c:v>4.5</c:v></c:pt></c:numLit></c:val>
                <c:errBars><c:errDir val="y"/><c:errBarType val="both"/><c:errValType val="stdErr"/>
                  <c:spPr><a:ln w="9525"><a:solidFill><a:srgbClr val="595959"/></a:solidFill></a:ln></c:spPr>
                </c:errBars>
              </c:ser>
              <c:axId val="1"/><c:axId val="2"/>
            </c:barChart>
            <c:catAx><c:axId val="1"/><c:scaling/><c:axPos val="b"/></c:catAx>
            <c:valAx><c:axId val="2"/><c:scaling/><c:axPos val="l"/>
              <c:title><c:tx><c:rich><a:bodyPr/><a:lstStyle/>
                <a:p><a:r><a:rPr sz="900"/><a:t>Percentage growth relative to previous reporting period</a:t></a:r></a:p>
              </c:rich></c:tx></c:title>
            </c:valAx>
            </c:plotArea></c:chart></c:chartSpace>"#
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let out = crate::charts::render_chart_svg(xml.as_bytes(), &theme, 320.0, 105.0).unwrap();
        assert!(
            out.contains(r##"stroke="#595959""##),
            "stdErr error bars must render with explicit stroke color: {out}"
        );
        // On a short 105pt chart, automatic axis should coarsen past step=1 so ticks don't crowd.
        assert!(
            !out.contains(">5</text>"),
            "short vertical axis should coarsen major step so 5 is skipped: {out}"
        );
        // Rotated multi-line left Y-axis title must shift line 0 left so line 1 stays left of tick labels.
        let rotate_tags: Vec<&str> = out.matches(r#"transform="rotate(-90 "#).collect();
        assert!(
            rotate_tags.len() >= 2,
            "long vertical axis title should wrap to 2 rotated lines: {out}"
        );
    }

    #[test]
    fn clustered_bar_negative_overlap_separates_bars_within_cluster() {
        let make = |ov: &str| {
            let xml = format!(
                r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart><c:plotArea>
                <c:barChart><c:barDir val="col"/><c:grouping val="clustered"/><c:gapWidth val="219"/>{ov}
                  <c:ser><c:idx val="0"/><c:order val="0"/>
                    <c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt></c:strLit></c:cat>
                    <c:val><c:numLit><c:pt idx="0"><c:v>50</c:v></c:pt><c:pt idx="1"><c:v>60</c:v></c:pt></c:numLit></c:val>
                  </c:ser>
                  <c:ser><c:idx val="1"/><c:order val="1"/>
                    <c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt></c:strLit></c:cat>
                    <c:val><c:numLit><c:pt idx="0"><c:v>40</c:v></c:pt><c:pt idx="1"><c:v>70</c:v></c:pt></c:numLit></c:val>
                  </c:ser>
                  <c:axId val="1"/><c:axId val="2"/>
                </c:barChart>
                <c:catAx><c:axId val="1"/><c:scaling/><c:axPos val="b"/></c:catAx>
                <c:valAx><c:axId val="2"/><c:scaling/><c:axPos val="l"/></c:valAx>
                </c:plotArea><c:legend><c:legendPos val="b"/></c:legend></c:chart></c:chartSpace>"#
            );
            let theme = crate::styles::parse_theme(&HashMap::new());
            crate::charts::render_chart_svg(xml.as_bytes(), &theme, 360.0, 180.0).unwrap()
        };
        let zero = make("");
        let neg = make(r#"<c:overlap val="-27"/>"#);
        assert_ne!(zero, neg, "negative overlap must alter clustered bar widths/positions");
    }

    #[test]
    fn pie_explosion_shrinks_radius_and_offsets_slices() {
        let make = |exp: &str| {
            let xml = format!(
                r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart><c:plotArea><c:pieChart>
                  <c:ser><c:idx val="0"/><c:order val="0"/>{exp}
                    <c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt></c:strLit></c:cat>
                    <c:val><c:numLit><c:pt idx="0"><c:v>25</c:v></c:pt><c:pt idx="1"><c:v>75</c:v></c:pt></c:numLit></c:val>
                  </c:ser>
                </c:pieChart></c:plotArea><c:legend><c:legendPos val="r"/></c:legend></c:chart></c:chartSpace>"#
            );
            let theme = crate::styles::parse_theme(&HashMap::new());
            crate::charts::render_chart_svg(xml.as_bytes(), &theme, 300.0, 180.0).unwrap()
        };
        let plain = make("");
        let exploded = make(r#"<c:explosion val="10"/>"#);
        assert_ne!(plain, exploded, "pie explosion must offset slice centers and shrink radius");
    }

    #[test]
    fn placeholder_axis_title_without_tx_reserves_margin() {
        let make = |title_xml: &str| {
            let xml = format!(
                r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart><c:plotArea>
                <c:barChart><c:barDir val="col"/><c:grouping val="clustered"/>
                  <c:ser><c:idx val="0"/><c:order val="0"/>
                    <c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt></c:strLit></c:cat>
                    <c:val><c:numLit><c:pt idx="0"><c:v>4</c:v></c:pt><c:pt idx="1"><c:v>6</c:v></c:pt></c:numLit></c:val>
                  </c:ser>
                  <c:axId val="1"/><c:axId val="2"/>
                </c:barChart>
                <c:catAx><c:axId val="1"/><c:scaling/><c:axPos val="b"/></c:catAx>
                <c:valAx><c:axId val="2"/><c:scaling/><c:axPos val="l"/>{title_xml}</c:valAx>
                </c:plotArea><c:legend><c:legendPos val="b"/></c:legend></c:chart></c:chartSpace>"#
            );
            let theme = crate::styles::parse_theme(&HashMap::new());
            crate::charts::render_chart_svg(xml.as_bytes(), &theme, 360.0, 180.0).unwrap()
        };
        let without = make("");
        let with_placeholder = make(
            r#"<c:title><c:overlay val="0"/><c:txPr><a:bodyPr rot="-5400000"/><a:lstStyle/><a:p><a:pPr><a:defRPr sz="1000"/></a:pPr></a:p></c:txPr></c:title>"#,
        );
        let clip_x = |svg: &str| -> f64 {
            let start = svg.find(r#"<clipPath id="plot"><rect x=""#).unwrap() + 29;
            let end = start + svg[start..].find('"').unwrap();
            svg[start..end].parse().unwrap()
        };
        assert!(
            clip_x(&with_placeholder) > clip_x(&without) + 15.0,
            "placeholder axis title without <c:tx> must reserve left margin"
        );
    }

    #[test]
    fn manual_title_without_width_keeps_single_line_when_it_fits_right_edge() {
        let xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart>
            <c:title>
              <c:tx><c:rich><a:bodyPr/><a:lstStyle/>
                <a:p><a:r><a:rPr sz="1600"/><a:t>THE SAMPLE TITLE</a:t></a:r></a:p>
              </c:rich></c:tx>
              <c:layout><c:manualLayout><c:xMode val="edge"/><c:yMode val="edge"/>
                <c:x val="0.28"/><c:y val="0.04"/></c:manualLayout></c:layout>
            </c:title>
            <c:plotArea><c:pieChart><c:ser><c:idx val="0"/><c:order val="0"/>
              <c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt></c:strLit></c:cat>
              <c:val><c:numLit><c:pt idx="0"><c:v>30</c:v></c:pt><c:pt idx="1"><c:v>70</c:v></c:pt></c:numLit></c:val>
            </c:ser></c:pieChart></c:plotArea></c:chart></c:chartSpace>"#
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let out = crate::charts::render_chart_svg(xml.as_bytes(), &theme, 440.0, 220.0).unwrap();
        assert!(
            out.contains(">THE SAMPLE TITLE</text>"),
            "single-line manualLayout title that fits right margin must not artificially wrap: {out}"
        );
    }

    #[test]
    fn mid_cat_tick_skip_major_ticks_and_dashed_legend_swatch() {
        let mut cats = String::new();
        let mut vals = String::new();
        for i in 0..=10 {
            let _ = write!(cats, r#"<c:pt idx="{i}"><c:v>{i}</c:v></c:pt>"#);
            let _ = write!(vals, r#"<c:pt idx="{i}"><c:v>{}</c:v></c:pt>"#, i * 2);
        }
        let xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart><c:plotArea>
            <c:layout><c:manualLayout><c:layoutTarget val="inner"/><c:xMode val="edge"/><c:yMode val="edge"/>
              <c:x val="0.06"/><c:y val="0.05"/><c:w val="0.935"/><c:h val="0.82"/>
            </c:manualLayout></c:layout>
            <c:lineChart><c:grouping val="standard"/>
              <c:ser><c:idx val="0"/><c:order val="0"/>
                <c:tx><c:strRef><c:strCache><c:pt idx="0"><c:v>Data A</c:v></c:pt></c:strCache></c:strRef></c:tx>
                <c:spPr><a:ln w="12700"><a:solidFill><a:srgbClr val="000000"/></a:solidFill><a:prstDash val="sysDash"/></a:ln></c:spPr>
                <c:cat><c:numRef><c:numCache>{cats}</c:numCache></c:numRef></c:cat>
                <c:val><c:numRef><c:numCache>{vals}</c:numCache></c:numRef></c:val>
              </c:ser>
              <c:axId val="1"/><c:axId val="2"/>
            </c:lineChart>
            <c:catAx><c:axId val="1"/><c:scaling/><c:axPos val="b"/><c:majorTickMark val="out"/><c:tickLblSkip val="5"/></c:catAx>
            <c:valAx><c:axId val="2"/><c:scaling/><c:axPos val="l"/><c:majorTickMark val="out"/>
              <c:majorGridlines><c:spPr><a:ln><a:noFill/></a:ln></c:spPr></c:majorGridlines>
              <c:crossBetween val="midCat"/>
            </c:valAx>
            </c:plotArea><c:legend><c:legendPos val="r"/></c:legend></c:chart></c:chartSpace>"#
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let out = crate::charts::render_chart_svg(xml.as_bytes(), &theme, 340.0, 150.0).unwrap();
        // tickLblSkip=5 renders 0, 5, 10 while skipping intermediate category labels.
        assert!(out.contains(">0</text>") && out.contains(">5</text>") && out.contains(">10</text>"));
        assert!(!out.contains(">3</text>"), "tickLblSkip=5 must skip intermediate X labels");
        // All 11 category major tick marks + value axis tick marks should be emitted.
        assert!(out.matches("<line ").count() >= 14, "majorTickMark=out must emit axis ticks");
        // Dashed series legend key extends to 25.2pt length and uses stroke-dasharray.
        assert!(out.contains("stroke-dasharray=\""), "dashed series swatch must keep dasharray");
    }

    #[test]
    fn bar3d_hpercent_renders_walls_and_pie_callout_renders_pointer_path() {
        let bar3d_xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart>
            <c:view3D><c:rotX val="15"/><c:rotY val="20"/><c:hPercent val="100"/></c:view3D>
            <c:backWall><c:spPr><a:solidFill><a:srgbClr val="F2F2F2"/></a:solidFill></c:spPr></c:backWall>
            <c:plotArea><c:bar3DChart><c:barDir val="col"/><c:grouping val="clustered"/>
              <c:ser><c:idx val="0"/><c:order val="0"/>
                <c:cat><c:strLit><c:pt idx="0"><c:v>1</c:v></c:pt><c:pt idx="1"><c:v>2</c:v></c:pt></c:strLit></c:cat>
                <c:val><c:numLit><c:pt idx="0"><c:v>4</c:v></c:pt><c:pt idx="1"><c:v>7</c:v></c:pt></c:numLit></c:val>
              </c:ser>
              <c:axId val="1"/><c:axId val="2"/>
            </c:bar3DChart>
            <c:catAx><c:axId val="1"/><c:scaling/><c:axPos val="b"/></c:catAx>
            <c:valAx><c:axId val="2"/><c:scaling/><c:axPos val="l"/></c:valAx>
            </c:plotArea><c:legend><c:legendPos val="b"/></c:legend></c:chart></c:chartSpace>"#
        );
        let theme = crate::styles::parse_theme(&HashMap::new());
        let out_3d = crate::charts::render_chart_svg(bar3d_xml.as_bytes(), &theme, 320.0, 200.0).unwrap();
        assert!(
            out_3d.matches("<polygon ").count() >= 4,
            "tilted bar3DChart must emit side wall, floor, and 3D bar extrusion faces: {out_3d}"
        );

        let pie_xml = format!(
            r#"<c:chartSpace xmlns:c="{C_NS}" xmlns:a="{A_NS}"><c:chart><c:plotArea>
            <c:pieChart><c:ser><c:idx val="0"/><c:order val="0"/>
              <c:dLbls><c:dLbl><c:idx val="0"/>
                <c:spPr><a:prstGeom prst="wedgeEllipseCallout"><a:avLst>
                  <a:gd name="adj1" fmla="val -65000"/><a:gd name="adj2" fmla="val 40000"/>
                </a:avLst></a:prstGeom><a:solidFill><a:srgbClr val="FFFFFF"/></a:solidFill>
                <a:ln w="9525"><a:solidFill><a:srgbClr val="808080"/></a:solidFill></a:ln></c:spPr>
                <c:showPercent val="1"/>
              </c:dLbl><c:showPercent val="1"/></c:dLbls>
              <c:cat><c:strLit><c:pt idx="0"><c:v>A</c:v></c:pt><c:pt idx="1"><c:v>B</c:v></c:pt></c:strLit></c:cat>
              <c:val><c:numLit><c:pt idx="0"><c:v>35</c:v></c:pt><c:pt idx="1"><c:v>65</c:v></c:pt></c:numLit></c:val>
            </c:ser></c:pieChart></c:plotArea></c:chart></c:chartSpace>"#
        );
        let out_pie = crate::charts::render_chart_svg(pie_xml.as_bytes(), &theme, 360.0, 220.0).unwrap();
        assert!(
            out_pie.contains(" A ") && out_pie.contains(" L ") && out_pie.contains("35%"),
            "wedgeEllipseCallout pie label must emit elliptical callout path with pointer: {out_pie}"
        );
    }
}
