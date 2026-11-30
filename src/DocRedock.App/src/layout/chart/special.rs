use super::{
    axis, bounded_number, escaped, flag, format_tick, label, named, value, Area, BubbleStyle,
    Chart, ChartGeometry, Coordinates, Frame, Kind, Paint, RadarStyle, Theme, Xml, CHART_NS,
};
use std::{
    collections::BTreeMap,
    f64::consts::{FRAC_PI_2, TAU},
    fmt::{self, Write},
};

const MAX_SURFACE_BANDS: usize = 32;

pub(super) enum Style {
    Default,
    Stock(StockStyle),
    Surface(SurfaceStyle),
}

pub(super) struct StockStyle {
    high_low: Option<Paint>,
    bars: Option<StockBars>,
}

struct StockBars {
    gap: f64,
    up: Paint,
    down: Paint,
}

pub(super) struct SurfaceStyle {
    pub(super) wireframe: bool,
    bands: BTreeMap<usize, Option<Paint>>,
}

impl Style {
    pub(super) fn read(kind: Kind, plot: Xml<'_, '_>, theme: &Theme) -> Option<Self> {
        let paint = |node| named(node, "spPr").and_then(|props| theme.solid_at(props));
        match kind {
            Kind::Stock => {
                let high_low = named(plot, "hiLowLines").map(|lines| {
                    named(lines, "spPr")
                        .and_then(|props| super::child(props, super::DRAWING_NS, "ln"))
                        .and_then(|line| theme.solid_at(line))
                        .unwrap_or_else(|| Paint::solid("444444"))
                });
                let bars = if let Some(up_down) = named(plot, "upDownBars") {
                    Some(StockBars {
                        gap: ranged_setting(up_down, "gapWidth", 150.0, 500.0)? / 100.0,
                        up: named(up_down, "upBars")
                            .and_then(paint)
                            .unwrap_or_else(|| Paint::solid("FFFFFF")),
                        down: named(up_down, "downBars")
                            .and_then(paint)
                            .unwrap_or_else(|| Paint::solid("000000")),
                    })
                } else {
                    None
                };
                Some(Self::Stock(StockStyle { high_low, bars }))
            }
            Kind::Surface => {
                let mut bands = BTreeMap::new();
                if let Some(formats) = named(plot, "bandFmts") {
                    for format in formats
                        .children()
                        .filter(|node| super::is_element(*node, CHART_NS, "bandFmt"))
                    {
                        let index: usize = value(format, "idx")?.parse().ok()?;
                        if index >= MAX_SURFACE_BANDS {
                            return None;
                        }
                        let color = match named(format, "spPr").and_then(super::super::fill_child) {
                            None => None,
                            Some(fill) if fill.has_tag_name("noFill") => Some(Paint::None),
                            Some(_) => Some(paint(format)?),
                        };
                        if bands.insert(index, color).is_some() {
                            return None;
                        }
                    }
                }
                Some(Self::Surface(SurfaceStyle {
                    wireframe: flag(plot, "wireframe", false)?,
                    bands,
                }))
            }
            _ => Some(Self::Default),
        }
    }
}

fn ranged_setting(node: Xml<'_, '_>, key: &str, default: f64, max: f64) -> Option<f64> {
    match named(node, key) {
        None => Some(default),
        Some(element) => {
            bounded_number(element.attribute("val")?).filter(|value| (0.0..=max).contains(value))
        }
    }
}

pub(super) fn bubble_style(plot: Xml<'_, '_>) -> Option<BubbleStyle> {
    Some(BubbleStyle {
        scale: ranged_setting(plot, "bubbleScale", 100.0, 300.0)? / 100.0,
        diameter: match value(plot, "sizeRepresents") {
            None | Some("area") => false,
            Some("w") => true,
            _ => return None,
        },
        show_negative: flag(plot, "showNegBubbles", false)?,
    })
}

fn extent(mut values: impl Iterator<Item = f64>) -> Option<(f64, f64)> {
    let first = values.next()?;
    Some(values.fold((first, first), |(low, high), value| {
        (low.min(value), high.max(value))
    }))
}

pub(super) fn bubble_room(values: impl Iterator<Item = f64>) -> Option<(f64, f64)> {
    let (low, high) = extent(values)?;
    let room = if high > low {
        (high - low) * 0.15
    } else {
        (high.abs() * 0.15).max(1.0)
    };
    let lower = if low >= 0.0 {
        (low - room).max(0.0)
    } else {
        low - room
    };
    Some((lower, high + room))
}

pub(super) fn stock_room(values: impl Iterator<Item = f64>) -> Option<(f64, f64)> {
    let (low, high) = extent(values)?;
    if low <= 0.0 || low <= high * 5.0 / 6.0 {
        return None;
    }
    let room = if high > low {
        (high - low) * 0.1
    } else {
        high * 0.01
    };
    Some((low - room, high + room))
}

pub(super) fn bubbles(
    out: &mut String,
    chart: &Chart,
    area: Area,
    geometry: &ChartGeometry,
    style: BubbleStyle,
) -> fmt::Result {
    let Some(horizontal) = geometry.horizontal else {
        return Ok(());
    };
    let largest = chart
        .series
        .iter()
        .flat_map(|s| s.bubble_sizes.values())
        .map(|size| size.abs())
        .fold(0.0_f64, f64::max);
    if largest == 0.0 {
        return Ok(());
    }
    let max_radius = area.width.min(area.height) * 0.125 * style.scale;
    out.push_str(r#"<g data-chart-type="bubble">"#);
    for (series_index, series) in chart.series.iter().enumerate() {
        for (&index, &size) in &series.bubble_sizes {
            let (Some(&x), Some(&y)) = (series.x_values.get(&index), series.values.get(&index))
            else {
                continue;
            };
            let ratio = size.abs() / largest;
            let radius = max_radius * if style.diameter { ratio } else { ratio.sqrt() };
            let px = area.left + area.width * horizontal.fraction(x);
            let py = area.bottom() - area.height * geometry.normalize(chart.axes.value_reversed, y);
            let paint = series.point_colors.get(&index).unwrap_or(&series.color);
            write!(
                out,
                r#"<circle data-series="{}" data-point="{index}" data-x-value="{x}" data-value="{y}" data-bubble-size="{size}" cx="{px:.3}" cy="{py:.3}" r="{radius:.3}" "#,
                chart.series_offset + series_index,
            )?;
            if size < 0.0 {
                write!(
                    out,
                    r##"data-bubble-negative="true" fill="#FFFFFF" {}"##,
                    paint.attributes("stroke")
                )?;
            } else {
                out.push_str(&paint.attributes("fill"));
            }
            out.push_str("><title>");
            escaped(out, &series.name);
            write!(out, " – ({x}, {y}), size {size}</title></circle>")?;
        }
    }
    out.push_str("</g>");
    Ok(())
}

pub(super) fn stock(
    out: &mut String,
    chart: &Chart,
    plot: &Coordinates<impl Fn(usize) -> usize, impl Fn(f64) -> f64>,
    style: &StockStyle,
) -> fmt::Result {
    let last = chart.series.len() - 1;
    let tick = if chart.date_days.is_some() {
        (plot.step * 0.2).min(8.0)
    } else {
        (plot.step * 0.2).clamp(2.0, 8.0)
    };
    out.push_str(r#"<g data-chart-type="stock">"#);
    for index in 0..chart.count {
        let at = |series: usize| chart.series[series].values.get(&index).copied();
        let x = plot.x(index);
        if let Some(stroke) = &style.high_low {
            let mut present = (0..=last).filter_map(at);
            if let Some(first) = present.next() {
                if let Some((low, high)) = extent(present) {
                    let (low, high) = (low.min(first), high.max(first));
                    write!(
                        out,
                        r#"<line data-chart-stock="high-low" data-point="{index}" data-high="{high}" data-low="{low}" x1="{x:.3}" x2="{x:.3}" y1="{:.3}" y2="{:.3}" {} stroke-width="1" />"#,
                        plot.y(high),
                        plot.y(low),
                        stroke.attributes("stroke")
                    )?;
                }
            }
        }
        if let Some(bars) = &style.bars {
            if let (Some(open), Some(close)) = (at(0), at(last)) {
                let width = plot.step / (1.0 + bars.gap);
                let left = x - width / 2.0;
                let (y1, y2) = (plot.y(open), plot.y(close));
                let (kind, paint) = if close >= open {
                    ("up-bar", &bars.up)
                } else {
                    ("down-bar", &bars.down)
                };
                write!(
                    out,
                    r##"<rect data-chart-stock="{kind}" data-point="{index}" data-open="{open}" data-close="{close}" x="{left:.3}" y="{:.3}" width="{width:.3}" height="{:.3}" {} stroke="#444444" stroke-width="1"><title>"##,
                    y1.min(y2),
                    (y1 - y2).abs(),
                    paint.attributes("fill")
                )?;
                escaped(out, &chart.category(index));
                write!(out, ": {open} → {close}</title></rect>")?;
            }
            continue;
        }
        for (series, kind, start, end) in [(0, "open", x - tick, x), (last, "close", x, x + tick)] {
            if series == 0 && last != 3 {
                continue;
            }
            if let Some(value) = at(series) {
                let y = plot.y(value);
                write!(
                    out,
                    r#"<line data-chart-stock="{kind}" data-series="{}" data-point="{index}" data-value="{value}" x1="{start:.3}" x2="{end:.3}" y1="{y:.3}" y2="{y:.3}" {} stroke-width="1.6">"#,
                    chart.series_offset + series,
                    chart.series[series].color.attributes("stroke")
                )?;
                chart.data_title(out, &chart.series[series], index, value)?;
                out.push_str("</line>");
            }
        }
    }
    out.push_str("</g>");
    Ok(())
}

pub(super) fn radar(
    out: &mut String,
    chart: &Chart,
    area: Area,
    geometry: &ChartGeometry,
    style: RadarStyle,
) -> fmt::Result {
    let (cx, cy) = (area.left + area.width / 2.0, area.top + area.height / 2.0);
    let radius = (area.width * 0.31).min(area.height * 0.35);
    let at = |index, fraction: f64| {
        let slot = super::category_slot(chart, index);
        let angle = TAU * slot as f64 / chart.count as f64 - FRAC_PI_2;
        let (sine, cosine) = angle.sin_cos();
        (
            cx + cosine * radius * fraction,
            cy + sine * radius * fraction,
        )
    };
    let plot = |index, value| {
        at(
            index,
            geometry
                .normalize(chart.axes.value_reversed, value)
                .clamp(0.0, 1.0),
        )
    };
    write!(
        out,
        r#"<g data-chart-type="radar" data-axis-min="{}" data-axis-max="{}">"#,
        geometry.min, geometry.max
    )?;
    let ticks = geometry.ticks(chart);
    for &(fraction, _) in ticks.iter().filter(|(fraction, _)| *fraction > 0.0) {
        out.push_str(r##"<polygon data-chart-ring="true" fill="none" stroke="#EAEBEF" points=""##);
        for point in (0..chart.count).map(|i| at(i, fraction)) {
            write!(out, " {:.3},{:.3}", point.0, point.1)?;
        }
        out.push_str(r#"" />"#);
    }
    let label_step = chart.count.div_ceil(16).max(1);
    for index in 0..chart.count {
        let (x, y) = at(index, 1.0);
        axis(out, cx, cy, x, y, "D1D3D9")?;
        if chart.axes.categories_visible && index % label_step == 0 {
            let (text_x, text_y) = at(index, 1.14);
            let anchor = if text_x > cx + 4.0 {
                "start"
            } else if text_x < cx - 4.0 {
                "end"
            } else {
                "middle"
            };
            label(
                out,
                text_x,
                text_y + 3.0,
                anchor,
                9.0,
                &shorten(&chart.category(index)),
            )?;
        }
    }
    if chart.axes.visible {
        for (fraction, text) in ticks {
            label(
                out,
                cx - 3.0,
                cy - radius * fraction + 3.0,
                "end",
                9.0,
                &text,
            )?;
        }
    }
    for (number, series) in chart.series.iter().enumerate() {
        let filled = matches!(style, RadarStyle::Filled);
        write!(
            out,
            r#"<g data-chart-radar-series="{}"><title>"#,
            chart.series_offset + number
        )?;
        escaped(out, &series.name);
        out.push_str("</title>");
        if filled || series.values.len() == chart.count {
            write!(
                out,
                r#"<polygon {} stroke-width="1.6" stroke-linejoin="round" "#,
                series.color.attributes("stroke")
            )?;
            if filled {
                let fill = match &series.color {
                    Paint::Solid { rgb, alpha } => Paint::Solid {
                        rgb: rgb.clone(),
                        alpha: alpha * 0.35,
                    },
                    other => other.clone(),
                };
                write!(out, r#"{} "#, fill.attributes("fill"))?;
            } else {
                out.push_str(r#"fill="none" "#);
            }
            out.push_str(r#"points=""#);
            for index in 0..chart.count {
                let point = series
                    .values
                    .get(&index)
                    .map_or((cx, cy), |&value| plot(index, value));
                write!(out, " {:.3},{:.3}", point.0, point.1)?;
            }
            out.push_str(r#"" />"#);
        } else {
            write!(
                out,
                r#"<path fill="none" {} stroke-width="1.6" d=""#,
                series.color.attributes("stroke")
            )?;
            let start = (0..chart.count)
                .find(|i| !series.values.contains_key(i))
                .unwrap_or(0);
            let mut joins = false;
            for index in (start..start + chart.count).map(|i| i % chart.count) {
                if let Some(&value) = series.values.get(&index) {
                    let (x, y) = plot(index, value);
                    let command = if joins { 'L' } else { 'M' };
                    write!(out, " {command} {x:.3} {y:.3}")?;
                    joins = true;
                } else {
                    joins = false;
                }
            }
            out.push_str(r#"" />"#);
        }
        if matches!(style, RadarStyle::Marker) && !series.hide_markers {
            for (&index, &value) in &series.values {
                let (x, y) = plot(index, value);
                let paint = series.point_colors.get(&index).unwrap_or(&series.color);
                write!(
                    out,
                    r#"<circle data-point="{index}" data-value="{value}" cx="{x:.3}" cy="{y:.3}" r="2.6" {}>"#,
                    paint.attributes("fill")
                )?;
                chart.data_title(out, series, index, value)?;
                out.push_str("</circle>");
            }
        }
        out.push_str("</g>");
    }
    out.push_str("</g>");
    Ok(())
}

struct SurfaceBand {
    low: f64,
    high: f64,
    paint: Paint,
    text: String,
}

struct SurfaceLegend {
    columns: usize,
    width: f64,
    first_y: f64,
}

pub(super) struct SurfacePlan {
    bands: Vec<SurfaceBand>,
    legend: Option<SurfaceLegend>,
}

impl SurfacePlan {
    pub(super) fn projected_bands(&self) -> impl ExactSizeIterator<Item = (f64, f64, &Paint)> {
        self.bands
            .iter()
            .map(|band| (band.low, band.high, &band.paint))
    }

    pub(super) fn new(
        chart: &Chart,
        area: &mut Area,
        frame: Frame,
        geometry: &ChartGeometry,
        style: &SurfaceStyle,
        theme: &Theme,
    ) -> Option<Self> {
        let mut boundaries = vec![geometry.min];
        if let Some(unit) = chart.axes.surface_major_unit {
            // Automatic Office bounds and logarithmic major units do not determine a
            // reproducible sequence of intervals from the cached values alone.
            if geometry.log_base.is_some() || chart.axes.min.is_none() || chart.axes.max.is_none() {
                return None;
            }
            for index in 1..=MAX_SURFACE_BANDS {
                let next = unit.mul_add(index as f64, geometry.min);
                if !next.is_finite() || next <= *boundaries.last()? {
                    return None;
                }
                if next >= geometry.max
                    || geometry.max - next <= band_tolerance(next, geometry.max, unit)
                {
                    boundaries.push(geometry.max);
                    break;
                }
                boundaries.push(next);
            }
        } else {
            if geometry.log_base.is_some() && !style.bands.is_empty() {
                return None;
            }
            boundaries.extend((1..4).map(|index| geometry.value_at(index as f64 / 4.0)));
            boundaries.push(geometry.max);
        }
        let count = boundaries.len() - 1;
        if *boundaries.last()? != geometry.max
            || boundaries.windows(2).any(|pair| pair[0] >= pair[1])
            || style.bands.keys().any(|&index| index >= count)
        {
            return None;
        }
        let bands: Vec<_> = boundaries
            .windows(2)
            .enumerate()
            .map(|(index, pair)| {
                let (low, high) = (pair[0], pair[1]);
                let (a, b) = (
                    surface_tick(low, chart.axes.surface_major_unit),
                    surface_tick(high, chart.axes.surface_major_unit),
                );
                let text = if a == b {
                    format!("{low}–{high}")
                } else {
                    format!("{a}–{b}")
                };
                let paint = style
                    .bands
                    .get(&index)
                    .cloned()
                    .flatten()
                    .unwrap_or_else(|| theme.accent(index));
                SurfaceBand {
                    low,
                    high,
                    paint,
                    text,
                }
            })
            .collect();
        let legend = if chart.legend {
            let width = frame.width - area.left - 4.0;
            let widest = bands.iter().map(|band| band.text.chars().count()).max()? as f64;
            let columns = count.min((width / (12.0 + 6.0 * widest)).floor() as usize);
            if columns == 0 {
                return None;
            }
            let rows = count.div_ceil(columns);
            let first_y = frame.height - 4.0 - 12.0 * (rows - 1) as f64;
            let gap = if chart.axes.categories_visible {
                23.0
            } else {
                12.0
            };
            area.height = area.height.min(first_y - gap - area.top);
            if area.height < 16.0 {
                return None;
            }
            Some(SurfaceLegend {
                columns,
                width: width / columns as f64,
                first_y,
            })
        } else {
            None
        };
        Some(Self { bands, legend })
    }

    fn index(&self, value: f64) -> usize {
        self.bands
            .partition_point(|band| {
                value >= band.high
                    || band.high - value <= band_tolerance(value, band.high, band.high - band.low)
            })
            .min(self.bands.len() - 1)
    }
}

fn band_tolerance(a: f64, b: f64, width: f64) -> f64 {
    (a.abs().max(b.abs()) * (4.0 * f64::EPSILON)).min(width * 1.0e-6)
}

fn surface_tick(value: f64, saved_unit: Option<f64>) -> String {
    let tick = format_tick(value);
    if saved_unit.is_some_and(|unit| {
        tick.parse::<f64>().ok().is_none_or(|displayed| {
            (displayed - value).abs() > band_tolerance(displayed, value, unit)
        })
    }) {
        let decimal = value.to_string();
        if decimal.len() > 18 {
            format!("{value:e}")
        } else {
            decimal
        }
    } else {
        tick
    }
}

pub(super) fn surface(
    out: &mut String,
    chart: &Chart,
    area: Area,
    style: &SurfaceStyle,
    plan: &SurfacePlan,
) -> fmt::Result {
    let columns = chart.count;
    let rows = chart.series.len();
    let dx = area.width / columns as f64;
    let dy = area.height / rows as f64;
    let left = |column| area.left + super::category_slot(chart, column) as f64 * dx;
    let top = |row: usize| {
        let position = if chart.axes.series_reversed {
            row
        } else {
            rows - 1 - row
        };
        area.top + position as f64 * dy
    };
    let mode = if style.wireframe {
        "wireframe"
    } else {
        "bands"
    };
    write!(
        out,
        r#"<g data-chart-type="surface" data-chart-surface="{mode}" data-axis-min="{}" data-axis-max="{}" shape-rendering="crispEdges">"#,
        plan.bands[0].low,
        plan.bands.last().unwrap().high
    )?;
    for (row, series) in chart.series.iter().enumerate() {
        let y = top(row);
        for (&column, &value) in &series.values {
            let x = left(column);
            let band_index = plan.index(value);
            if style.wireframe {
                for (next, edge) in [
                    (
                        series.values.get(&(column + 1)),
                        (x.max(left((column + 1).min(columns - 1))), y, true),
                    ),
                    (
                        chart
                            .series
                            .get(row + 1)
                            .and_then(|other| other.values.get(&column)),
                        (x, y.max(top((row + 1).min(rows - 1))), false),
                    ),
                ] {
                    if next.is_some_and(|&next| plan.index(next) != band_index) {
                        let (x1, y1, vertical) = edge;
                        let (x2, y2) = if vertical {
                            (x1, y1 + dy)
                        } else {
                            (x1 + dx, y1)
                        };
                        write!(
                            out,
                            r##"<line data-chart-band-boundary="true" x1="{x1:.3}" y1="{y1:.3}" x2="{x2:.3}" y2="{y2:.3}" stroke="#444444" />"##
                        )?;
                    }
                }
            } else {
                write!(
                    out,
                    r#"<rect data-series="{row}" data-point="{column}" data-value="{value}" data-band="{band_index}" x="{x:.3}" y="{y:.3}" width="{dx:.3}" height="{dy:.3}" {}>"#,
                    plan.bands[band_index].paint.attributes("fill")
                )?;
                chart.data_title(out, series, column, value)?;
                out.push_str("</rect>");
            }
        }
        if chart.axes.series_visible {
            label(
                out,
                area.left - 3.0,
                y + dy / 2.0 + 3.0,
                "end",
                9.0,
                &shorten(&series.name),
            )?;
        }
    }
    out.push_str("</g>");
    if chart.axes.categories_visible {
        for column in (0..columns).step_by(columns.div_ceil(12)) {
            label(
                out,
                left(column) + dx / 2.0,
                area.bottom() + 11.0,
                "middle",
                9.0,
                &shorten(&chart.category(column)),
            )?;
        }
    }
    surface_legend(out, area, plan)
}

pub(super) fn surface_legend(out: &mut String, area: Area, plan: &SurfacePlan) -> fmt::Result {
    if let Some(legend) = &plan.legend {
        for (index, band) in plan.bands.iter().enumerate() {
            let column = index % legend.columns;
            let row = index / legend.columns;
            let x = area.left + legend.width * column as f64;
            let y = legend.first_y + 12.0 * row as f64;
            write!(
                out,
                r#"<rect data-chart-legend-band="{index}" data-band-min="{}" data-band-max="{}" x="{x:.3}" y="{:.3}" width="6" height="6" {} />"#,
                band.low,
                band.high,
                y - 6.0,
                band.paint.attributes("fill")
            )?;
            label(out, x + 8.0, y, "start", 9.0, &band.text)?;
        }
    }
    Ok(())
}

fn shorten(text: &str) -> String {
    text.chars().take(22).collect()
}
