//! Saved chart caches are sufficient for a local plot. No formulas are evaluated.

use std::{collections::BTreeMap, fmt::Write};

use crate::{model::BoxError, sheet_layout::number_formats};

use super::{
    child, escaped, is_element, parse_xml, Frame, Paint, Theme, Xml, CHART_NS, DRAWING_NS,
};

mod depth;
mod special;
mod split_pie;

const MAX_POINTS: usize = 4096;
const MAX_SERIES: usize = 24;

#[derive(Clone, Copy)]
enum Kind {
    Columns,
    Bars,
    Lines,
    Areas,
    Scatter {
        lines: bool,
        markers: bool,
        smooth: bool,
    },
    Bubble(BubbleStyle),
    Stock,
    Radar(RadarStyle),
    Surface,
    Pie,
    Doughnut,
}

#[derive(Clone, Copy)]
struct BubbleStyle {
    scale: f64,
    diameter: bool,
    show_negative: bool,
}

#[derive(Clone, Copy)]
enum RadarStyle {
    Standard,
    Marker,
    Filled,
}

impl Kind {
    fn is_bar(self) -> bool {
        matches!(self, Self::Bars | Self::Columns)
    }

    fn is_radial(self) -> bool {
        matches!(self, Self::Pie | Self::Doughnut)
    }

    fn is_xy(self) -> bool {
        matches!(self, Self::Scatter { .. } | Self::Bubble(_))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Grouping {
    Standard,
    Stacked,
    PercentStacked,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlankDisplay {
    Gap,
    Span,
    Zero,
}

struct Axes {
    value_id: Option<String>,
    visible: bool,
    position: Option<AxisPosition>,
    min: Option<f64>,
    max: Option<f64>,
    log_base: Option<f64>,
    surface_major_unit: Option<f64>,
    value_reversed: bool,
    categories_reversed: bool,
    categories_visible: bool,
    date_categories: bool,
    explicit_day_axis: bool,
    date_format: Option<number_formats::NumberFormat>,
    series_reversed: bool,
    series_visible: bool,
    cross: Cross,
    scatter_x: Option<NumericAxis>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AxisPosition {
    Bottom,
    Left,
    Top,
    Right,
}

impl AxisPosition {
    fn read(node: Xml<'_, '_>) -> Option<Self> {
        match value(node, "axPos") {
            Some("b") => Some(Self::Bottom),
            Some("l") => Some(Self::Left),
            Some("t") => Some(Self::Top),
            Some("r") => Some(Self::Right),
            _ => None,
        }
    }
}

#[derive(Clone, PartialEq)]
struct NumericAxis {
    min: Option<f64>,
    max: Option<f64>,
    log_base: Option<f64>,
    reversed: bool,
    visible: bool,
    id: Option<String>,
}

impl Default for Axes {
    fn default() -> Self {
        Self {
            value_id: None,
            visible: true,
            position: None,
            min: None,
            max: None,
            log_base: None,
            surface_major_unit: None,
            value_reversed: false,
            categories_reversed: false,
            categories_visible: true,
            date_categories: false,
            explicit_day_axis: false,
            date_format: None,
            series_reversed: false,
            series_visible: true,
            cross: Cross::Zero,
            scatter_x: None,
        }
    }
}

#[derive(Clone, Copy, Default)]
enum Cross {
    #[default]
    Zero,
    Min,
    Max,
    At(f64),
}

struct Series {
    name: String,
    color: Paint,
    values: BTreeMap<usize, f64>,
    x_values: BTreeMap<usize, f64>,
    bubble_sizes: BTreeMap<usize, f64>,
    hide_markers: bool,
    smooth: Option<bool>,
    extent: usize,
    point_colors: BTreeMap<usize, Paint>,
    outline: Option<Outline>,
    point_outlines: BTreeMap<usize, Outline>,
    depth_style: Option<depth::SeriesStyle>,
}

impl Series {
    fn radial_fill(&self, index: usize, theme: &Theme) -> Paint {
        self.point_colors.get(&index).cloned().unwrap_or_else(|| {
            if has_paint(&self.color) {
                theme.accent(index)
            } else {
                Paint::None
            }
        })
    }

    fn point_outline(&self, index: usize) -> Option<&Outline> {
        self.point_outlines
            .get(&index)
            .or(self.outline.as_ref())
            .filter(|outline| outline.visible())
    }
}

#[derive(Clone)]
struct Outline {
    paint: Paint,
    width: f64,
}

impl Outline {
    fn read(properties: Xml<'_, '_>, theme: &Theme) -> Option<Self> {
        let line = child(properties, DRAWING_NS, "ln")?;
        let paint = shape_fill(line, theme)?;
        let width = match line.attribute("w") {
            None => 0.75,
            Some(_) => super::length(Some(line), "w").filter(|width| *width >= 0.0)?,
        };
        Some(Self { paint, width })
    }

    fn visible(&self) -> bool {
        has_paint(&self.paint) && self.width > 0.0
    }

    fn attributes(&self) -> String {
        format!(
            r#"{} stroke-width="{:.3}" stroke-linejoin="round""#,
            self.paint.attributes("stroke"),
            self.width
        )
    }
}

fn has_paint(paint: &Paint) -> bool {
    match paint {
        Paint::None => false,
        Paint::Solid { alpha, .. } => *alpha > 0.0,
        Paint::Gradient(_) => true,
    }
}

fn shape_fill(properties: Xml<'_, '_>, theme: &Theme) -> Option<Paint> {
    if child(properties, DRAWING_NS, "noFill").is_some() {
        Some(Paint::None)
    } else {
        theme.solid_at(properties)
    }
}

fn shape_attributes(fill: &Paint, outline: Option<&Outline>) -> Option<String> {
    let outline = outline.filter(|outline| outline.visible());
    if !has_paint(fill) && outline.is_none() {
        return None;
    }
    let mut attributes = fill.attributes("fill");
    if let Some(outline) = outline {
        attributes.push(' ');
        attributes.push_str(&outline.attributes());
    }
    Some(attributes)
}

#[derive(PartialEq)]
struct DayGrid {
    first: u32,
    length: usize,
    slots: Vec<usize>,
}

impl DayGrid {
    fn new(dates: BTreeMap<usize, u32>, count: usize) -> Option<Self> {
        if count == 0 || dates.len() != count {
            return None;
        }
        let mut ordered: Vec<_> = dates.values().copied().collect();
        ordered.sort_unstable();
        if ordered.windows(2).any(|dates| dates[0] == dates[1]) {
            return None;
        }
        let first = *ordered.first()?;
        let length = (*ordered.last()? - first) as usize + 1;
        let slots = (0..count)
            .map(|index| dates.get(&index).map(|&date| (date - first) as usize))
            .collect::<Option<_>>()?;
        Some(Self {
            first,
            length,
            slots,
        })
    }
}

struct Chart {
    kind: Kind,
    grouping: Grouping,
    blanks: BlankDisplay,
    axes: Axes,
    title: String,
    legend: bool,
    categories: BTreeMap<usize, String>,
    date_days: Option<DayGrid>,
    count: usize,
    series: Vec<Series>,
    series_offset: usize,
    first_slice_degrees: u16,
    hole_fraction: f64,
    source_projection: Option<&'static str>,
    depth_view: Option<depth::View>,
    pie_split: Option<split_pie::Spec>,
    special: special::Style,
}

fn named<'a, 'i>(node: Xml<'a, 'i>, name: &str) -> Option<Xml<'a, 'i>> {
    child(node, CHART_NS, name)
}

fn unique_child<'a, 'i>(node: Xml<'a, 'i>, name: &str) -> Option<Option<Xml<'a, 'i>>> {
    let mut nodes = node
        .children()
        .filter(|&node| is_element(node, CHART_NS, name));
    let first = nodes.next();
    nodes.next().is_none().then_some(first)
}

fn value<'a>(node: Xml<'a, '_>, name: &str) -> Option<&'a str> {
    named(node, name)?.attribute("val")
}

fn bounded_number(text: &str) -> Option<f64> {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite() && number.abs() <= 1.0e100)
}

fn flag(node: Xml<'_, '_>, name: &str, default: bool) -> Option<bool> {
    match named(node, name) {
        None => Some(default),
        Some(element) => match element.attribute("val") {
            None | Some("1" | "true") => Some(true),
            Some("0" | "false") => Some(false),
            _ => None,
        },
    }
}

impl Axes {
    fn read(
        plot: Xml<'_, '_>,
        area: Xml<'_, '_>,
        kind: Kind,
        allow_series_axis: bool,
    ) -> Option<Self> {
        let references: Vec<_> = plot
            .children()
            .filter(|&node| is_element(node, CHART_NS, "axId"))
            .map(|node| node.attribute("val").filter(|value| !value.is_empty()))
            .collect::<Option<_>>()?;
        let max_axes = if allow_series_axis { 3 } else { 2 };
        if !references.is_empty()
            && (!(2..=max_axes).contains(&references.len())
                || references.iter().enumerate().any(|(index, id)| {
                    if references[..index].contains(id) {
                        return true;
                    }
                    area.children()
                        .filter(|&node| {
                            (["catAx", "dateAx", "valAx"]
                                .iter()
                                .any(|name| is_element(node, CHART_NS, name))
                                || allow_series_axis && is_element(node, CHART_NS, "serAx"))
                                && value(node, "axId") == Some(*id)
                        })
                        .take(2)
                        .count()
                        != 1
                }))
        {
            return None;
        }
        let referenced = |node| {
            references.is_empty() || value(node, "axId").is_some_and(|id| references.contains(&id))
        };
        let value_axes: Vec<_> = area
            .children()
            .filter(|&node| is_element(node, CHART_NS, "valAx") && referenced(node))
            .take(3)
            .collect();
        let x_axis = match value_axes.as_slice() {
            [first, second] if kind.is_xy() => {
                let orientation = |node| {
                    AxisPosition::read(node)
                        .map(|side| matches!(side, AxisPosition::Bottom | AxisPosition::Top))
                };
                let x = match (orientation(*first), orientation(*second)) {
                    (Some(a), Some(b)) if a == b => return None,
                    (Some(true), _) | (_, Some(false)) => *first,
                    (_, Some(true)) | (Some(false), _) => *second,
                    (None, None) => references.iter().find_map(|id| {
                        [*first, *second]
                            .into_iter()
                            .find(|&node| value(node, "axId") == Some(*id))
                    })?,
                };
                Some(x)
            }
            [_, _, ..] => return None,
            _ => None,
        };
        let mut options = Self::default();
        let (mut category, mut y, mut series) = (false, false, false);
        for node in area.children() {
            if !referenced(node) {
                continue;
            }
            let date_axis = is_element(node, CHART_NS, "dateAx");
            if date_axis && !matches!(kind, Kind::Stock | Kind::Columns) {
                return None;
            }
            let scaling = named(node, "scaling");
            let value_axis = is_element(node, CHART_NS, "valAx");
            let log_base = match scaling.and_then(|scale| named(scale, "logBase")) {
                None => None,
                Some(log) if value_axis => Some(
                    bounded_number(log.attribute("val")?)
                        .filter(|number| (2.0..=1000.0).contains(number))?,
                ),
                Some(_) => return None,
            };
            let reversed = match scaling.and_then(|scale| value(scale, "orientation")) {
                None | Some("minMax") => false,
                Some("maxMin") => true,
                _ => return None,
            };
            if value_axis {
                let mut numeric = NumericAxis {
                    min: None,
                    max: None,
                    log_base,
                    reversed,
                    visible: !matches!(value(node, "delete"), Some("1" | "true")),
                    id: value(node, "axId").map(str::to_owned),
                };
                if let Some(scale) = scaling {
                    for (key, bound) in [("min", &mut numeric.min), ("max", &mut numeric.max)] {
                        if let Some(limit) = named(scale, key) {
                            *bound = Some(bounded_number(limit.attribute("val")?)?);
                        }
                    }
                }
                if Some(node) == x_axis {
                    options.scatter_x = Some(numeric);
                    continue;
                }
                if std::mem::replace(&mut y, true) {
                    return None;
                }
                options.value_reversed = numeric.reversed;
                options.value_id = numeric.id;
                options.visible = numeric.visible;
                options.min = numeric.min;
                options.max = numeric.max;
                options.log_base = numeric.log_base;
                options.position = AxisPosition::read(node);
                if matches!(kind, Kind::Surface) {
                    let mut units = node
                        .children()
                        .filter(|&entry| is_element(entry, CHART_NS, "majorUnit"));
                    if let Some(unit) = units.next() {
                        options.surface_major_unit = Some(
                            bounded_number(unit.attribute("val")?).filter(|unit| *unit > 0.0)?,
                        );
                        if units.next().is_some() {
                            return None;
                        }
                    }
                }
            }
            if is_element(node, CHART_NS, "catAx") || date_axis {
                if std::mem::replace(&mut category, true) {
                    return None;
                }
                if scaling.is_some_and(|scale| {
                    named(scale, "min").is_some() || named(scale, "max").is_some()
                }) {
                    return None;
                }
                options.categories_reversed = reversed;
                options.categories_visible = !flag(node, "delete", false)?;
                if date_axis {
                    options.date_categories = true;
                    options.explicit_day_axis = unique_child(node, "baseTimeUnit")?
                        .is_some_and(|unit| matches!(unit.attribute("val"), None | Some("days")));
                    options.date_format = named(node, "numFmt")
                        .and_then(|format| format.attribute("formatCode"))
                        .and_then(|format| number_formats::parse(0, Some(format)));
                }
                options.cross = if let Some(cross) = named(node, "crossesAt") {
                    Cross::At(bounded_number(cross.attribute("val")?)?)
                } else {
                    match value(node, "crosses") {
                        None | Some("autoZero") => Cross::Zero,
                        Some("min") => Cross::Min,
                        Some("max") => Cross::Max,
                        _ => return None,
                    }
                };
            }
            if is_element(node, CHART_NS, "serAx") && allow_series_axis {
                if std::mem::replace(&mut series, true) {
                    return None;
                }
                options.series_reversed = reversed;
                options.series_visible = !flag(node, "delete", false)?;
            }
        }
        if !references.is_empty()
            && !(y
                && (category != options.scatter_x.is_some())
                && (references.len() == 2 || series))
        {
            return None;
        }
        if matches!(kind, Kind::Bubble(_)) && options.scatter_x.is_none() && !references.is_empty()
        {
            return None;
        }
        Some(options)
    }
}

impl Chart {
    fn read_plot(
        chart: Xml<'_, '_>,
        plot_area: Xml<'_, '_>,
        plot: Xml<'_, '_>,
        theme: &Theme,
        series_offset: usize,
        point_count: &mut usize,
    ) -> Result<Option<Self>, BoxError> {
        let plot_name = plot.tag_name().name();
        let three_dimensional = matches!(
            plot_name,
            "bar3DChart" | "line3DChart" | "area3DChart" | "pie3DChart" | "surface3DChart"
        );
        let kind = match plot_name {
            "barChart" | "bar3DChart" => match value(plot, "barDir") {
                Some("bar") => Kind::Bars,
                None | Some("col") => Kind::Columns,
                _ => return Ok(None),
            },
            "lineChart" | "line3DChart" => Kind::Lines,
            "areaChart" | "area3DChart" => Kind::Areas,
            "scatterChart" => match value(plot, "scatterStyle") {
                None | Some("marker" | "none") => Kind::Scatter {
                    lines: false,
                    markers: value(plot, "scatterStyle") != Some("none"),
                    smooth: false,
                },
                Some("line" | "smooth") => Kind::Scatter {
                    lines: true,
                    markers: false,
                    smooth: value(plot, "scatterStyle") == Some("smooth"),
                },
                Some("lineMarker" | "smoothMarker") => Kind::Scatter {
                    lines: true,
                    markers: true,
                    smooth: value(plot, "scatterStyle") == Some("smoothMarker"),
                },
                _ => return Ok(None),
            },
            "bubbleChart" => {
                let Some(style) = special::bubble_style(plot) else {
                    return Ok(None);
                };
                Kind::Bubble(style)
            }
            "stockChart" => Kind::Stock,
            "radarChart" => match value(plot, "radarStyle") {
                None | Some("standard") => Kind::Radar(RadarStyle::Standard),
                Some("marker") => Kind::Radar(RadarStyle::Marker),
                Some("filled") => Kind::Radar(RadarStyle::Filled),
                _ => return Ok(None),
            },
            "surfaceChart" | "surface3DChart" => Kind::Surface,
            "pieChart" | "pie3DChart" | "ofPieChart" => Kind::Pie,
            "doughnutChart" => Kind::Doughnut,
            _ => return Ok(None),
        };
        let grouping = match value(plot, "grouping") {
            None | Some("standard" | "clustered") => Grouping::Standard,
            Some("stacked") if kind.is_bar() || matches!(kind, Kind::Lines | Kind::Areas) => {
                Grouping::Stacked
            }
            Some("percentStacked")
                if kind.is_bar() || matches!(kind, Kind::Lines | Kind::Areas) =>
            {
                Grouping::PercentStacked
            }
            _ => return Ok(None),
        };
        let blanks = match value(chart, "dispBlanksAs") {
            None | Some("gap") => BlankDisplay::Gap,
            Some("span") => BlankDisplay::Span,
            Some("zero") => BlankDisplay::Zero,
            _ => return Ok(None),
        };
        let stroke = matches!(kind, Kind::Lines | Kind::Areas);
        let axes = if kind.is_radial() {
            Axes::default()
        } else if let Some(axes) = Axes::read(
            plot,
            plot_area,
            kind,
            three_dimensional || matches!(kind, Kind::Surface),
        ) {
            axes
        } else {
            return Ok(None);
        };
        if axes.log_base.is_some() && grouping == Grouping::PercentStacked {
            return Ok(None);
        }
        let geometry_zeros = blanks == BlankDisplay::Zero && stroke && axes.log_base.is_none();
        let date_1904 = match chart
            .parent()
            .and_then(|root| flag(root, "date1904", false))
        {
            Some(date_1904) => date_1904,
            None => return Ok(None),
        };
        let iso_date = if axes.date_categories {
            number_formats::parse(0, Some("yyyy-mm-dd"))
        } else {
            None
        };
        let Some(special) = special::Style::read(kind, plot, theme) else {
            return Ok(None);
        };
        let first_slice_degrees = if kind.is_radial() {
            match value(plot, "firstSliceAng").unwrap_or("0").parse::<u16>() {
                Ok(degrees @ 0..=360) => degrees,
                _ => return Ok(None),
            }
        } else {
            0
        };
        let hole_fraction = if matches!(kind, Kind::Doughnut) {
            match value(plot, "holeSize").unwrap_or("55").parse::<u8>() {
                Ok(percent @ 10..=90) => f64::from(percent) / 100.0,
                _ => return Ok(None),
            }
        } else {
            0.0
        };
        let mut categories = BTreeMap::new();
        let mut days = axes.explicit_day_axis.then(BTreeMap::new);
        let mut series = Vec::new();
        let mut sources: Vec<_> = plot
            .children()
            .filter(|&node| is_element(node, CHART_NS, "ser"))
            .take(if plot_name == "ofPieChart" {
                1
            } else {
                MAX_SERIES + 1
            })
            .collect();
        if sources.len() > MAX_SERIES {
            return Err("A chart exceeds 24 series.".into());
        }
        if matches!(kind, Kind::Stock) && sources.iter().any(|&node| named(node, "order").is_some())
        {
            let mut ordered: BTreeMap<u32, _> = BTreeMap::new();
            for node in sources {
                let Some(order) = value(node, "order").and_then(|raw| raw.parse().ok()) else {
                    return Ok(None);
                };
                if ordered.insert(order, node).is_some() {
                    return Ok(None);
                }
            }
            sources = ordered.into_values().collect();
        }
        for node in sources {
            if series_offset + series.len() == MAX_SERIES {
                return Err("A chart exceeds 24 series.".into());
            }
            let saved = match named(node, if kind.is_xy() { "yVal" } else { "val" }) {
                Some(values) => points(values, bounded_number)?,
                None if matches!(kind, Kind::Stock | Kind::Surface) => return Ok(None),
                None => continue,
            };
            if (stroke && blanks != BlankDisplay::Gap
                || matches!(kind, Kind::Stock | Kind::Surface | Kind::Bubble(_)))
                && saved.invalid
            {
                return Ok(None);
            }
            let extent = saved.extent;
            let mut values = saved.values;
            if axes.log_base.is_some() {
                values.retain(|_, value| *value > 0.0);
            }
            let mut x_values = BTreeMap::new();
            let mut bubble_sizes = BTreeMap::new();
            if kind.is_xy() {
                let Some(horizontal) = named(node, "xVal") else {
                    return Ok(None);
                };
                let horizontal = points(horizontal, bounded_number)?;
                if matches!(kind, Kind::Bubble(_)) && horizontal.invalid {
                    return Ok(None);
                }
                x_values = horizontal.values;
                if axes
                    .scatter_x
                    .as_ref()
                    .is_some_and(|axis| axis.log_base.is_some())
                {
                    x_values.retain(|_, value| *value > 0.0);
                }
                values.retain(|index, _| x_values.contains_key(index));
                if let Kind::Bubble(style) = kind {
                    bubble_sizes = if let Some(sizes) = named(node, "bubbleSize") {
                        let sizes = points(sizes, bounded_number)?;
                        if sizes.invalid {
                            return Ok(None);
                        }
                        sizes.values
                    } else {
                        values.keys().map(|&index| (index, 1.0)).collect()
                    };
                    values.retain(|index, _| {
                        bubble_sizes
                            .get(index)
                            .is_some_and(|size| *size > 0.0 || (*size < 0.0 && style.show_negative))
                    });
                    bubble_sizes.retain(|index, _| values.contains_key(index));
                }
                x_values.retain(|index, _| values.contains_key(index));
            }
            if values.is_empty() && (!geometry_zeros || extent == 0) {
                if matches!(kind, Kind::Stock | Kind::Surface) {
                    return Ok(None);
                }
                continue;
            }
            *point_count += if geometry_zeros { extent } else { values.len() };
            if *point_count > MAX_POINTS {
                if geometry_zeros {
                    return Ok(None);
                }
                return Err("A chart exceeds 4096 saved data points.".into());
            }
            if let Some(labels) = named(node, "cat") {
                if let Some(calendar) = &mut days {
                    if named(labels, "numLit").is_some() || named(labels, "numRef").is_some() {
                        let dates = points(labels, |raw| {
                            let value = bounded_number(raw)?;
                            ((0.0..=2_958_465.0).contains(&value) && value.fract() == 0.0)
                                .then_some(value as u32)
                        })?;
                        if dates.invalid
                            || dates.values.iter().any(|(&index, &date)| {
                                calendar.insert(index, date).is_some_and(|old| old != date)
                            })
                        {
                            days = None;
                        }
                    } else {
                        days = None;
                    }
                }
                let saved = points(labels, |text| {
                    let formatted = axes
                        .date_format
                        .as_ref()
                        .or(iso_date.as_ref())
                        .and_then(|format| format.render(text, date_1904));
                    Some(formatted.unwrap_or_else(|| text.chars().take(256).collect()))
                })?;
                let shared_grid = matches!(kind, Kind::Stock | Kind::Surface | Kind::Radar(_));
                if shared_grid && saved.invalid {
                    return Ok(None);
                }
                for (index, label) in saved.values {
                    if shared_grid && categories.get(&index).is_some_and(|old| old != &label) {
                        return Ok(None);
                    }
                    categories.entry(index).or_insert(label);
                }
            }
            let name = series_name(node, series_offset + series.len());
            let properties = named(node, "spPr");
            let solid_shape = kind.is_bar() || kind.is_radial();
            let color = properties
                .and_then(|node| {
                    if solid_shape {
                        shape_fill(node, theme)
                    } else {
                        theme.solid_at(node)
                    }
                })
                .unwrap_or_else(|| theme.accent(series_offset + series.len()));
            let outline = properties
                .filter(|_| solid_shape)
                .and_then(|node| Outline::read(node, theme));
            let hide_markers =
                named(node, "marker").and_then(|marker| value(marker, "symbol")) == Some("none");
            let smooth_owner = [node, plot]
                .into_iter()
                .find(|&node| named(node, "smooth").is_some());
            let smooth = if let Some(owner) = smooth_owner {
                let Some(value) = flag(owner, "smooth", false) else {
                    return Ok(None);
                };
                Some(value)
            } else {
                None
            };
            let mut point_colors = BTreeMap::new();
            let mut point_outlines = BTreeMap::new();
            for point in node
                .children()
                .filter(|&point| is_element(point, CHART_NS, "dPt"))
            {
                let Some(index) = value(point, "idx").and_then(|index| index.parse::<usize>().ok())
                else {
                    continue;
                };
                if values.contains_key(&index) {
                    let properties = named(point, "spPr");
                    if let Some(color) = properties.and_then(|node| {
                        if solid_shape {
                            shape_fill(node, theme)
                        } else {
                            theme.solid_at(node)
                        }
                    }) {
                        if point_colors.insert(index, color).is_some() {
                            return Err("A chart includes conflicting point colors.".into());
                        }
                    }
                    if let Some(outline) = properties
                        .filter(|_| solid_shape)
                        .and_then(|node| Outline::read(node, theme))
                    {
                        if point_outlines.insert(index, outline).is_some() {
                            return Err("A chart includes conflicting point outlines.".into());
                        }
                    }
                }
            }
            let depth_style = three_dimensional
                .then(|| depth::SeriesStyle::read(node, kind, &values))
                .flatten();
            series.push(Series {
                name,
                color,
                values,
                x_values,
                bubble_sizes,
                hide_markers,
                smooth,
                extent,
                point_colors,
                outline,
                point_outlines,
                depth_style,
            });
        }
        if series.is_empty()
            || (matches!(kind, Kind::Pie) && series.len() != 1)
            || (matches!(kind, Kind::Stock) && !(3..=4).contains(&series.len()))
        {
            return Ok(None);
        }
        let count = series
            .iter()
            .map(|series| series.extent)
            .chain(categories.last_key_value().map(|(&index, _)| index + 1))
            .max()
            .unwrap_or(1);
        let title = chart_title(chart);
        Ok(Some(Self {
            kind,
            grouping,
            blanks,
            axes,
            title,
            legend: named(chart, "legend").is_some(),
            categories,
            date_days: if three_dimensional {
                None
            } else {
                days.and_then(|dates| DayGrid::new(dates, count))
            },
            count,
            series,
            series_offset,
            first_slice_degrees,
            hole_fraction,
            source_projection: match plot_name {
                "surface3DChart" => Some("flat-top"),
                "ofPieChart" => Some("single-pie"),
                _ if three_dimensional => Some("flat-3d"),
                _ => None,
            },
            depth_view: three_dimensional
                .then(|| depth::View::read(chart, plot, kind))
                .flatten(),
            pie_split: (plot_name == "ofPieChart")
                .then(|| split_pie::Spec::read(plot, theme))
                .flatten(),
            special,
        }))
    }

    fn category(&self, index: usize) -> String {
        self.categories
            .get(&index)
            .cloned()
            .unwrap_or_else(|| (index + 1).to_string())
    }

    fn data_title(
        &self,
        out: &mut String,
        series: &Series,
        index: usize,
        value: f64,
    ) -> std::fmt::Result {
        out.push_str("<title>");
        escaped(out, &series.name);
        out.push_str(" – ");
        escaped(out, &self.category(index));
        write!(out, ": {value}</title>")
    }
}

struct SavedPoints<T> {
    values: BTreeMap<usize, T>,
    extent: usize,
    invalid: bool,
}

fn points<T>(
    reference: Xml<'_, '_>,
    parse: impl Fn(&str) -> Option<T>,
) -> Result<SavedPoints<T>, BoxError> {
    let mut saved = SavedPoints {
        values: BTreeMap::new(),
        extent: 0,
        invalid: false,
    };
    // Only direct cache points count. Formula references, extension data, and
    // multilevel category trees are not mistaken for independent observations.
    let cache = reference.children().find_map(|node| {
        if is_element(node, CHART_NS, "numLit") || is_element(node, CHART_NS, "strLit") {
            Some(node)
        } else if is_element(node, CHART_NS, "numRef") {
            named(node, "numCache")
        } else if is_element(node, CHART_NS, "strRef") {
            named(node, "strCache")
        } else {
            None
        }
    });
    let Some(cache) = cache else {
        return Ok(saved);
    };
    let declared = named(cache, "ptCount")
        .map(|node| {
            node.attribute("val")
                .ok_or("A chart cache point count is missing.")?
                .parse::<usize>()
                .map_err(BoxError::from)
        })
        .transpose()?;
    if declared.is_some_and(|count| count > MAX_POINTS) {
        return Err("A chart cache point count exceeds the supported data range.".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    for point in cache
        .children()
        .filter(|&node| is_element(node, CHART_NS, "pt"))
    {
        let index: usize = point
            .attribute("idx")
            .ok_or("A chart cache point has no index.")?
            .parse()?;
        if index >= MAX_POINTS {
            return Err("A chart cache point exceeds the supported data range.".into());
        }
        if !seen.insert(index) {
            return Err("A chart cache contains a duplicate point index.".into());
        }
        if declared.is_some_and(|count| index >= count) {
            saved.invalid = true;
        }
        saved.extent = saved.extent.max(index + 1);
        if let Some(text) = named(point, "v").and_then(|node| node.text()) {
            if let Some(value) = parse(text) {
                saved.values.insert(index, value);
            } else if !text.trim().is_empty() {
                saved.invalid = true;
            }
        }
    }
    saved.extent = saved.extent.max(declared.unwrap_or(0));
    Ok(saved)
}

fn chart_title(chart: Xml<'_, '_>) -> String {
    let Some(title) = named(chart, "title") else {
        return String::new();
    };
    title
        .descendants()
        .filter(|&node| is_element(node, DRAWING_NS, "t"))
        .filter_map(|node| node.text())
        .flat_map(str::chars)
        .take(256)
        .collect()
}

fn series_name(series: Xml<'_, '_>, index: usize) -> String {
    named(series, "tx")
        .and_then(|title| {
            title
                .descendants()
                .find(|&node| is_element(node, CHART_NS, "v"))
        })
        .and_then(|node| node.text())
        .map_or_else(
            || format!("Series {}", index + 1),
            |text| text.chars().take(256).collect(),
        )
}

pub(crate) struct CachedChart {
    pub title: String,
    pub series: Vec<Vec<Vec<String>>>,
}

pub(crate) fn cached_text(xml: &str) -> Result<CachedChart, BoxError> {
    let doc = parse_xml(xml)?;
    let root = doc.root_element();
    if !is_element(root, CHART_NS, "chartSpace") {
        return Err("The resolved chart part is not a DrawingML chart.".into());
    }
    let Some(chart) = named(root, "chart") else {
        return Ok(CachedChart {
            title: String::new(),
            series: Vec::new(),
        });
    };
    let title = chart_title(chart);
    let mut series = Vec::new();
    if let Some(plot_area) = named(chart, "plotArea") {
        for source in chart_plots(plot_area).flat_map(|plot| {
            plot.children()
                .filter(|&node| is_element(node, CHART_NS, "ser"))
        }) {
            if series.len() == MAX_SERIES {
                return Err("A chart exceeds 24 series.".into());
            }
            let saved = |tag| {
                named(source, tag)
                    .map(|reference| {
                        points(reference, |text| {
                            Some(text.chars().take(256).collect::<String>())
                        })
                    })
                    .transpose()
                    .map(|saved| saved.map(|saved| saved.values).unwrap_or_default())
            };
            let (keys, labels) = if named(source, "xVal").is_some() {
                (saved("xVal")?, "X")
            } else {
                (saved("cat")?, "Category")
            };
            let values = if named(source, "yVal").is_some() {
                saved("yVal")?
            } else {
                saved("val")?
            };
            let sizes = saved("bubbleSize")?;
            if values.is_empty() && keys.is_empty() && sizes.is_empty() {
                continue;
            }
            let mut headers = vec![labels.into(), series_name(source, series.len())];
            if !sizes.is_empty() {
                headers.push("Size".into());
            }
            let indices = keys
                .keys()
                .chain(values.keys())
                .chain(sizes.keys())
                .copied()
                .collect::<std::collections::BTreeSet<_>>();
            let mut rows = vec![headers];
            for index in indices {
                let mut row = vec![
                    keys.get(&index)
                        .cloned()
                        .unwrap_or_else(|| (index + 1).to_string()),
                    values.get(&index).cloned().unwrap_or_default(),
                ];
                if !sizes.is_empty() {
                    row.push(sizes.get(&index).cloned().unwrap_or_default());
                }
                rows.push(row);
            }
            series.push(rows);
        }
    }
    Ok(CachedChart { title, series })
}

pub(super) fn render(
    out: &mut String,
    xml: &str,
    frame: Frame,
    theme: &Theme,
) -> Result<bool, BoxError> {
    if frame.width < 24.0 || frame.height < 24.0 {
        return Ok(false);
    }
    let doc = parse_xml(xml)?;
    let root = doc.root_element();
    if !is_element(root, CHART_NS, "chartSpace") {
        return Err("The resolved chart part is not a DrawingML chart.".into());
    }
    let Some(chart) = named(root, "chart") else {
        return Ok(false);
    };
    let Some(mut charts) = read_plots(chart, theme)? else {
        return Ok(false);
    };
    let Some(Projection {
        primary,
        axes,
        geometries,
    }) = prepare_plots(&mut charts)
    else {
        return Ok(false);
    };
    let chart = &charts[primary];
    let mut area = Area::for_chart(frame, chart);
    if let Some(&secondary) = axes.get(1) {
        let secondary = &charts[secondary];
        if (secondary.axes.visible && matches!(secondary.kind, Kind::Bars))
            || secondary
                .axes
                .scatter_x
                .as_ref()
                .is_some_and(|axis| axis.visible)
        {
            let margin = frame.height * 0.12;
            area.top += margin;
            area.height -= margin;
        }
        if secondary.axes.visible && !matches!(secondary.kind, Kind::Bars) {
            area.width -= frame.width * 0.12;
        }
    }
    let surface = if let (special::Style::Surface(style), Some(geometry)) =
        (&chart.special, &geometries[primary])
    {
        let Some(surface) =
            special::SurfacePlan::new(chart, &mut area, frame, geometry, style, theme)
        else {
            return Ok(false);
        };
        Some((style, surface))
    } else {
        None
    };
    let depth = (charts.len() == 1)
        .then(|| depth::Plan::new(chart, area, geometries[primary].as_ref(), surface.as_ref()))
        .flatten();
    let pie_split = (charts.len() == 1)
        .then(|| split_pie::Plan::new(chart, area))
        .flatten();
    let (w, h) = (frame.width, frame.height);
    let fill = named(root, "spPr")
        .and_then(|node| theme.solid_at(node))
        .unwrap_or_else(|| Paint::solid("FFFFFF"));
    out.push_str(r#"<g data-docredock-kind="chart""#);
    if charts.iter().any(|plot| plot.axes.date_categories) {
        let spacing = if chart.date_days.is_some() {
            "day"
        } else {
            "category"
        };
        write!(out, r#" data-chart-date-spacing="{spacing}""#)?;
    }
    if let Some(depth) = &depth {
        write!(
            out,
            r#" data-chart-projection="{}"><desc>Projected from the saved 3-D chart view.</desc>"#,
            depth.projection()
        )?;
    } else if let Some(split) = &pie_split {
        write!(out, r#" data-chart-projection="{}">"#, split.projection())?;
    } else if let Some(projection) = charts.iter().find_map(|plot| plot.source_projection) {
        write!(out, r#" data-chart-projection="{projection}">"#)?;
        let note = match projection {
            "flat-top" => "The 3-D surface is projected as a top-view contour.",
            "single-pie" => "The saved slices are combined in one pie.",
            _ => "The 3-D chart is projected onto a flat plane.",
        };
        write!(out, "<desc>{note}</desc>")?;
    } else {
        out.push('>');
    }
    write!(
        out,
        r##"<rect width="{w:.3}" height="{h:.3}" {} stroke="#C9CBD1" stroke-width="0.750" />"##,
        fill.attributes("fill")
    )?;
    if !chart.title.is_empty() {
        label(out, w / 2.0, area.top * 0.65, "middle", 14.0, &chart.title)?;
    }
    if let Some(depth) = depth {
        depth.draw(
            out,
            chart,
            geometries[primary].as_ref(),
            surface.as_ref(),
            theme,
        )?;
        if chart.legend {
            if let Some((_, plan)) = &surface {
                special::surface_legend(out, area, plan)?;
            } else {
                legend(out, &charts, frame, theme)?;
            }
        }
        out.push_str("</g>");
        return Ok(true);
    }
    if let Some((style, surface)) = surface {
        special::surface(out, chart, area, style, &surface)?;
        out.push_str("</g>");
        return Ok(true);
    }
    if let Some(split) = pie_split {
        split.draw(out, chart, theme)?;
        if chart.legend {
            legend(out, &charts, frame, theme)?;
        }
        out.push_str("</g>");
        return Ok(true);
    }
    if let (Kind::Radar(style), Some(geometry)) = (chart.kind, &geometries[primary]) {
        special::radar(out, chart, area, geometry, style)?;
        if chart.legend {
            legend(out, &charts, frame, theme)?;
        }
        out.push_str("</g>");
        return Ok(true);
    }
    radial_plots(out, &charts, area, theme)?;
    if let Some(projected) = &geometries[primary] {
        cartesian_axes(out, chart, area, projected)?;
    }
    if let Some(&secondary) = axes.get(1) {
        if let Some(projected) = &geometries[secondary] {
            if charts[secondary].axes.visible {
                secondary_axis(out, &charts[secondary], area, projected)?;
            }
            if let Some(horizontal) = projected.horizontal.filter(|axis| axis.visible) {
                scatter_x_axis(out, area, horizontal, true)?;
            }
        }
    }
    // Place lines over bars even when a producer lists them first.
    for bars_under_strokes in [true, false] {
        for (plot, projected) in charts.iter().zip(&geometries) {
            if plot.kind.is_bar() == bars_under_strokes {
                if let Some(projected) = projected {
                    cartesian_series(out, plot, area, projected)?;
                }
            }
        }
    }
    if chart.legend {
        legend(out, &charts, frame, theme)?;
    }
    out.push_str("</g>");
    Ok(true)
}

fn read_plots(chart: Xml<'_, '_>, theme: &Theme) -> Result<Option<Vec<Chart>>, BoxError> {
    let Some(area) = named(chart, "plotArea") else {
        return Ok(None);
    };
    let mut charts = Vec::new();
    let (mut series_offset, mut point_count) = (0, 0);
    for plot in chart_plots(area) {
        let Some(group) =
            Chart::read_plot(chart, area, plot, theme, series_offset, &mut point_count)?
        else {
            return Ok(None);
        };
        series_offset += group.series.len();
        charts.push(group);
    }
    Ok((!charts.is_empty()).then_some(charts))
}

fn chart_plots<'a, 'input>(area: Xml<'a, 'input>) -> impl Iterator<Item = Xml<'a, 'input>> {
    area.children().filter(|node| {
        node.is_element()
            && node
                .tag_name()
                .namespace()
                .is_some_and(|ns| CHART_NS.contains(&ns))
            && node.tag_name().name().ends_with("Chart")
    })
}

struct Projection {
    primary: usize,
    axes: Vec<usize>,
    geometries: Vec<Option<ChartGeometry>>,
}

fn prepare_plots(charts: &mut [Chart]) -> Option<Projection> {
    if charts.len() > 1
        && charts
            .iter()
            .any(|chart| matches!(chart.kind, Kind::Bubble(_) | Kind::Radar(_) | Kind::Surface))
    {
        return None;
    }
    if charts.iter().any(|chart| {
        matches!(chart.kind, Kind::Radar(_))
            && (chart.count < 3 || chart.count.saturating_mul(chart.series.len()) > MAX_POINTS)
    }) {
        return None;
    }
    let primary = charts
        .iter()
        .enumerate()
        .filter(|(_, chart)| !chart.kind.is_radial())
        .min_by_key(|(_, chart)| {
            let secondary_side = matches!(
                chart.axes.position,
                Some(AxisPosition::Right | AxisPosition::Top)
            );
            (
                chart.kind.is_xy(),
                secondary_side,
                !matches!(chart.kind, Kind::Bars),
            )
        })
        .map(|(index, _)| index)
        .unwrap_or(0);
    let radial_count = charts.iter().filter(|chart| chart.kind.is_radial()).count();
    if radial_count > 1 && radial_count != charts.len() {
        return None;
    }
    let mut axes: Vec<usize> = Vec::new();
    let mut bindings = vec![None; charts.len()];
    let mut categories = BTreeMap::new();
    let mut count = 0;
    // Validate the categorical grid independently of the numeric axis grouping.
    for index in std::iter::once(primary).chain((0..charts.len()).filter(|index| *index != primary))
    {
        let chart = &charts[index];
        if chart.kind.is_radial() {
            continue;
        }
        if chart.kind.is_xy() {
            if matches!(charts[primary].kind, Kind::Bars) {
                return None;
            }
        } else {
            if chart.axes.categories_reversed != charts[primary].axes.categories_reversed {
                return None;
            }
            for (&ordinal, category) in &chart.categories {
                let entry = categories.entry(ordinal).or_insert(category);
                if *entry != category {
                    return None;
                }
            }
            count = count.max(chart.count);
        }
        let binding = axes
            .iter()
            .position(|&other| charts[other].axes.value_id == chart.axes.value_id)
            .unwrap_or(axes.len());
        if binding == axes.len() {
            if axes.len() == 2 || (binding == 1 && chart.axes.value_id.is_none()) {
                return None;
            }
            axes.push(index);
        } else {
            let owner = &charts[axes[binding]];
            if matches!(owner.kind, Kind::Bars) != matches!(chart.kind, Kind::Bars)
                || (owner.grouping == Grouping::PercentStacked)
                    != (chart.grouping == Grouping::PercentStacked)
            {
                return None;
            }
        }
        bindings[index] = Some(binding);
    }

    let categories: BTreeMap<_, _> = categories
        .into_iter()
        .map(|(i, label)| (i, label.clone()))
        .collect();
    let use_days = charts[primary].date_days.is_some()
        && charts
            .iter()
            .all(|chart| chart.kind.is_radial() || chart.date_days == charts[primary].date_days);
    let categories_reversed = charts[primary].axes.categories_reversed;
    for chart in charts.iter_mut().filter(|chart| !chart.kind.is_radial()) {
        if !use_days {
            chart.date_days = None;
        }
        if count > 0 {
            chart.count = count;
        }
        if chart.kind.is_xy() {
            if chart.axes.scatter_x.is_none() {
                chart.axes.categories_reversed = categories_reversed;
            }
        } else {
            chart.categories.clone_from(&categories);
        }
    }
    let mut geometries: Vec<_> = charts
        .iter()
        .map(|chart| (!chart.kind.is_radial()).then(|| ChartGeometry::unscaled(chart)))
        .collect();
    let mut extents = [(f64::INFINITY, f64::NEG_INFINITY); 2];
    let mut horizontal_extents = BTreeMap::<Option<&str>, (f64, f64)>::new();
    for chart in charts.iter().filter(|chart| chart.kind.is_xy()) {
        if chart.axes.scatter_x.is_some() || count == 0 {
            let axis = chart.axes.scatter_x.as_ref();
            let id = axis.and_then(|axis| axis.id.as_deref());
            let logarithmic = axis.is_some_and(|axis| axis.log_base.is_some());
            let extent = horizontal_extents.entry(id).or_insert(if logarithmic {
                (f64::INFINITY, f64::NEG_INFINITY)
            } else {
                (0.0, 0.0)
            });
            if !logarithmic && matches!(chart.kind, Kind::Bubble(_)) {
                *extent = special::bubble_room(
                    chart
                        .series
                        .iter()
                        .flat_map(|series| series.x_values.values().copied()),
                )?;
                continue;
            }
            for x in chart
                .series
                .iter()
                .flat_map(|series| series.x_values.values())
            {
                extent.0 = extent.0.min(*x);
                extent.1 = extent.1.max(*x);
            }
        }
    }
    for (geometry, binding) in geometries.iter().zip(&bindings) {
        if let (Some(geometry), Some(binding)) = (geometry, binding) {
            let (low, high) = &mut extents[*binding];
            *low = low.min(geometry.min);
            *high = high.max(geometry.max);
        }
    }
    for ((chart, geometry), binding) in charts.iter().zip(&mut geometries).zip(bindings) {
        if let (Some(geometry), Some(binding)) = (geometry, binding) {
            let (low, high) = extents[binding];
            geometry.set_scale(&chart.axes, low, high)?;
            if chart.kind.is_xy() && (chart.axes.scatter_x.is_some() || count == 0) {
                let axis = chart.axes.scatter_x.as_ref();
                let (low, high) = horizontal_extents[&axis.and_then(|axis| axis.id.as_deref())];
                let log_base = axis.and_then(|axis| axis.log_base);
                let (min, max) = scale_bounds(
                    axis.and_then(|axis| axis.min),
                    axis.and_then(|axis| axis.max),
                    low,
                    high,
                    log_base,
                )?;
                geometry.horizontal = Some(HorizontalScale {
                    min,
                    max,
                    log_base,
                    reversed: axis.is_some_and(|axis| axis.reversed),
                    visible: axis.is_none_or(|axis| axis.visible),
                });
            }
        }
    }
    Some(Projection {
        primary,
        axes,
        geometries,
    })
}

#[derive(Clone, Copy)]
struct Area {
    left: f64,
    top: f64,
    width: f64,
    height: f64,
}

impl Area {
    fn for_chart(frame: Frame, chart: &Chart) -> Self {
        let left = frame.width
            * if matches!(chart.kind, Kind::Bars) {
                0.24
            } else {
                0.15
            };
        let top = frame.height * if chart.title.is_empty() { 0.10 } else { 0.22 };
        let right = frame.width * 0.94;
        let bottom = frame.height * if chart.legend { 0.75 } else { 0.85 };
        Self {
            left,
            top,
            width: right - left,
            height: bottom - top,
        }
    }

    fn right(self) -> f64 {
        self.left + self.width
    }

    fn bottom(self) -> f64 {
        self.top + self.height
    }
}

#[derive(Clone, Copy)]
struct PlotPoint {
    index: usize,
    raw: Option<f64>,
    from: f64,
    to: f64,
}

struct ChartGeometry {
    min: f64,
    max: f64,
    cross: f64,
    log_base: Option<f64>,
    horizontal: Option<HorizontalScale>,
    points: Vec<Vec<PlotPoint>>,
}

#[derive(Clone, Copy)]
struct HorizontalScale {
    min: f64,
    max: f64,
    log_base: Option<f64>,
    reversed: bool,
    visible: bool,
}

impl HorizontalScale {
    fn fraction(self, value: f64) -> f64 {
        scale_position(self.min, self.max, self.log_base, value, self.reversed)
    }
}

impl ChartGeometry {
    fn unscaled(chart: &Chart) -> Self {
        let extent = chart
            .series
            .iter()
            .map(|series| series.extent)
            .max()
            .unwrap_or(chart.count);
        let mut denominator = vec![[0.0_f64; 2]; extent];
        let stacked = chart.grouping != Grouping::Standard;
        let percent = chart.grouping == Grouping::PercentStacked;
        // Bars keep positive and negative stacks separate. Lines and areas are
        // cumulative, with the sum of absolute inputs as the percent basis.
        let side = |value: f64| usize::from(chart.kind.is_bar() && value < 0.0);
        if percent {
            for series in &chart.series {
                for (&index, &value) in &series.values {
                    denominator[index][side(value)] += value.abs();
                }
            }
        }
        let mut totals = vec![[0.0_f64; 2]; extent];
        let logarithmic = chart.axes.log_base.is_some();
        let mut low = if logarithmic { f64::INFINITY } else { 0.0 };
        let mut high = 0.0_f64;
        // Input values are capped at 1e100; the 24 series limit keeps each sum finite.
        let points = chart
            .series
            .iter()
            .map(|series| {
                let mut add = |index: usize, raw: Option<f64>| {
                    let value = raw.unwrap_or(0.0);
                    let side = side(value);
                    let total = denominator[index][side];
                    let amount = if !percent {
                        value
                    } else if total > 0.0 {
                        value / total
                    } else {
                        0.0
                    };
                    let running = &mut totals[index][side];
                    let from = *running;
                    let to = from + amount;
                    if stacked {
                        *running = to;
                    }
                    if logarithmic {
                        low = low.min(to);
                        if from > 0.0 {
                            low = low.min(from);
                        }
                    } else {
                        low = low.min(to).min(from);
                    }
                    high = high.max(to).max(from);
                    PlotPoint {
                        index,
                        raw,
                        from,
                        to,
                    }
                };
                if !logarithmic
                    && chart.blanks == BlankDisplay::Zero
                    && matches!(chart.kind, Kind::Lines | Kind::Areas)
                {
                    (0..series.extent)
                        .map(|index| add(index, series.values.get(&index).copied()))
                        .collect()
                } else {
                    series
                        .values
                        .iter()
                        .map(|(&index, &raw)| add(index, Some(raw)))
                        .collect()
                }
            })
            .collect::<Vec<_>>();
        let values = || {
            chart
                .series
                .iter()
                .flat_map(|series| series.values.values().copied())
        };
        let (low, high) = if logarithmic {
            (low, high)
        } else if matches!(chart.kind, Kind::Bubble(_)) {
            special::bubble_room(values()).unwrap_or((low, high))
        } else if matches!(chart.kind, Kind::Stock) {
            special::stock_room(values()).unwrap_or((low, high))
        } else {
            (low, high)
        };
        Self {
            min: low,
            max: high,
            cross: 0.0,
            log_base: None,
            horizontal: None,
            points,
        }
    }

    fn set_scale(&mut self, axes: &Axes, low: f64, high: f64) -> Option<()> {
        let (min, max) = scale_bounds(axes.min, axes.max, low, high, axes.log_base)?;
        self.cross = match axes.cross {
            Cross::Zero => 0.0,
            Cross::Min => min,
            Cross::Max => max,
            Cross::At(at) => at,
        }
        .clamp(min, max);
        self.min = min;
        self.max = max;
        self.log_base = axes.log_base;
        Some(())
    }

    fn normalize(&self, reversed: bool, value: f64) -> f64 {
        scale_position(self.min, self.max, self.log_base, value, reversed)
    }

    fn value_at(&self, fraction: f64) -> f64 {
        if self.log_base.is_some() {
            (self.min.ln() + (self.max.ln() - self.min.ln()) * fraction).exp()
        } else {
            self.min + (self.max - self.min) * fraction
        }
    }

    fn ticks(&self, chart: &Chart) -> Vec<(f64, String)> {
        scale_ticks(self.min, self.max, self.log_base, chart.axes.value_reversed)
            .into_iter()
            .map(|(position, value)| (position, tick_label(chart, value)))
            .collect()
    }
}

fn tick_label(chart: &Chart, value: f64) -> String {
    if chart.grouping == Grouping::PercentStacked {
        format!("{}%", format_tick(value * 100.0))
    } else {
        format_tick(value)
    }
}

fn scale_position(min: f64, max: f64, log: Option<f64>, value: f64, reversed: bool) -> f64 {
    let fraction = if log.is_none() {
        (value - min) / (max - min)
    } else if value <= 0.0 {
        0.0
    } else {
        (value.ln() - min.ln()) / (max.ln() - min.ln())
    };
    if reversed {
        1.0 - fraction
    } else {
        fraction
    }
}

fn scale_ticks(min: f64, max: f64, log: Option<f64>, reversed: bool) -> Vec<(f64, f64)> {
    let Some(base) = log else {
        return (0..=4)
            .map(|tick| {
                let position = f64::from(tick) / 4.0;
                let share = if reversed { 1.0 - position } else { position };
                (position, min + (max - min) * share)
            })
            .collect();
    };
    let steps = (((max.ln() - min.ln()) / base.ln()) + 1.0e-10).floor() as usize;
    let stride = steps.div_ceil(12).max(1);
    let mut ticks = Vec::with_capacity(14);
    for index in (0..=steps).step_by(stride) {
        let value = if index == 0 {
            min
        } else {
            (min.ln() + index as f64 * base.ln()).exp().min(max)
        };
        ticks.push((
            scale_position(min, max, log, value, reversed).clamp(0.0, 1.0),
            value,
        ));
    }
    if ticks.len() == 1 {
        ticks.push((if reversed { 0.0 } else { 1.0 }, max));
    }
    if reversed {
        ticks.reverse();
    }
    ticks
}

fn scale_bounds(
    min: Option<f64>,
    max: Option<f64>,
    low: f64,
    high: f64,
    log: Option<f64>,
) -> Option<(f64, f64)> {
    let Some(base) = log else {
        return bounds(min, max, low, high);
    };
    if !(low > 0.0 && low.is_finite() && high >= low) {
        return None;
    }
    let min = min.filter(|value| *value > 0.0);
    let max = max.filter(|value| *value > 0.0);
    let mut left = min.unwrap_or_else(|| base.powf((low.log(base) + 1.0e-10).floor()));
    let mut right = max.unwrap_or_else(|| base.powf((high.log(base) - 1.0e-10).ceil()));
    if right <= left {
        match (min, max) {
            (Some(_), Some(_)) => return None,
            (None, Some(_)) => left = right / base,
            (_, None) => right = left * base,
        }
    }
    let span = right.ln() - left.ln();
    (left > 0.0 && right.is_finite() && span >= 1.0e-9).then_some((left, right))
}

fn bounds(minimum: Option<f64>, maximum: Option<f64>, low: f64, high: f64) -> Option<(f64, f64)> {
    let min = minimum.unwrap_or(low);
    let max = maximum.unwrap_or_else(|| {
        if minimum.is_none() && high == min {
            high + 1.0
        } else {
            high
        }
    });
    let width = max - min;
    // A vanishing manual range can make finite observations unrepresentable.
    (width > 0.0 && high.abs().max(low.abs()).max(min.abs()) / width <= 1.0e12)
        .then_some((min, max))
}

fn cartesian_axes(
    out: &mut String,
    chart: &Chart,
    area: Area,
    geometry: &ChartGeometry,
) -> Result<(), BoxError> {
    let bar_is_horizontal = matches!(chart.kind, Kind::Bars);
    let baseline = geometry.normalize(chart.axes.value_reversed, geometry.cross);
    for (fraction, text) in geometry.ticks(chart) {
        if bar_is_horizontal {
            let x = area.left + fraction * area.width;
            let (y1, y2) = (area.top, area.bottom());
            axis(
                out,
                x,
                y1,
                x,
                y2,
                if (fraction - baseline).abs() < 1e-9 {
                    "A1A4AC"
                } else {
                    "EAEBEF"
                },
            )?;
            if chart.axes.visible {
                label(out, x, y2 + 12.0, "middle", 9.0, &text)?;
            }
        } else {
            let y = area.bottom() - fraction * area.height;
            let (x1, x2) = (area.left, area.right());
            axis(
                out,
                x1,
                y,
                x2,
                y,
                if (fraction - baseline).abs() < 1e-9 {
                    "A1A4AC"
                } else {
                    "EAEBEF"
                },
            )?;
            if chart.axes.visible {
                label(out, x1 - 3.0, y + 3.0, "end", 9.0, &text)?;
            }
        }
    }
    // Keep the category-axis baseline independent of the fixed tick grid.
    if bar_is_horizontal {
        let x = area.left + area.width * baseline;
        axis(out, x, area.top, x, area.bottom(), "A1A4AC")?;
    } else {
        let y = area.bottom() - area.height * baseline;
        axis(out, area.left, y, area.right(), y, "A1A4AC")?;
    }
    if let Some(horizontal) = geometry.horizontal {
        if horizontal.visible {
            scatter_x_axis(out, area, horizontal, false)?;
        }
        return Ok(());
    }
    if !chart.axes.categories_visible {
        return Ok(());
    }
    let step = category_step(chart, area);
    let skip = (chart.count / 10).max(1);
    for index in (0..chart.count).step_by(skip) {
        let position = (cartesian_slot(chart, index) as f64 + 0.5) * step;
        let category = chart.category(index);
        let shortened: String = category.chars().take(24).collect();
        if bar_is_horizontal {
            label(
                out,
                area.left - 3.0,
                area.top + position + 3.0,
                "end",
                9.0,
                &shortened,
            )?;
        } else {
            label(
                out,
                area.left + position,
                area.bottom() + 12.0,
                "middle",
                9.0,
                &shortened,
            )?;
        }
    }
    Ok(())
}

fn scatter_x_axis(
    out: &mut String,
    area: Area,
    horizontal: HorizontalScale,
    top: bool,
) -> std::fmt::Result {
    let y = if top { area.top } else { area.bottom() };
    axis(out, area.left, y, area.right(), y, "A1A4AC")?;
    let label_y = y + if top { -4.0 } else { 12.0 };
    for (position, value) in scale_ticks(
        horizontal.min,
        horizontal.max,
        horizontal.log_base,
        horizontal.reversed,
    ) {
        label(
            out,
            area.left + area.width * position,
            label_y,
            "middle",
            9.0,
            &format_tick(value),
        )?;
    }
    Ok(())
}

fn secondary_axis(
    out: &mut String,
    chart: &Chart,
    area: Area,
    geometry: &ChartGeometry,
) -> Result<(), BoxError> {
    let ChartGeometry { min, max, .. } = *geometry;
    write!(
        out,
        r#"<g data-chart-secondary-axis="true" data-axis-min="{min}" data-axis-max="{max}">"#
    )?;
    let horizontal = matches!(chart.kind, Kind::Bars);
    if horizontal {
        axis(out, area.left, area.top, area.right(), area.top, "A1A4AC")?;
    } else {
        axis(
            out,
            area.right(),
            area.top,
            area.right(),
            area.bottom(),
            "A1A4AC",
        )?;
    }
    for (fraction, text) in geometry.ticks(chart) {
        if horizontal {
            label(
                out,
                area.left + fraction * area.width,
                area.top - 4.0,
                "middle",
                9.0,
                &text,
            )?;
        } else {
            label(
                out,
                area.right() + 3.0,
                area.bottom() - fraction * area.height + 3.0,
                "start",
                9.0,
                &text,
            )?;
        }
    }
    out.push_str("</g>");
    Ok(())
}

fn category_step(chart: &Chart, area: Area) -> f64 {
    let extent = if matches!(chart.kind, Kind::Bars) {
        area.height
    } else {
        area.width
    };
    extent
        / chart
            .date_days
            .as_ref()
            .map_or(chart.count, |days| days.length) as f64
}

fn category_slot(chart: &Chart, index: usize) -> usize {
    if chart.axes.categories_reversed != matches!(chart.kind, Kind::Bars) {
        chart.count - index - 1
    } else {
        index
    }
}

fn cartesian_slot(chart: &Chart, index: usize) -> usize {
    let Some(days) = &chart.date_days else {
        return category_slot(chart, index);
    };
    let slot = days.slots[index];
    if chart.axes.categories_reversed {
        days.length - slot - 1
    } else {
        slot
    }
}

fn cartesian_series(
    out: &mut String,
    chart: &Chart,
    area: Area,
    geometry: &ChartGeometry,
) -> Result<(), BoxError> {
    let ChartGeometry {
        min, max, cross, ..
    } = *geometry;
    write!(
        out,
        r#"<svg data-chart-series="" data-axis-min="{min}" data-axis-max="{max}" x="{x:.3}" y="{y:.3}" width="{width:.3}" height="{height:.3}" viewBox="{x:.3} {y:.3} {width:.3} {height:.3}" overflow="hidden">"#,
        x = area.left,
        y = area.top,
        width = area.width,
        height = area.height,
    )?;
    let plot = Coordinates {
        area,
        step: category_step(chart, area),
        baseline: geometry.normalize(chart.axes.value_reversed, cross),
        slot: |index| cartesian_slot(chart, index),
        normalized: |value| geometry.normalize(chart.axes.value_reversed, value),
    };
    match (chart.kind, &chart.special) {
        (
            Kind::Scatter {
                lines,
                markers,
                smooth,
            },
            _,
        ) => {
            scatter(out, chart, area, geometry, lines, markers, smooth)?;
        }
        (Kind::Bubble(style), _) => special::bubbles(out, chart, area, geometry, style)?,
        (Kind::Stock, special::Style::Stock(style)) => special::stock(out, chart, &plot, style)?,
        _ => {
            for (series_index, points) in geometry.points.iter().enumerate() {
                if chart.kind.is_bar() {
                    bars(out, chart, series_index, points, &plot)?;
                } else {
                    stroke(out, chart, series_index, points, &plot)?;
                }
            }
        }
    }
    out.push_str("</svg>");
    Ok(())
}

fn scatter(
    out: &mut String,
    chart: &Chart,
    area: Area,
    geometry: &ChartGeometry,
    lines: bool,
    markers: bool,
    smooth: bool,
) -> std::fmt::Result {
    for (index, series) in chart.series.iter().enumerate() {
        let series_index = chart.series_offset + index;
        let positions = geometry.points[index].iter().filter_map(|point| {
            let x = *series.x_values.get(&point.index)?;
            let y = point.raw?;
            let fraction = if let Some(horizontal) = geometry.horizontal {
                horizontal.fraction(x)
            } else {
                let f = (x.clamp(-1.0e12, 1.0e12) - 0.5) / chart.count as f64;
                if chart.axes.categories_reversed {
                    1.0 - f
                } else {
                    f
                }
            };
            let px = area.left + area.width * fraction;
            let py = area.bottom() - area.height * geometry.normalize(chart.axes.value_reversed, y);
            Some((point.index, x, y, px, py))
        });
        if lines {
            write!(
                out,
                r#"<path data-series="{series_index}" fill="none" stroke-width="1.750" {} d=""#,
                series.color.attributes("stroke")
            )?;
            let coordinates: Vec<_> = positions
                .clone()
                .map(|(index, _, _, x, y)| (index, x, y))
                .collect();
            write_stroke_path(
                out,
                &coordinates,
                chart.blanks,
                series.smooth.unwrap_or(smooth),
            )?;
            out.push_str(r#"" />"#);
        }
        if markers && !series.hide_markers {
            for (index, x, y, px, py) in positions {
                write!(
                    out,
                    r#"<circle data-series="{series_index}" data-point="{index}" data-value="{y}" data-x-value="{x}" cx="{px:.3}" cy="{py:.3}" r="2.000" {}><title>"#,
                    series
                        .point_colors
                        .get(&index)
                        .unwrap_or(&series.color)
                        .attributes("fill")
                )?;
                escaped(out, &series.name);
                write!(out, " – ({x}, {y})</title></circle>")?;
            }
        }
    }
    Ok(())
}

fn write_stroke_path(
    out: &mut String,
    coordinates: &[(usize, f64, f64)],
    blanks: BlankDisplay,
    smooth: bool,
) -> std::fmt::Result {
    for run in coordinates
        .chunk_by(|previous, next| blanks == BlankDisplay::Span || previous.0 + 1 == next.0)
    {
        let (_, x, y) = run[0];
        write!(out, " M {x:.3} {y:.3}")?;
        for (index, pair) in run.windows(2).enumerate() {
            let (_, x1, y1) = pair[0];
            let (_, x2, y2) = pair[1];
            if !smooth || run.len() < 3 {
                write!(out, " L {x2:.3} {y2:.3}")?;
                continue;
            }
            let (_, ax, ay) = run[index.saturating_sub(1)];
            let (_, bx, by) = run[(index + 2).min(run.len() - 1)];
            // Keep the Bézier convex hull inside the segment's bounding box.
            let control_x1 = (x1 + (x2 - ax) / 6.0).clamp(x1.min(x2), x1.max(x2));
            let control_y1 = (y1 + (y2 - ay) / 6.0).clamp(y1.min(y2), y1.max(y2));
            let control_x2 = (x2 - (bx - x1) / 6.0).clamp(x1.min(x2), x1.max(x2));
            let control_y2 = (y2 - (by - y1) / 6.0).clamp(y1.min(y2), y1.max(y2));
            write!(out, " C {control_x1:.3} {control_y1:.3} {control_x2:.3} {control_y2:.3} {x2:.3} {y2:.3}")?;
        }
    }
    Ok(())
}

struct Coordinates<S, N> {
    area: Area,
    step: f64,
    baseline: f64,
    slot: S,
    normalized: N,
}

impl<S: Fn(usize) -> usize, N: Fn(f64) -> f64> Coordinates<S, N> {
    fn x(&self, index: usize) -> f64 {
        self.area.left + ((self.slot)(index) as f64 + 0.5) * self.step
    }

    fn y(&self, value: f64) -> f64 {
        self.area.bottom() - self.area.height * (self.normalized)(value)
    }
}

fn bars(
    out: &mut String,
    chart: &Chart,
    series_index: usize,
    points: &[PlotPoint],
    plot: &Coordinates<impl Fn(usize) -> usize, impl Fn(f64) -> f64>,
) -> std::fmt::Result {
    let series = &chart.series[series_index];
    let area = plot.area;
    let stacked = chart.grouping != Grouping::Standard;
    let size = plot.step * 0.76
        / if stacked {
            1.0
        } else {
            chart.series.len() as f64
        };
    let offset = if stacked {
        0.0
    } else {
        size * series_index as f64
    };
    for &PlotPoint {
        index,
        raw: value,
        from,
        to,
    } in points
    {
        let Some(value) = value else { continue };
        let fill = series.point_colors.get(&index).unwrap_or(&series.color);
        let Some(style) = shape_attributes(fill, series.point_outline(index)) else {
            continue;
        };
        let origin = if stacked {
            (plot.normalized)(from)
        } else {
            plot.baseline
        };
        let end = (plot.normalized)(to);
        let start = end.min(origin);
        let amount = (end - origin).abs();
        let slot = plot.step * ((plot.slot)(index) as f64 + 0.12) + offset;
        let (x, y, width, height) = if matches!(chart.kind, Kind::Bars) {
            (
                area.left + area.width * start,
                area.top + slot,
                area.width * amount,
                size,
            )
        } else {
            (
                area.left + slot,
                area.bottom() - area.height * end.max(origin),
                size,
                area.height * amount,
            )
        };
        let series_index = chart.series_offset + series_index;
        write!(
            out,
            r#"<rect data-series="{series_index}" data-point="{index}" data-value="{value}" x="{x:.3}" y="{y:.3}" width="{width:.3}" height="{height:.3}" {style}>"#,
        )?;
        chart.data_title(out, series, index, value)?;
        out.push_str("</rect>");
    }
    Ok(())
}

fn stroke(
    out: &mut String,
    chart: &Chart,
    series_index: usize,
    points: &[PlotPoint],
    plot: &Coordinates<impl Fn(usize) -> usize, impl Fn(f64) -> f64>,
) -> std::fmt::Result {
    let series = &chart.series[series_index];
    let series_index = chart.series_offset + series_index;
    if matches!(chart.kind, Kind::Areas) {
        for contiguous in points.chunk_by(|previous, next| {
            chart.blanks == BlankDisplay::Span || previous.index + 1 == next.index
        }) {
            if contiguous.len() < 2 {
                continue;
            }
            write!(
                out,
                r#"<path data-area-series="{series_index}" {} d=""#,
                series.color.attributes("fill")
            )?;
            for (position, point) in contiguous.iter().enumerate() {
                let command = if position == 0 { 'M' } else { 'L' };
                write!(
                    out,
                    " {command} {:.3} {:.3}",
                    plot.x(point.index),
                    plot.y(point.to)
                )?;
            }
            for point in contiguous.iter().rev() {
                let bottom = if chart.grouping == Grouping::Standard {
                    plot.area.bottom() - plot.area.height * plot.baseline
                } else {
                    plot.y(point.from)
                };
                write!(out, " L {:.3} {bottom:.3}", plot.x(point.index))?;
            }
            out.push_str(r#" Z" />"#);
        }
    }
    out.push_str(r#"<path fill="none" stroke-width="1.750" "#);
    out.push_str(&series.color.attributes("stroke"));
    out.push_str(r#" d=""#);
    let coordinates: Vec<_> = points
        .iter()
        .map(|point| (point.index, plot.x(point.index), plot.y(point.to)))
        .collect();
    write_stroke_path(
        out,
        &coordinates,
        chart.blanks,
        matches!(chart.kind, Kind::Lines) && series.smooth.unwrap_or(false),
    )?;
    out.push_str(r#"" />"#);
    if series.hide_markers {
        return Ok(());
    }
    for &PlotPoint {
        index,
        raw: value,
        to,
        ..
    } in points
    {
        let Some(value) = value else { continue };
        let x = plot.x(index);
        let y = plot.y(to);
        write!(
            out,
            r#"<circle data-point="{index}" data-value="{value}" cx="{x:.3}" cy="{y:.3}" r="2.000" {}>"#,
            series.color.attributes("fill")
        )?;
        chart.data_title(out, series, index, value)?;
        out.push_str("</circle>");
    }
    Ok(())
}

fn radial_plots(out: &mut String, charts: &[Chart], area: Area, theme: &Theme) -> std::fmt::Result {
    let plots: Vec<_> = charts
        .iter()
        .filter(|chart| chart.kind.is_radial())
        .collect();
    match plots.as_slice() {
        [] => Ok(()),
        [plot] => pie(out, plot, area, theme),
        [first, second] if matches!(first.kind, Kind::Pie) != matches!(second.kind, Kind::Pie) => {
            let (pie_plot, doughnut) = if matches!(first.kind, Kind::Pie) {
                (first, second)
            } else {
                (second, first)
            };
            pie(out, pie_plot, area, theme)?;
            pie(out, doughnut, area, theme)
        }
        _ => {
            let width = area.width / plots.len() as f64;
            for (index, plot) in plots.into_iter().enumerate() {
                let pane = Area {
                    left: area.left + (index as f64 + 0.025) * width,
                    width: width * 0.95,
                    ..area
                };
                write!(out, r#"<g data-chart-pie-group="{index}">"#)?;
                pie(out, plot, pane, theme)?;
                out.push_str("</g>");
            }
            Ok(())
        }
    }
}

fn pie(out: &mut String, chart: &Chart, area: Area, theme: &Theme) -> std::fmt::Result {
    let center_x = area.left + area.width / 2.0;
    let center_y = area.top + area.height / 2.0;
    let radius = area.width.min(area.height) / 2.0;
    let inner = radius * chart.hole_fraction;
    let band = (radius - inner) / chart.series.len() as f64;
    for (index, series) in chart.series.iter().enumerate() {
        let inner = inner + band * index as f64;
        if chart.series.len() > 1 {
            write!(out, r#"<g data-chart-doughnut-ring="{index}">"#)?;
        }
        pie_ring(
            out,
            chart,
            series,
            PieRing {
                center_x,
                center_y,
                inner,
                radius: inner + band,
                angle: f64::from(chart.first_slice_degrees).to_radians()
                    - std::f64::consts::FRAC_PI_2,
            },
            series
                .values
                .iter()
                .map(|(&index, &value)| (Some(index), value)),
            theme,
        )?;
        if chart.series.len() > 1 {
            out.push_str("</g>");
        }
    }
    Ok(())
}

struct PieRing {
    center_x: f64,
    center_y: f64,
    inner: f64,
    radius: f64,
    angle: f64,
}

fn pie_ring(
    out: &mut String,
    chart: &Chart,
    series: &Series,
    ring: PieRing,
    values: impl Iterator<Item = (Option<usize>, f64)> + Clone,
    theme: &Theme,
) -> std::fmt::Result {
    let PieRing {
        center_x,
        center_y,
        inner,
        radius,
        mut angle,
    } = ring;
    let total: f64 = values.clone().map(|(_, value)| value.abs()).sum();
    if total == 0.0 {
        return Ok(());
    }
    for (index, value) in values {
        let portion = value.abs() / total;
        if portion == 0.0 {
            continue;
        }
        let end = angle + portion * std::f64::consts::TAU;
        let (fill, outline) = match index {
            Some(index) => (
                series.radial_fill(index, theme),
                series.point_outline(index),
            ),
            None => (
                if has_paint(&series.color) {
                    Paint::solid("818995")
                } else {
                    Paint::None
                },
                series.outline.as_ref(),
            ),
        };
        let Some(style) = shape_attributes(&fill, outline) else {
            angle = end;
            continue;
        };
        let point = match index {
            Some(index) => format!(r#"data-point="{index}" data-value="{value}""#),
            None => format!(r#"data-chart-aggregate="other" data-value="{value}""#),
        };
        if portion >= 1.0 {
            if inner == 0.0 {
                write!(
                    out,
                    r#"<circle {point} cx="{center_x:.3}" cy="{center_y:.3}" r="{radius:.3}" {style}>"#,
                )?;
            } else {
                let outer_start = center_y - radius;
                let outer_end = center_y + radius;
                let inner_start = center_y - inner;
                let inner_end = center_y + inner;
                write!(
                    out,
                    r#"<path {point} fill-rule="evenodd" d="M {center_x:.3} {outer_start:.3} A {radius:.3} {radius:.3} 0 1 1 {center_x:.3} {outer_end:.3} A {radius:.3} {radius:.3} 0 1 1 {center_x:.3} {outer_start:.3} Z M {center_x:.3} {inner_start:.3} A {inner:.3} {inner:.3} 0 1 1 {center_x:.3} {inner_end:.3} A {inner:.3} {inner:.3} 0 1 1 {center_x:.3} {inner_start:.3} Z" {style}>"#,
                )?;
            }
            radial_data_title(out, chart, series, index, value)?;
            out.push_str(if inner == 0.0 { "</circle>" } else { "</path>" });
            continue;
        }
        let (x1, y1) = (
            center_x + radius * angle.cos(),
            center_y + radius * angle.sin(),
        );
        let (x2, y2) = (center_x + radius * end.cos(), center_y + radius * end.sin());
        let large = u8::from(portion > 0.5);
        write!(out, r#"<path {point} d=""#)?;
        if inner == 0.0 {
            write!(out, "M {center_x:.3} {center_y:.3} L {x1:.3} {y1:.3} ")?;
        } else {
            write!(out, "M {x1:.3} {y1:.3} ")?;
        }
        write!(out, "A {radius:.3} {radius:.3} 0 {large} 1 {x2:.3} {y2:.3}")?;
        if inner > 0.0 {
            let (inner_x1, inner_y1) = (
                center_x + inner * angle.cos(),
                center_y + inner * angle.sin(),
            );
            let (inner_x2, inner_y2) = (center_x + inner * end.cos(), center_y + inner * end.sin());
            write!(
                out,
                " L {inner_x2:.3} {inner_y2:.3} A {inner:.3} {inner:.3} 0 {large} 0 {inner_x1:.3} {inner_y1:.3}",
            )?;
        }
        write!(out, r#" Z" {style}>"#)?;
        radial_data_title(out, chart, series, index, value)?;
        out.push_str("</path>");
        angle = end;
    }
    Ok(())
}

fn radial_data_title(
    out: &mut String,
    chart: &Chart,
    series: &Series,
    index: Option<usize>,
    value: f64,
) -> std::fmt::Result {
    match index {
        Some(index) => chart.data_title(out, series, index, value),
        None => write!(out, "<title>Other: {value}</title>"),
    }
}

fn legend(out: &mut String, charts: &[Chart], frame: Frame, theme: &Theme) -> std::fmt::Result {
    let y = frame.height * 0.94;
    let mut seen_radial = std::collections::BTreeSet::new();
    let entries: Vec<(String, String)> = charts
        .iter()
        .flat_map(|chart| {
            let count = if chart.kind.is_radial() {
                chart.count
            } else {
                chart.series.len()
            };
            (0..count).map(move |index| (chart, index))
        })
        .filter_map(|(chart, entry)| {
            if !chart.kind.is_radial() {
                let series = &chart.series[entry];
                let style = shape_attributes(&series.color, series.outline.as_ref())
                    .unwrap_or_else(|| series.color.attributes("fill"));
                return Some((series.name.clone(), style));
            }
            let name = chart.category(entry);
            let color = chart.series[0].radial_fill(entry, theme);
            let style = shape_attributes(&color, chart.series[0].point_outline(entry))
                .unwrap_or_else(|| color.attributes("fill"));
            seen_radial
                .insert((name.clone(), style.clone()))
                .then_some((name, style))
        })
        .take(8)
        .collect();
    let count = entries.len();
    for (position, (text, style)) in entries.into_iter().enumerate() {
        let x = frame.width * (position as f64 + 0.075) / count as f64;
        write!(
            out,
            r#"<rect x="{x:.3}" y="{:.3}" width="6" height="6" {style} />"#,
            y - 6.0,
        )?;
        let shortened: String = text.chars().take(24).collect();
        label(out, x + 9.0, y, "start", 9.0, &shortened)?;
    }
    Ok(())
}

fn axis(out: &mut String, x1: f64, y1: f64, x2: f64, y2: f64, color: &str) -> std::fmt::Result {
    write!(
        out,
        r##"<line x1="{x1:.3}" y1="{y1:.3}" x2="{x2:.3}" y2="{y2:.3}" stroke="#{color}" stroke-width="0.750" />"##
    )
}

fn label(
    out: &mut String,
    x: f64,
    y: f64,
    anchor: &str,
    size: f64,
    value: &str,
) -> std::fmt::Result {
    write!(
        out,
        r##"<text x="{x:.3}" y="{y:.3}" font-family="sans-serif" font-size="{size:.1}" text-anchor="{anchor}" fill="#242424">"##
    )?;
    escaped(out, value);
    out.push_str("</text>");
    Ok(())
}

fn format_tick(value: f64) -> String {
    if value == 0.0 {
        "0".into()
    } else if !(0.001..1_000_000.0).contains(&value.abs()) {
        format!("{value:.2e}")
    } else {
        format!("{value:.3}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(values: &[f64]) -> String {
        let mut xml = String::from("<c:ser><c:val><c:numLit>");
        for (index, value) in values.iter().enumerate() {
            write!(xml, r#"<c:pt idx="{index}"><c:v>{value}</c:v></c:pt>"#).unwrap();
        }
        xml.push_str("</c:numLit></c:val></c:ser>");
        xml
    }

    fn chart_xml(plot: &str, options: &str, series: &[&[f64]], axes: &str) -> String {
        let saved: String = series.iter().map(|values| saved(values)).collect();
        format!(
            r#"<c:chartSpace xmlns:c="{}"><c:chart><c:plotArea><c:{plot}>{options}{saved}</c:{plot}>{axes}</c:plotArea></c:chart></c:chartSpace>"#,
            CHART_NS[0],
        )
    }

    fn geometry(xml: &str) -> ChartGeometry {
        let document = parse_xml(xml).unwrap();
        let chart = named(document.root_element(), "chart").unwrap();
        let mut charts = read_plots(chart, &Theme::default()).unwrap().unwrap();
        prepare_plots(&mut charts)
            .unwrap()
            .geometries
            .remove(0)
            .unwrap()
    }

    fn plot_svg(xml: &str) -> Option<String> {
        let mut output = String::new();
        let frame = Frame {
            width: 320.0,
            height: 180.0,
            matrix: super::super::Matrix::IDENTITY,
        };
        render(&mut output, xml, frame, &Theme::default())
            .unwrap()
            .then_some(output)
    }

    fn combination(groups: &[(&str, &str, &[f64], u32, u32)], axes: &str) -> String {
        let mut xml = format!(
            r#"<c:chartSpace xmlns:c="{}"><c:chart><c:plotArea>"#,
            CHART_NS[0]
        );
        for &(kind, options, values, category, number) in groups {
            write!(
                xml,
                r#"<c:{kind}>{options}{}<c:axId val="{category}"/><c:axId val="{number}"/></c:{kind}>"#,
                saved(values)
            ).unwrap();
        }
        write!(
            xml,
            "{axes}</c:plotArea><c:legend/></c:chart></c:chartSpace>"
        )
        .unwrap();
        xml
    }

    const PRIMARY_AXES: &str =
        r#"<c:catAx><c:axId val="1"/></c:catAx><c:valAx><c:axId val="2"/></c:valAx>"#;
    const SECONDARY_AXES: &str = r#"<c:catAx><c:axId val="3"/></c:catAx><c:valAx><c:axId val="4"/><c:scaling><c:min val="0"/><c:max val="1"/></c:scaling></c:valAx>"#;

    #[test]
    fn three_dimensional_contours_use_explicit_validated_depth_axes() {
        let refs = r#"<c:axId val="1"/><c:axId val="2"/><c:axId val="5"/>"#;
        let axes = format!(r#"{PRIMARY_AXES}<c:serAx><c:axId val="5"/></c:serAx>"#);
        for (plot, graphic) in [
            ("bar3DChart", r#"<rect data-series="0""#),
            ("line3DChart", "data-value=\"8\""),
            ("area3DChart", r#"<path data-area-series="0""#),
        ] {
            let xml = chart_xml(plot, refs, &[&[2.0, 8.0]], &axes);
            let svg = plot_svg(&xml).unwrap();
            assert!(svg.contains(r#"data-chart-projection="flat-3d""#));
            assert!(svg.contains(graphic));
            assert!(plot_svg(&chart_xml(plot, refs, &[&[2.0, 8.0]], PRIMARY_AXES)).is_none());
        }
        let pie = plot_svg(&chart_xml("pie3DChart", "", &[&[3.0, 5.0]], "")).unwrap();
        assert!(pie.contains(r#"data-chart-projection="flat-3d""#));
        assert!(pie.contains(r#"data-point="1" data-value="5""#));
    }

    fn saved_view(xml: String, view: &str) -> String {
        xml.replacen(
            "<c:plotArea>",
            &format!("<c:view3D>{view}</c:view3D><c:plotArea>"),
            1,
        )
    }

    #[test]
    fn saved_three_dimensional_camera_changes_bar_faces_but_preserves_scale() {
        let refs = r#"<c:barDir val="col"/><c:gapDepth val="80"/><c:axId val="1"/><c:axId val="2"/><c:axId val="5"/>"#;
        let axes = r#"<c:catAx><c:axId val="1"/></c:catAx><c:valAx><c:axId val="2"/><c:scaling><c:min val="-5"/><c:max val="10"/></c:scaling></c:valAx><c:serAx><c:axId val="5"/></c:serAx>"#;
        let xml = chart_xml("bar3DChart", refs, &[&[-2.0, 8.0], &[5.0, 2.0]], axes);
        let render = |view| plot_svg(&saved_view(xml.clone(), view)).unwrap();
        let front = render(r#"<c:rotX val="0"/><c:rotY val="0"/>"#);
        let angled = render(r#"<c:rotX val="20"/><c:rotY val="30"/><c:depthPercent val="150"/>"#);
        for svg in [&front, &angled] {
            assert!(svg.contains(r#"data-chart-projection="orthographic-3d""#));
            assert!(svg.contains(r#"data-axis-min="-5" data-axis-max="10""#));
            assert!(svg.contains(r#"data-series="0" data-point="0" data-value="-2""#));
            assert!(svg.contains(r#"data-series="1" data-point="0" data-value="5""#));
            assert!(!svg.contains("NaN"));
            assert!(parse_xml(svg).is_ok());
        }
        assert!(!front.contains(r#"data-chart-depth-face="side""#));
        assert!(angled.contains(r#"data-chart-depth-face="side""#));
        let lens = render(r#"<c:rotX val="20"/><c:rotY val="30"/><c:perspective val="120"/>"#);
        assert!(lens.contains(r#"data-chart-projection="perspective-3d""#));
        let oblique = render(
            r#"<c:rotX val="20"/><c:rotY val="30"/><c:rAngAx val="1"/><c:perspective val="120"/>"#,
        );
        assert!(oblique.contains(r#"data-chart-projection="oblique-3d""#));
        let invalid = render(r#"<c:rotY val="361"/>"#);
        assert!(invalid.contains(r#"data-chart-projection="flat-3d""#));
    }

    #[test]
    fn saved_bar_shapes_use_a_series_override_and_clip_to_the_value_axis() {
        let axes = r#"<c:catAx><c:axId val="1"/></c:catAx><c:valAx><c:axId val="2"/><c:scaling><c:orientation val="maxMin"/><c:min val="-5"/><c:max val="5"/></c:scaling></c:valAx><c:serAx><c:axId val="5"/></c:serAx>"#;
        let view = r#"<c:rotX val="30"/><c:rotY val="35"/>"#;
        let render = |direction, shape| {
            let options = format!(
                r#"<c:barDir val="{direction}"/><c:shape val="{shape}"/><c:axId val="1"/><c:axId val="2"/><c:axId val="5"/>"#
            );
            let xml = chart_xml("bar3DChart", &options, &[&[-8.0, 3.0], &[10.0, 1.0]], axes)
                .replacen("</c:ser>", r#"<c:shape val="box"/></c:ser>"#, 1);
            plot_svg(&saved_view(xml, view)).unwrap()
        };
        for direction in ["bar", "col"] {
            for (shape, surface) in [
                ("cylinder", "cylinder-side"),
                ("cone", "cone-side"),
                ("coneToMax", "cone-to-max-side"),
                ("pyramid", "pyramid-side"),
                ("pyramidToMax", "pyramid-to-max-side"),
            ] {
                let svg = render(direction, shape);
                let doc = parse_xml(&svg).unwrap();
                assert!(svg.contains(r#"data-axis-min="-5" data-axis-max="5""#));
                assert!(
                    doc.descendants()
                        .any(
                            |face| face.attribute("data-chart-depth-face") == Some(surface)
                                && face.attribute("data-series") == Some("1")
                                && face.attribute("data-value") == Some("10")
                        ),
                    "{direction} {shape}"
                );
                assert!(
                    doc.descendants()
                        .any(
                            |face| face.attribute("data-chart-depth-face") == Some("front")
                                && face.attribute("data-series") == Some("0")
                                && face.attribute("data-value") == Some("-8")
                        ),
                    "{direction} {shape}"
                );
                assert!(!svg.contains("NaN") && !svg.contains("Infinity"));
            }
        }
        assert!(render("col", "invalid").contains(r#"data-chart-projection="flat-3d""#));
    }

    #[test]
    fn tapered_to_max_bars_keep_the_short_bar_cap_and_bound_face_count() {
        let refs = r#"<c:axId val="1"/><c:axId val="2"/><c:axId val="5"/>"#;
        let axes = format!(r#"{PRIMARY_AXES}<c:serAx><c:axId val="5"/></c:serAx>"#);
        let render = |shape, values| {
            let options = format!(r#"{refs}<c:shape val="{shape}"/>"#);
            let xml = chart_xml("bar3DChart", &options, &[values], &axes);
            plot_svg(&saved_view(xml, r#"<c:rotX val="30"/><c:rotY val="25"/>"#)).unwrap()
        };
        for (shape, cap) in [
            ("coneToMax", "cone-to-max-cap"),
            ("pyramidToMax", "pyramid-to-max-cap"),
        ] {
            let svg = render(shape, &[8.0, 2.0]);
            let doc = parse_xml(&svg).unwrap();
            assert!(doc
                .descendants()
                .any(|face| face.attribute("data-chart-depth-face") == Some(cap)
                    && face.attribute("data-point") == Some("1")));
            assert!(!doc
                .descendants()
                .any(|face| face.attribute("data-chart-depth-face") == Some(cap)
                    && face.attribute("data-point") == Some("0")));
        }
        assert!(render("cylinder", &[1.0; 1600]).contains(r#"data-chart-projection="flat-3d""#));
    }

    #[test]
    fn exploded_pie_keeps_slice_values_and_moves_only_the_selected_slice() {
        let pie = chart_xml("pie3DChart", "", &[&[3.0, 5.0]], "");
        let render =
            |xml| plot_svg(&saved_view(xml, r#"<c:rotX val="30"/><c:rotY val="25"/>"#)).unwrap();
        let original = render(pie.clone());
        let exploded = pie.replacen(
            "<c:ser>",
            r#"<c:ser><c:explosion val="60"/><c:dPt><c:idx val="0"/><c:explosion val="0"/></c:dPt>"#,
            1,
        );
        let svg = render(exploded.clone());
        let center = |svg: &str, point: &str| {
            let doc = parse_xml(svg).unwrap();
            let path = doc
                .descendants()
                .find(|face| {
                    face.attribute("data-chart-depth-face") == Some("pie-top")
                        && face.attribute("data-point") == Some(point)
                })
                .unwrap();
            path.attribute("d")
                .unwrap()
                .split_ascii_whitespace()
                .skip(1)
                .take(2)
                .map(|number| number.parse::<f64>().unwrap())
                .collect::<Vec<_>>()
        };
        assert!(svg.contains(r#"data-chart-projection="orthographic-3d""#));
        assert!(svg.contains(r#"data-chart-depth-face="pie-cut""#));
        assert!(svg.contains(r#"data-point="0" data-value="3""#));
        assert!(svg.contains(r#"data-point="1" data-value="5""#));
        assert_eq!(center(&svg, "0"), center(&original, "0"));
        assert_ne!(center(&svg, "1"), center(&original, "1"));
        assert!(!original.contains(r#"data-chart-depth-face="pie-cut""#));
        let malformed = exploded.replacen(r#"val="60""#, r#"val="-3""#, 1);
        assert!(render(malformed).contains(r#"data-chart-projection="flat-3d""#));
    }

    #[test]
    fn exploded_pie_preserves_no_fill_and_draws_only_an_explicit_outline() {
        let source = chart_xml("pie3DChart", "", &[&[13.0, 17.0, 29.0]], "");
        let source = source.replacen(
            "<c:ser>",
            r#"<c:ser><c:explosion val="40"/>
              <c:spPr xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:noFill/></c:spPr>
              <c:dPt><c:idx val="0"/><c:spPr xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:ln w="19050"><a:solidFill><a:srgbClr val="B3261E"/></a:solidFill></a:ln></c:spPr></c:dPt>
              <c:dPt><c:idx val="2"/><c:spPr xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:solidFill><a:srgbClr val="2C895C"/></a:solidFill></c:spPr></c:dPt>"#,
            1,
        );
        let svg = plot_svg(&saved_view(
            source,
            r#"<c:rotX val="30"/><c:rotY val="25"/>"#,
        ))
        .unwrap();
        let doc = parse_xml(&svg).unwrap();
        let mut first = doc
            .descendants()
            .filter(|node| node.attribute("data-point") == Some("0"));
        let outline = first.next().unwrap();
        assert_eq!(outline.attribute("data-chart-depth-outline"), Some("pie"));
        assert_eq!(outline.attribute("fill"), Some("none"));
        assert_eq!(outline.attribute("stroke"), Some("#B3261E"));
        assert_eq!(outline.attribute("stroke-width"), Some("2.000"));
        assert!(first.next().is_none());
        assert!(!doc
            .descendants()
            .any(|node| node.attribute("data-point") == Some("1")));
        assert!(doc
            .descendants()
            .any(|node| node.attribute("data-point") == Some("2")
                && node.attribute("data-chart-depth-face") == Some("pie-top")
                && node.attribute("fill") == Some("#2C895C")));
    }

    #[test]
    fn three_dimensional_bars_preserve_point_no_fill_and_omit_invisible_faces() {
        let refs =
            r#"<c:shape val="cylinder"/><c:axId val="1"/><c:axId val="2"/><c:axId val="5"/>"#;
        let axes = format!(r#"{PRIMARY_AXES}<c:serAx><c:axId val="5"/></c:serAx>"#);
        let source = chart_xml("bar3DChart", refs, &[&[13.0, 17.0, 29.0]], &axes).replacen(
            "<c:ser>",
            r#"<c:ser><c:spPr xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:ln><a:solidFill><a:srgbClr val="B3261E"/></a:solidFill></a:ln></c:spPr>
              <c:dPt><c:idx val="0"/><c:spPr xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:noFill/></c:spPr></c:dPt>
              <c:dPt><c:idx val="2"/><c:spPr xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:noFill/><a:ln><a:noFill/></a:ln></c:spPr></c:dPt>"#,
            1,
        );
        let svg = plot_svg(&saved_view(
            source,
            r#"<c:rotX val="30"/><c:rotY val="25"/>"#,
        ))
        .unwrap();
        let doc = parse_xml(&svg).unwrap();
        let mut first = doc
            .descendants()
            .filter(|node| node.attribute("data-point") == Some("0"));
        let outline = first.next().unwrap();
        assert_eq!(outline.attribute("data-chart-depth-outline"), Some("bar"));
        assert_eq!(outline.attribute("fill"), Some("none"));
        assert_eq!(outline.attribute("stroke"), Some("#B3261E"));
        assert!(first.next().is_none());
        assert!(doc
            .descendants()
            .any(|node| node.attribute("data-point") == Some("1")
                && node.attribute("data-chart-depth-face") == Some("cylinder-side")));
        assert!(!doc
            .descendants()
            .any(|node| node.attribute("data-point") == Some("2")));
    }

    #[test]
    fn split_pie_omits_unpainted_points_without_changing_visible_geometry() {
        let source = chart_xml(
            "ofPieChart",
            r#"<c:ofPieType val="bar"/><c:splitType val="pos"/><c:splitPos val="2"/>"#,
            &[&[50.0, 30.0, 15.0, 5.0]],
            "",
        );
        let original = plot_svg(&source).unwrap();
        let edited = source.replacen(
            "<c:ser>",
            r#"<c:ser><c:dPt><c:idx val="2"/><c:spPr xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:noFill/></c:spPr></c:dPt>"#,
            1,
        );
        let styled = plot_svg(&edited).unwrap();
        assert!(!styled.contains(r#"data-point="2""#));
        let rect = |svg: &str| {
            let doc = parse_xml(svg).unwrap();
            let item = doc
                .descendants()
                .find(|node| node.has_tag_name("rect") && node.attribute("data-point") == Some("3"))
                .unwrap();
            ["x", "y", "height"].map(|key| item.attribute(key).unwrap().parse::<f64>().unwrap())
        };
        assert_eq!(rect(&styled), rect(&original));
    }

    #[test]
    fn saved_three_dimensional_line_area_pie_and_surface_project_geometry() {
        let refs = r#"<c:axId val="1"/><c:axId val="2"/><c:axId val="5"/>"#;
        let axes = format!(r#"{PRIMARY_AXES}<c:serAx><c:axId val="5"/></c:serAx>"#);
        let view = r#"<c:rotX val="25"/><c:rotY val="25"/>"#;
        for (kind, graphic) in [
            ("line3DChart", r#"data-chart-depth-line=""#),
            ("area3DChart", r#"data-chart-depth-face="area-front""#),
            ("surface3DChart", r#"data-chart-depth-face="surface""#),
        ] {
            let xml = chart_xml(kind, refs, &[&[2.0, 8.0], &[5.0, 3.0]], &axes);
            let svg = plot_svg(&saved_view(xml, view)).unwrap();
            assert!(svg.contains(graphic), "{kind} {svg}");
            assert!(svg.contains(r#"data-chart-projection="orthographic-3d""#));
        }
        let pie = chart_xml("pie3DChart", "", &[&[3.0, 5.0]], "");
        let svg = plot_svg(&saved_view(pie, view)).unwrap();
        assert!(svg.contains(r#"data-chart-depth-face="pie-top""#));
        assert!(svg.contains(r#"data-chart-depth-face="pie-edge""#));
        assert!(svg.contains(r#"data-point="1" data-value="5""#));
    }

    #[test]
    fn split_pie_position_value_percent_and_custom_preserve_saved_points() {
        let show = |options| {
            plot_svg(&chart_xml(
                "ofPieChart",
                options,
                &[&[50.0, 30.0, 15.0, 5.0]],
                "",
            ))
            .unwrap()
        };
        for split in [
            r#"<c:splitType val="pos"/><c:splitPos val="2"/>"#,
            r#"<c:splitType val="val"/><c:splitPos val="30"/>"#,
            r#"<c:splitType val="percent"/><c:splitPos val="30"/>"#,
            r#"<c:splitType val="cust"/><c:custSplit><c:secondPiePt val="3"/><c:secondPiePt val="2"/></c:custSplit>"#,
        ] {
            let svg = show(split);
            assert!(svg.contains(r#"data-chart-projection="pie-of-pie""#));
            assert!(svg.contains(r#"data-chart-aggregate="other" data-value="20""#));
            let doc = parse_xml(&svg).unwrap();
            let secondary = doc
                .descendants()
                .find(|node| node.attribute("data-chart-split-pane") == Some("secondary"))
                .unwrap();
            let points: Vec<_> = secondary
                .children()
                .filter_map(|point| point.attribute("data-point"))
                .collect();
            assert_eq!(points, ["2", "3"]);
        }
        let fallback = show(r#"<c:splitType val="auto"/>"#);
        assert!(fallback.contains(r#"data-chart-projection="single-pie""#));
        assert!(fallback.contains(r#"data-point="3" data-value="5""#));
        for split in [
            r#"<c:splitType val="pos"/><c:splitPos val="1.5"/>"#,
            r#"<c:splitType val="cust"/><c:custSplit><c:secondPiePt val="12"/></c:custSplit>"#,
        ] {
            assert!(show(split).contains(r#"data-chart-projection="single-pie""#));
        }
    }

    #[test]
    fn split_pie_preserves_explicitly_hidden_connectors() {
        let options = concat!(
            r#"<c:splitType val="pos"/><c:splitPos val="2"/>"#,
            r#"<c:serLines><c:spPr><a:ln xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main"><a:noFill/></a:ln></c:spPr></c:serLines>"#,
        );
        let xml = chart_xml("ofPieChart", options, &[&[50.0, 30.0, 15.0, 5.0]], "");
        let svg = plot_svg(&xml).unwrap();
        assert!(svg.contains(r#"data-chart-projection="pie-of-pie""#));
        assert!(!svg.contains("data-chart-split-connector"));
    }

    #[test]
    fn split_pie_bar_has_proportional_saved_segments_and_connectors() {
        let options = r#"<c:ofPieType val="bar"/><c:splitType val="pos"/><c:splitPos val="2"/><c:secondPieSize val="80"/><c:gapWidth val="70"/>"#;
        let svg = plot_svg(&chart_xml("ofPieChart", options, &[&[50.0, 15.0, 5.0]], "")).unwrap();
        assert!(svg.contains(r#"data-chart-projection="bar-of-pie""#));
        assert_eq!(svg.matches("data-chart-split-connector=").count(), 2);
        let doc = parse_xml(&svg).unwrap();
        let heights: Vec<f64> = doc
            .descendants()
            .filter(|node| node.has_tag_name("rect") && node.attribute("data-point").is_some())
            .map(|node| node.attribute("height").unwrap().parse().unwrap())
            .collect();
        assert_eq!(heights.len(), 2);
        assert!((heights[0] / heights[1] - 3.0).abs() < 0.001);
    }

    #[test]
    fn bubble_size_caches_control_visible_points_and_area_ratios() {
        let settings = r#"<c:bubbleScale val="200"/><c:showNegBubbles val="1"/>"#;
        let points = r#"<c:xVal><c:numLit><c:pt idx="0"><c:v>2</c:v></c:pt><c:pt idx="1"><c:v>4</c:v></c:pt><c:pt idx="2"><c:v>6</c:v></c:pt></c:numLit></c:xVal><c:yVal><c:numLit><c:pt idx="0"><c:v>8</c:v></c:pt><c:pt idx="1"><c:v>3</c:v></c:pt><c:pt idx="2"><c:v>6</c:v></c:pt></c:numLit></c:yVal><c:bubbleSize><c:numLit><c:pt idx="0"><c:v>4</c:v></c:pt><c:pt idx="1"><c:v>-1</c:v></c:pt><c:pt idx="2"><c:v>0</c:v></c:pt></c:numLit></c:bubbleSize>"#;
        let svg = |settings| {
            let options =
                format!(r#"{settings}<c:ser>{points}</c:ser><c:axId val="1"/><c:axId val="2"/>"#);
            let axes = r#"<c:valAx><c:axId val="1"/><c:axPos val="b"/></c:valAx><c:valAx><c:axId val="2"/><c:axPos val="l"/></c:valAx>"#;
            plot_svg(&chart_xml("bubbleChart", &options, &[], axes)).unwrap()
        };
        let output = svg(settings);
        let doc = parse_xml(&output).unwrap();
        let bubbles: Vec<_> = doc
            .descendants()
            .filter(|node| node.attribute("data-bubble-size").is_some())
            .collect();
        assert_eq!(bubbles.len(), 2);
        let radius = |index: usize| {
            bubbles[index]
                .attribute("r")
                .unwrap()
                .parse::<f64>()
                .unwrap()
        };
        assert!((radius(0) / radius(1) - 2.0).abs() < 0.001);
        assert_eq!(bubbles[1].attribute("data-bubble-negative"), Some("true"));
        let hidden = svg("");
        assert_eq!(hidden.matches("data-bubble-size=").count(), 1);
    }

    #[test]
    fn stock_bars_keep_prices_and_high_low_lines_in_saved_series_order() {
        let options = r#"<c:hiLowLines/><c:upDownBars><c:gapWidth val="100"/></c:upDownBars><c:axId val="1"/><c:axId val="2"/>"#;
        let xml = chart_xml(
            "stockChart",
            options,
            &[
                &[101.0, 104.0],
                &[106.0, 107.0],
                &[99.0, 100.0],
                &[104.0, 103.0],
            ],
            PRIMARY_AXES,
        );
        let svg = plot_svg(&xml).unwrap();
        assert!(svg.contains(r#"data-axis-min="98.2" data-axis-max="107.8""#));
        assert!(svg.contains(
            r#"data-chart-stock="high-low" data-point="0" data-high="106" data-low="99""#
        ));
        assert!(svg.contains(
            r#"data-chart-stock="up-bar" data-point="0" data-open="101" data-close="104""#
        ));
        assert!(svg.contains(
            r#"data-chart-stock="down-bar" data-point="1" data-open="104" data-close="103""#
        ));
        assert!(plot_svg(&chart_xml(
            "stockChart",
            options,
            &[&[2.0, 4.0]],
            PRIMARY_AXES
        ))
        .is_none());
    }

    #[test]
    fn radar_and_surface_project_their_saved_grids() {
        let options = r#"<c:radarStyle val="marker"/>"#;
        let plot = chart_xml("radarChart", options, &[&[1.0, 4.0, 2.0]], "");
        let radar = plot_svg(&plot).unwrap();
        assert_eq!(radar.matches("data-chart-ring").count(), 4);
        assert_eq!(radar.matches("<circle").count(), 3);
        assert!(radar.contains(r#"data-chart-type="radar""#));
        let refs = r#"<c:axId val="1"/><c:axId val="2"/><c:axId val="5"/>"#;
        let axes = format!(r#"{PRIMARY_AXES}<c:serAx><c:axId val="5"/></c:serAx>"#);
        let values: &[&[f64]] = &[&[1.0, 3.0, 5.0], &[3.0, 7.0, 8.0]];
        let svg = plot_svg(&chart_xml("surface3DChart", refs, values, &axes)).unwrap();
        assert!(svg.contains(r#"data-chart-projection="flat-top""#));
        assert_eq!(svg.matches("data-band=").count(), 6);
        let wire = plot_svg(&chart_xml(
            "surfaceChart",
            &format!(r#"<c:wireframe val="1"/>{refs}"#),
            values,
            &axes,
        ))
        .unwrap();
        assert_eq!(wire.matches("data-chart-band-boundary").count(), 6);
        assert!(!wire.contains("data-band="));
    }

    #[test]
    fn surface_bands_follow_saved_major_units_and_clip_the_final_legend_interval() {
        let mut options = String::from("<c:bandFmts>");
        for index in 0..10 {
            write!(options, r#"<c:bandFmt><c:idx val="{index}"/><c:spPr><a:solidFill xmlns:a="{}"><a:srgbClr val="{index:02X}3366"/></a:solidFill></c:spPr></c:bandFmt>"#, DRAWING_NS[0]).unwrap();
        }
        options.push_str("</c:bandFmts>");
        let axes = r#"<c:catAx/><c:valAx><c:scaling><c:min val="0"/><c:max val="95"/></c:scaling><c:majorUnit val="10"/></c:valAx>"#;
        let xml = chart_xml("surfaceChart", &options, &[&[45.0, 95.0]], axes).replacen(
            "</c:chart>",
            "<c:legend/></c:chart>",
            1,
        );
        let svg = plot_svg(&xml).unwrap();
        let document = parse_xml(&svg).unwrap();
        let cell = |value| {
            document
                .descendants()
                .find(|node| node.attribute("data-value") == Some(value))
                .unwrap()
        };
        assert_eq!(cell("45").attribute("data-band"), Some("4"));
        assert_eq!(cell("45").attribute("fill"), Some("#043366"));
        assert_eq!(cell("95").attribute("data-band"), Some("9"));
        assert_eq!(cell("95").attribute("fill"), Some("#093366"));
        let swatches: Vec<_> = document
            .descendants()
            .filter(|node| node.attribute("data-chart-legend-band").is_some())
            .collect();
        assert_eq!(swatches.len(), 10);
        assert_eq!(swatches[9].attribute("data-band-max"), Some("95"));
        assert_ne!(swatches[0].attribute("y"), swatches[9].attribute("y"));
        assert!(svg.contains(">40–50</text>") && svg.contains(">90–95</text>"));
        assert!(plot_svg(&xml.replace(r#"<c:majorUnit val="10"/>"#, "")).is_none());
        assert!(plot_svg(&xml.replace(r#"<c:min val="0"/>"#, "")).is_none());
        assert!(
            plot_svg(&xml.replace(r#"<c:majorUnit val="10"/>"#, r#"<c:majorUnit val="1"/>"#))
                .is_none()
        );
        assert!(plot_svg(&xml.replace(r#"<c:idx val="9"/>"#, r#"<c:idx val="10"/>"#)).is_none());
    }

    #[test]
    fn doughnut_series_have_distinct_rings_and_smooth_lines_have_curves() {
        let doughnut = plot_svg(&chart_xml(
            "doughnutChart",
            "",
            &[&[2.0, 1.0], &[3.0, 2.0]],
            "",
        ))
        .unwrap();
        assert_eq!(doughnut.matches("data-chart-doughnut-ring=").count(), 2);
        assert_eq!(doughnut.matches("data-point=").count(), 4);
        let line = plot_svg(&chart_xml(
            "lineChart",
            r#"<c:smooth val="1"/>"#,
            &[&[2.0, 4.0, 1.0]],
            "",
        ))
        .unwrap();
        assert_eq!(line.matches(" C ").count(), 2);
    }

    #[test]
    fn logarithmic_axes_space_powers_and_omit_nonpositive_points() {
        let axes = r#"<c:catAx><c:axId val="1"/></c:catAx><c:valAx><c:axId val="2"/><c:scaling><c:logBase val="10"/><c:min val="1"/><c:max val="1000"/></c:scaling></c:valAx>"#;
        let plot = chart_xml(
            "lineChart",
            r#"<c:axId val="1"/><c:axId val="2"/>"#,
            &[&[0.0, 1.0, 10.0, -5.0, 100.0, 1000.0]],
            axes,
        );
        let geometry = geometry(&plot);
        assert_eq!((geometry.min, geometry.max), (1.0, 1000.0));
        assert!((geometry.normalize(false, 10.0) - 1.0 / 3.0).abs() < 1.0e-10);
        assert!((geometry.normalize(true, 100.0) - 1.0 / 3.0).abs() < 1.0e-10);
        let svg = plot_svg(&plot).unwrap();
        assert_eq!(svg.matches("<circle").count(), 4);
        assert!(!svg.contains("NaN"));
        assert!(svg.contains(">1000</text>"));

        let xy = numeric_scatter_plot(
            3,
            4,
            &[(0.0, 10.0), (1.0, 20.0), (10.0, 30.0), (100.0, 40.0)],
        );
        let axes = r#"<c:valAx><c:axId val="3"/><c:axPos val="b"/><c:scaling><c:logBase val="10"/></c:scaling></c:valAx><c:valAx><c:axId val="4"/><c:axPos val="l"/></c:valAx>"#;
        let svg = plot_svg(&combination(&[], &format!("{xy}{axes}"))).unwrap();
        let doc = parse_xml(&svg).unwrap();
        let x: Vec<f64> = doc
            .descendants()
            .filter(|point| point.attribute("data-x-value").is_some())
            .map(|point| point.attribute("cx").unwrap().parse().unwrap())
            .collect();
        assert_eq!(x.len(), 3);
        assert!((x[1] - x[0] - (x[2] - x[1])).abs() < 0.002);
    }

    #[test]
    fn stock_inherits_cached_dates_without_recalculating_workbook_values() {
        let axes = r#"<c:dateAx><c:axId val="1"/><c:numFmt formatCode="yyyy-mm-dd"/></c:dateAx><c:valAx><c:axId val="2"/></c:valAx>"#;
        let categories = r#"<c:cat><c:numLit><c:pt idx="0"><c:v>2</c:v></c:pt><c:pt idx="1"><c:v>3</c:v></c:pt></c:numLit></c:cat>"#;
        let mut options = String::from(r#"<c:hiLowLines/><c:axId val="1"/><c:axId val="2"/>"#);
        for series in [[16.0, 15.0], [8.0, 9.0], [14.0, 10.0]] {
            options.push_str(&saved(&series).replacen(
                "<c:ser>",
                &format!("<c:ser>{categories}"),
                1,
            ));
        }
        let xml = chart_xml("stockChart", &options, &[], axes).replacen(
            "<c:chart>",
            r#"<c:date1904 val="1"/><c:chart>"#,
            1,
        );
        let svg = plot_svg(&xml).unwrap();
        assert!(svg.contains(r#"data-chart-date-spacing="category""#));
        assert!(svg.contains(">1904-01-03</text>") && svg.contains(">1904-01-04</text>"));
        assert_eq!(svg.matches(r#"data-chart-stock="close""#).count(), 2);
        assert!(plot_svg(&xml.replacen(">3</c:v>", ">4</c:v>", 1)).is_none());
    }

    #[test]
    fn explicit_stock_day_axis_spaces_cached_dates_by_elapsed_days() {
        let axes = r#"<c:dateAx><c:axId val="1"/><c:baseTimeUnit val="days"/></c:dateAx><c:valAx><c:axId val="2"/></c:valAx>"#;
        let categories = r#"<c:cat><c:numLit><c:pt idx="0"><c:v>45100</c:v></c:pt><c:pt idx="1"><c:v>45101</c:v></c:pt><c:pt idx="2"><c:v>45105</c:v></c:pt></c:numLit></c:cat>"#;
        let mut options = String::from(r#"<c:hiLowLines/><c:axId val="1"/><c:axId val="2"/>"#);
        for series in [[16.0, 15.0, 18.0], [8.0, 9.0, 10.0], [14.0, 10.0, 16.0]] {
            options.push_str(&saved(&series).replacen(
                "<c:ser>",
                &format!("<c:ser>{categories}"),
                1,
            ));
        }
        let xml = chart_xml("stockChart", &options, &[], axes);
        let positions = |svg| {
            let doc = parse_xml(svg).unwrap();
            doc.descendants()
                .filter(|node| node.attribute("data-chart-stock") == Some("high-low"))
                .map(|point| point.attribute("x1").unwrap().parse::<f64>().unwrap())
                .collect::<Vec<_>>()
        };
        let output = plot_svg(&xml).unwrap();
        assert!(output.contains(r#"data-chart-date-spacing="day""#));
        let x = positions(&output);
        assert_eq!(x.len(), 3);
        assert!(((x[2] - x[1]) / (x[1] - x[0]) - 4.0).abs() < 0.001);
        let reversed = plot_svg(&xml.replacen(
            "<c:baseTimeUnit",
            r#"<c:scaling><c:orientation val="maxMin"/></c:scaling><c:baseTimeUnit"#,
            1,
        ))
        .unwrap();
        let x = positions(&reversed);
        assert!(x[0] > x[1] && x[1] > x[2]);
        let unsupported = plot_svg(&xml.replace(">45101<", ">45101.5<")).unwrap();
        assert!(unsupported.contains(r#"data-chart-date-spacing="category""#));
    }

    #[test]
    fn separate_radial_groups_are_rendered_and_share_matching_legend_items() {
        let groups = [
            ("pieChart", "", &[5.0, 10.0][..], 0, 0),
            ("pieChart", "", &[1.0, 3.0][..], 0, 0),
        ];
        let svg = plot_svg(&combination(&groups, "")).unwrap();
        assert_eq!(svg.matches("data-chart-pie-group=").count(), 2);
        assert_eq!(svg.matches("data-point=").count(), 4);
        assert_eq!(svg.matches(">1</text>").count(), 1);
    }

    #[test]
    fn combined_groups_share_an_axis_over_the_union_of_saved_values() {
        let xml = combination(
            &[
                ("lineChart", "", &[2.0, 12.0], 1, 2),
                ("barChart", "", &[5.0, 10.0, 6.0], 1, 2),
            ],
            PRIMARY_AXES,
        );
        let svg = plot_svg(&xml).unwrap();
        assert_eq!(
            svg.matches(r#"data-axis-min="0" data-axis-max="12""#)
                .count(),
            2
        );
        assert!(!svg.contains("data-chart-secondary-axis"));
        assert!(svg.find(r#"<rect data-series="1""#).unwrap() < svg.find("<circle").unwrap());
        assert!(svg.contains(">Series 1</text>") && svg.contains(">Series 2</text>"));
    }

    #[test]
    fn combined_groups_use_their_own_numeric_axes() {
        let xml = combination(
            &[
                ("barChart", "", &[5.0, 10.0], 1, 2),
                ("lineChart", "", &[0.5, 1.0], 3, 4),
            ],
            &format!("{PRIMARY_AXES}{SECONDARY_AXES}"),
        );
        let svg = plot_svg(&xml).unwrap();
        assert!(
            svg.contains(r#"data-chart-secondary-axis="true" data-axis-min="0" data-axis-max="1""#)
        );
        assert!(svg.contains(r#"data-axis-min="0" data-axis-max="10""#));
        let doc = parse_xml(&svg).unwrap();
        let bar = doc
            .descendants()
            .find(|node| node.attribute("data-value") == Some("5"))
            .unwrap();
        let marker = doc
            .descendants()
            .find(|node| node.tag_name().name() == "circle")
            .unwrap();
        assert_eq!(bar.attribute("y"), marker.attribute("cy"));
    }

    #[test]
    fn a_plot_with_a_dangling_explicit_axis_declines_the_chart() {
        let xml = combination(&[("lineChart", "", &[2.0, 4.0], 1, 22)], PRIMARY_AXES);
        assert!(plot_svg(&xml).is_none());
        let duplicated = format!("{PRIMARY_AXES}<c:valAx><c:axId val='2'/></c:valAx>");
        let xml = combination(&[("lineChart", "", &[2.0, 4.0], 1, 2)], &duplicated);
        assert!(plot_svg(&xml).is_none());
    }

    #[test]
    fn horizontal_bars_and_vertical_strokes_require_separate_axes() {
        let horizontal = r#"<c:barDir val="bar"/>"#;
        let mut groups = [
            ("barChart", horizontal, &[5.0, 10.0][..], 1, 2),
            ("lineChart", "", &[0.5, 1.0][..], 1, 2),
        ];
        assert!(plot_svg(&combination(&groups, PRIMARY_AXES)).is_none());
        groups[1].3 = 3;
        groups[1].4 = 4;
        assert!(plot_svg(&combination(
            &groups,
            &format!("{PRIMARY_AXES}{SECONDARY_AXES}")
        ))
        .is_some());
    }

    #[test]
    fn combination_keeps_radial_points_and_categorical_bars() {
        let xml = combination(
            &[
                ("barChart", "", &[5.0, 10.0], 1, 2),
                ("pieChart", "", &[1.0, 3.0], 0, 0),
            ],
            PRIMARY_AXES,
        );
        let svg = plot_svg(&xml).unwrap();
        assert!(svg.find("<path").unwrap() < svg.find(r#"<rect data-series="0""#).unwrap());
        assert!(svg.contains(r#"data-axis-min="0" data-axis-max="10""#));
    }

    fn numeric_scatter_plot(x_axis: u32, y_axis: u32, values: &[(f64, f64)]) -> String {
        let mut horizontal = String::new();
        let mut vertical = String::new();
        for (index, &(x, y)) in values.iter().enumerate() {
            write!(horizontal, r#"<c:pt idx="{index}"><c:v>{x}</c:v></c:pt>"#).unwrap();
            write!(vertical, r#"<c:pt idx="{index}"><c:v>{y}</c:v></c:pt>"#).unwrap();
        }
        format!(
            r#"<c:scatterChart><c:ser><c:xVal><c:numLit>{horizontal}</c:numLit></c:xVal><c:yVal><c:numLit>{vertical}</c:numLit></c:yVal></c:ser><c:axId val="{x_axis}"/><c:axId val="{y_axis}"/></c:scatterChart>"#
        )
    }

    #[test]
    fn a_scatter_overlay_on_a_categorical_axis_uses_fractional_ordinals() {
        let groups = numeric_scatter_plot(1, 2, &[(1.0, 8.0), (2.5, 4.0), (4.0, 0.0)]);
        let xml = combination(
            &[("lineChart", "", &[2.0, 4.0, 6.0, 8.0], 1, 2)],
            &format!("{groups}{PRIMARY_AXES}"),
        );
        let svg = plot_svg(&xml).unwrap();
        let doc = parse_xml(&svg).unwrap();
        let plotted: Vec<_> = doc
            .descendants()
            .filter(|node| node.attribute("data-x-value").is_some())
            .map(|node| node.attribute("cx").unwrap().parse::<f64>().unwrap())
            .collect();
        assert_eq!(plotted.len(), 3);
        let plot = doc
            .descendants()
            .find(|node| node.attribute("data-chart-series").is_some())
            .unwrap();
        let left = plot.attribute("x").unwrap().parse::<f64>().unwrap();
        let width = plot.attribute("width").unwrap().parse::<f64>().unwrap();
        for (coordinate, expected) in plotted.into_iter().zip([0.125, 0.5, 0.875]) {
            assert!((coordinate - left - width * expected).abs() < 0.001);
        }
    }

    #[test]
    fn a_numeric_scatter_axis_can_be_independent_of_categorical_bars() {
        let groups = numeric_scatter_plot(3, 4, &[(5.0, 50.0), (10.0, 100.0)]);
        let axes = r#"<c:valAx><c:axId val="3"/><c:axPos val="t"/><c:delete val="1"/><c:scaling><c:min val="0"/><c:max val="10"/></c:scaling></c:valAx><c:valAx><c:axId val="4"/><c:axPos val="r"/><c:scaling><c:min val="0"/><c:max val="100"/></c:scaling></c:valAx>"#;
        let xml = combination(
            &[("barChart", "", &[5.0, 10.0], 1, 2)],
            &format!("{groups}{PRIMARY_AXES}{axes}"),
        );
        let svg = plot_svg(&xml).unwrap();
        assert!(svg
            .contains(r#"data-chart-secondary-axis="true" data-axis-min="0" data-axis-max="100""#));
        let doc = parse_xml(&svg).unwrap();
        let bar = doc
            .descendants()
            .find(|node| node.attribute("data-value") == Some("5"))
            .unwrap();
        let mark = doc
            .descendants()
            .find(|node| node.attribute("data-x-value") == Some("5"))
            .unwrap();
        assert_eq!(bar.attribute("y"), mark.attribute("cy"));
    }

    #[test]
    fn signed_percent_bars_use_separate_stacks_and_keep_raw_points() {
        for direction in ["bar", "col"] {
            let xml = chart_xml(
                "barChart",
                &format!(r#"<c:barDir val="{direction}"/><c:grouping val="percentStacked"/>"#),
                &[&[2.0, -5.0, 0.0], &[6.0, -15.0, 0.0]],
                "",
            );
            let geometry = geometry(&xml);
            assert_eq!((geometry.min, geometry.max), (-1.0, 1.0));
            let p = &geometry.points[1];
            assert_eq!((p[0].raw, p[0].from, p[0].to), (Some(6.0), 0.25, 1.0));
            assert_eq!((p[1].raw, p[1].from, p[1].to), (Some(-15.0), -0.25, -1.0));
            assert_eq!((p[2].from, p[2].to), (0.0, 0.0));
            let svg = plot_svg(&xml).unwrap();
            assert!(svg.contains(r#"data-point="1" data-value="-15""#), "{svg}");
            assert!(svg.contains(">100%</text>"), "{svg}");
        }
    }

    #[test]
    fn line_and_area_stacks_use_the_prior_series_as_the_lower_edge() {
        for kind in ["lineChart", "areaChart"] {
            let xml = chart_xml(
                kind,
                r#"<c:grouping val="stacked"/>"#,
                &[&[2.0, 4.0], &[6.0, -1.0]],
                "",
            );
            let geometry = geometry(&xml);
            assert_eq!(geometry.max, 8.0);
            assert_eq!(
                (geometry.points[1][1].from, geometry.points[1][1].to),
                (4.0, 3.0)
            );
            let svg = plot_svg(&xml).unwrap();
            assert!(svg.contains(r#"data-point="0" data-value="6""#), "{svg}");
            assert_eq!(svg.contains(r#"data-area-series="1""#), kind == "areaChart");
        }
    }

    #[test]
    fn line_and_area_blank_modes_control_geometry_without_fabricating_point_values() {
        for kind in ["lineChart", "areaChart"] {
            let sparse = chart_xml(kind, "", &[&[4.0, 5.0, 8.0]], "")
                .replace(r#"<c:pt idx="1"><c:v>5</c:v></c:pt>"#, "")
                .replace("<c:numLit>", r#"<c:numLit><c:ptCount val="4"/>"#);
            for (mode, starts, links) in [("gap", 2, 0), ("span", 1, 1), ("zero", 1, 3)] {
                let xml = sparse.replace(
                    "</c:chart>",
                    &format!(r#"<c:dispBlanksAs val="{mode}"/></c:chart>"#),
                );
                let svg = plot_svg(&xml).unwrap();
                let dom = roxmltree::Document::parse(&svg).unwrap();
                let path = dom
                    .descendants()
                    .find(|node| node.attribute("stroke-width") == Some("1.750"))
                    .unwrap()
                    .attribute("d")
                    .unwrap();
                assert_eq!(
                    path.split_whitespace().filter(|part| *part == "M").count(),
                    starts
                );
                assert_eq!(
                    path.split_whitespace().filter(|part| *part == "L").count(),
                    links
                );
                assert_eq!(
                    dom.descendants()
                        .filter(|node| node.attribute("data-value").is_some())
                        .count(),
                    2
                );
                assert_eq!(
                    svg.contains(r#"data-area-series="0""#),
                    kind == "areaChart" && mode != "gap",
                );
                if mode == "zero" {
                    let points = &geometry(&xml).points[0];
                    assert_eq!((points[1].raw, points[1].to), (None, 0.0));
                    assert_eq!((points[3].raw, points[3].to), (None, 0.0));
                }
                if mode != "gap" {
                    assert!(plot_svg(&xml.replace(">8</c:v>", ">bad</c:v>")).is_none());
                }
            }
        }
    }

    #[test]
    fn linked_manual_axis_clips_series_and_ignores_unrelated_value_axis() {
        let axes = r#"
            <c:catAx><c:axId val="5"/><c:scaling><c:orientation val="maxMin"/></c:scaling><c:crossesAt val="3"/></c:catAx>
            <c:valAx><c:axId val="6"/><c:scaling><c:min val="2"/><c:max val="8"/></c:scaling></c:valAx>
            <c:valAx><c:axId val="7"/><c:scaling><c:logBase val="10"/></c:scaling></c:valAx>"#;
        let xml = chart_xml(
            "lineChart",
            r#"<c:axId val="5"/><c:axId val="6"/>"#,
            &[&[0.0, 5.0, 10.0]],
            axes,
        );
        let values = geometry(&xml);
        assert_eq!((values.min, values.max, values.cross), (2.0, 8.0, 3.0));
        let svg = plot_svg(&xml).unwrap();
        assert!(
            svg.contains(r#"data-axis-min="2" data-axis-max="8""#),
            "{svg}"
        );
        assert!(svg.contains(r#"overflow="hidden""#), "{svg}");
        assert!(svg.contains(r#"data-point="2" data-value="10""#), "{svg}");
        assert!(plot_svg(&xml.replace(r#"<c:max val="8"/>"#, r#"<c:max val="1"/>"#)).is_none());
    }

    #[test]
    fn doughnut_keeps_the_saved_hole_rotation_and_point_color() {
        let options = r#"<c:holeSize val="40"/><c:firstSliceAng val="90"/>"#;
        let xml = chart_xml("doughnutChart", options, &[&[1.0, 3.0]], "");
        let styled = xml.replace(
            "<c:ser>",
            &format!(
                r#"<c:ser><c:dPt><c:idx val="0"/><c:spPr><a:solidFill xmlns:a="{}"><a:srgbClr val="102030"/></a:solidFill></c:spPr></c:dPt>"#,
                DRAWING_NS[0]
            ),
        );
        let svg = plot_svg(&styled).unwrap();
        assert!(
            svg.contains(r#"data-point="0" data-value="1" d="M 241.900 85.500 A 67.500 67.500"#),
            "{svg}"
        );
        assert!(
            svg.contains(r##"A 27.000 27.000 0 0 0 201.400 85.500 Z" fill="#102030""##),
            "{svg}"
        );
        let single = plot_svg(&chart_xml("doughnutChart", options, &[&[4.0, 0.0]], "")).unwrap();
        assert!(
            single.contains(r#"data-value="4" fill-rule="evenodd""#),
            "{single}"
        );
        assert!(!single.contains("<circle"));
    }
}
