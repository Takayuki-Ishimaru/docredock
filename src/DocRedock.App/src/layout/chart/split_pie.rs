use std::{
    collections::BTreeSet,
    f64::consts::{FRAC_PI_2, PI},
    fmt::Write,
};

use super::{
    bounded_number, child, is_element, named, pie_ring, shape_attributes, unique_child, Area,
    Chart, Paint, PieRing, Theme, Xml, CHART_NS, DRAWING_NS,
};

enum Split {
    Position(usize),
    Value(f64),
    Percent(f64),
    Custom(BTreeSet<usize>),
}

pub(super) struct Spec {
    bar: bool,
    split: Split,
    size: f64,
    gap: f64,
    connector: Option<Paint>,
}

impl Spec {
    pub(super) fn read(plot: Xml<'_, '_>, theme: &Theme) -> Option<Self> {
        let bar = match unique_child(plot, "ofPieType")?.and_then(|node| node.attribute("val")) {
            None | Some("pie") => false,
            Some("bar") => true,
            _ => return None,
        };
        let position = unique_child(plot, "splitPos")?;
        let custom = unique_child(plot, "custSplit")?;
        let split = match unique_child(plot, "splitType")??.attribute("val")? {
            mode @ ("pos" | "val" | "percent") if custom.is_none() => {
                let threshold = bounded_number(position?.attribute("val")?)?;
                match mode {
                    "pos" if (0.0..=32_000.0).contains(&threshold) && threshold.fract() == 0.0 => {
                        Split::Position(threshold as usize)
                    }
                    "val" => Split::Value(threshold),
                    "percent" if (0.0..=100.0).contains(&threshold) => {
                        Split::Percent(threshold / 100.0)
                    }
                    _ => return None,
                }
            }
            "cust" if position.is_none() => {
                let mut points = BTreeSet::new();
                for point in custom?.children().filter(Xml::is_element) {
                    if !is_element(point, CHART_NS, "secondPiePt") {
                        return None;
                    }
                    let index = point.attribute("val")?.parse().ok()?;
                    if index >= super::MAX_POINTS || !points.insert(index) {
                        return None;
                    }
                }
                Split::Custom(points)
            }
            // An automatic split has no saved point assignment.
            _ => return None,
        };
        let percent = |name, default, range: std::ops::RangeInclusive<u16>| {
            let value = match unique_child(plot, name)?.and_then(|node| node.attribute("val")) {
                Some(raw) => raw.strip_suffix('%').unwrap_or(raw).parse().ok()?,
                None => default,
            };
            range.contains(&value).then_some(f64::from(value) / 100.0)
        };
        let line = unique_child(plot, "serLines")?
            .and_then(|lines| named(lines, "spPr"))
            .and_then(|properties| child(properties, DRAWING_NS, "ln"));
        let connector = if line.is_some_and(|line| child(line, DRAWING_NS, "noFill").is_some()) {
            None
        } else {
            Some(
                line.and_then(|line| theme.solid_at(line))
                    .unwrap_or_else(|| Paint::solid("818995")),
            )
        };
        Some(Self {
            bar,
            split,
            size: percent("secondPieSize", 75, 5..=200)?,
            gap: percent("gapWidth", 150, 0..=500)?,
            connector,
        })
    }
}

pub(super) struct Plan<'a> {
    spec: &'a Spec,
    main: PieRing,
    secondary: PieRing,
    secondary_width: f64,
    secondary_indices: BTreeSet<usize>,
    secondary_total: f64,
    aggregate_angle: f64,
}

impl<'a> Plan<'a> {
    pub(super) fn new(chart: &'a Chart, area: Area) -> Option<Self> {
        let spec = chart.pie_split.as_ref()?;
        let series = chart.series.first()?;
        if series.values.values().any(|&value| value < 0.0) {
            return None;
        }
        let total: f64 = series.values.values().sum();
        if total == 0.0 {
            return None;
        }
        if let Split::Custom(indices) = &spec.split {
            if indices
                .iter()
                .any(|index| !series.values.contains_key(index))
            {
                return None;
            }
        }
        let secondary_indices: BTreeSet<_> = series
            .values
            .iter()
            .filter_map(|(&index, &value)| {
                (match &spec.split {
                    Split::Position(count) => index >= series.extent.saturating_sub(*count),
                    Split::Value(threshold) => value < *threshold,
                    Split::Percent(fraction) => value / total < *fraction,
                    Split::Custom(indices) => indices.contains(&index),
                })
                .then_some(index)
            })
            .collect();
        let secondary_total: f64 = secondary_indices
            .iter()
            .map(|index| series.values[index])
            .sum();
        if !(0.0 < secondary_total && secondary_total < total) {
            return None;
        }
        let secondary_width_ratio = if spec.bar {
            spec.size * 0.45
        } else {
            spec.size
        };
        let width_ratio = 1.0 + spec.gap + secondary_width_ratio;
        let diameter = (area.width / width_ratio).min(area.height / spec.size.max(1.0));
        if diameter < 4.0 {
            return None;
        }
        let radius = diameter / 2.0;
        let left = area.left + (area.width - diameter * width_ratio) / 2.0;
        let center_y = area.top + area.height / 2.0;
        let secondary_width = diameter * secondary_width_ratio;
        let aggregate_angle = PI * secondary_total / total;
        Some(Self {
            spec,
            main: PieRing {
                center_x: left + radius,
                center_y,
                inner: 0.0,
                radius,
                angle: aggregate_angle,
            },
            secondary: PieRing {
                center_x: left + diameter * (1.0 + spec.gap) + secondary_width / 2.0,
                center_y,
                inner: 0.0,
                radius: radius * spec.size,
                angle: -FRAC_PI_2,
            },
            secondary_width,
            secondary_indices,
            secondary_total,
            aggregate_angle,
        })
    }

    pub(super) fn projection(&self) -> &'static str {
        if self.spec.bar {
            "bar-of-pie"
        } else {
            "pie-of-pie"
        }
    }

    pub(super) fn draw(self, out: &mut String, chart: &Chart, theme: &Theme) -> std::fmt::Result {
        let series = &chart.series[0];
        let stops = self.aggregate_angle.min(FRAC_PI_2);
        let start_x = self.main.center_x + self.main.radius * stops.cos();
        let spread = self.main.radius * stops.sin();
        let (end_x, end_spread) = if self.spec.bar {
            (
                self.secondary.center_x - self.secondary_width / 2.0,
                self.secondary.radius,
            )
        } else {
            (
                self.secondary.center_x - self.secondary.radius * 0.6,
                self.secondary.radius * 0.8,
            )
        };
        if let Some(connector) = &self.spec.connector {
            for direction in [-1.0, 1.0] {
                let start_y = self.main.center_y + direction * spread;
                let end_y = self.secondary.center_y + direction * end_spread;
                write!(
                    out,
                    r#"<line data-chart-split-connector="" x1="{start_x:.3}" y1="{start_y:.3}" x2="{end_x:.3}" y2="{end_y:.3}" {} stroke-width="0.75"/>"#,
                    connector.attributes("stroke")
                )?;
            }
        }
        out.push_str(r#"<g data-chart-split-pane="main">"#);
        pie_ring(
            out,
            chart,
            series,
            self.main,
            series
                .values
                .iter()
                .filter(|(index, _)| !self.secondary_indices.contains(index))
                .map(|(&index, &value)| (Some(index), value))
                .chain(std::iter::once((None, self.secondary_total))),
            theme,
        )?;
        out.push_str(r#"</g><g data-chart-split-pane="secondary">"#);
        let points = self
            .secondary_indices
            .iter()
            .map(|&index| (index, series.values[&index]));
        if self.spec.bar {
            let x = self.secondary.center_x - self.secondary_width / 2.0;
            let mut y = self.secondary.center_y - self.secondary.radius;
            for (index, value) in points.filter(|&(_, value)| value > 0.0) {
                let height = self.secondary.radius * 2.0 * (value / self.secondary_total);
                let color = series.radial_fill(index, theme);
                if let Some(style) = shape_attributes(&color, series.point_outline(index)) {
                    write!(
                        out,
                        r#"<rect data-point="{index}" data-value="{value}" x="{x:.3}" y="{y:.3}" width="{:.3}" height="{height:.3}" {style}>"#,
                        self.secondary_width,
                    )?;
                    chart.data_title(out, series, index, value)?;
                    out.push_str("</rect>");
                }
                y += height;
            }
        } else {
            pie_ring(
                out,
                chart,
                series,
                self.secondary,
                points.map(|(index, value)| (Some(index), value)),
                theme,
            )?;
        }
        out.push_str("</g>");
        Ok(())
    }
}
