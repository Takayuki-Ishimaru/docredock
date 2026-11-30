use std::collections::BTreeMap;

use super::{child, is_on, Xml, EMU_PER_PIXEL};
use crate::{
    model::BoxError,
    sheet_layout::{px_height, px_width},
};

const SHEET_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/spreadsheetml/2006/main",
    "http://purl.oclc.org/ooxml/spreadsheetml/main",
];

pub(super) const MAX_COLUMNS: u32 = 16_384;
pub(super) const MAX_ROWS: u32 = 1_048_576;

struct Axis {
    default: i64,
    // Missing row records contribute zero visible height when zeroHeight is set.
    visible_default: i64,
    // Cumulative deviations through each explicit dimension, including hidden dimensions.
    deviations: Vec<(u32, i64, i64)>,
}

impl Axis {
    fn new(default: u32, sizes: BTreeMap<u32, (u32, bool)>, hidden_default: bool) -> Self {
        let default = i64::from(default) * EMU_PER_PIXEL;
        let visible_default = if hidden_default { 0 } else { default };
        let mut raw = 0;
        let mut visible = 0;
        let mut deviations = Vec::with_capacity(sizes.len());
        for (index, (size, hidden)) in sizes {
            let size = i64::from(size) * EMU_PER_PIXEL;
            raw += size - default;
            visible += if hidden { 0 } else { size } - visible_default;
            deviations.push((index, raw, visible));
        }
        Self {
            default,
            visible_default,
            deviations,
        }
    }

    fn start(&self, index: u32, visible: bool) -> i64 {
        let preceding = self.deviations.partition_point(|&(i, _, _)| i < index);
        let delta = preceding.checked_sub(1).map_or(0, |preceding| {
            let (_, raw, shown) = self.deviations[preceding];
            if visible {
                shown
            } else {
                raw
            }
        });
        let step = if visible {
            self.visible_default
        } else {
            self.default
        };
        i64::from(index) * step + delta
    }

    fn marker(&self, index: u32, offset: i64, visible: bool) -> i64 {
        let start = self.start(index, visible);
        if visible && self.start(index + 1, visible) == start {
            return start;
        }
        start + offset
    }
}

pub(super) struct Grid {
    columns: Axis,
    rows: Axis,
}

impl Grid {
    pub(super) fn from_worksheet(root: Xml<'_, '_>) -> Result<Self, BoxError> {
        if !super::is_element(root, SHEET_NS, "worksheet") {
            return Err("Excel drawing coordinates require a worksheet part.".into());
        }
        let format = child(root, SHEET_NS, "sheetFormatPr");
        let hidden_rows = format.is_some_and(|node| is_on(node.attribute("zeroHeight")));
        let default_column = format
            .and_then(|node| {
                number(node, "defaultColWidth")
                    .or_else(|| number(node, "baseColWidth").map(|size| size + 0.71))
            })
            .filter(|&size| size > 0.0 && size < 1_000_000.0)
            .unwrap_or(8.43);
        let default_row = format
            .and_then(|node| positive_size(node, "defaultRowHeight"))
            .unwrap_or(15.0);

        let mut columns = BTreeMap::new();
        if let Some(container) = child(root, SHEET_NS, "cols") {
            for col in container
                .children()
                .filter(|&node| super::is_element(node, SHEET_NS, "col"))
            {
                let start =
                    index(col, "min", MAX_COLUMNS).ok_or("Invalid worksheet column range.")?;
                let end = col
                    .attribute("max")
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or(start);
                if end < start || end > MAX_COLUMNS {
                    return Err("Invalid worksheet column range.".into());
                }
                let dimension = dimension(col, "width", default_column, px_width);
                for index in start..=end {
                    if columns.insert(index - 1, dimension).is_some() {
                        return Err("Duplicate worksheet column dimensions.".into());
                    }
                }
            }
        }
        let mut rows = BTreeMap::new();
        if let Some(container) = child(root, SHEET_NS, "sheetData") {
            let mut next_row = 0;
            for row in container
                .children()
                .filter(|&node| super::is_element(node, SHEET_NS, "row"))
            {
                let index =
                    crate::sheet_layout::resolve_index(row.attribute("r"), next_row, MAX_ROWS)
                        .ok_or("Invalid worksheet row index.")?;
                next_row = index + 1;
                rows.insert(index, dimension(row, "ht", default_row, px_height));
            }
        }
        Ok(Self {
            columns: Axis::new(px_width(default_column), columns, false),
            rows: Axis::new(px_height(default_row), rows, hidden_rows),
        })
    }

    pub(super) fn position(
        &self,
        column: u32,
        row: u32,
        column_offset: i64,
        row_offset: i64,
        visible: bool,
    ) -> (i64, i64) {
        (
            self.columns.marker(column, column_offset, visible),
            self.rows.marker(row, row_offset, visible),
        )
    }
}

fn index(node: Xml<'_, '_>, name: &str, max: u32) -> Option<u32> {
    let value = node.attribute(name)?.parse::<u32>().ok()?;
    (1..=max).contains(&value).then_some(value)
}

fn size(node: Xml<'_, '_>, name: &str) -> Option<f64> {
    number(node, name).filter(|size| (0.0..1_000_000.0).contains(size))
}

fn number(node: Xml<'_, '_>, name: &str) -> Option<f64> {
    node.attribute(name)?
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|size| size.is_finite())
}

fn positive_size(node: Xml<'_, '_>, name: &str) -> Option<f64> {
    size(node, name).filter(|&size| size > 0.0)
}

fn dimension(node: Xml<'_, '_>, name: &str, default: f64, pixels: fn(f64) -> u32) -> (u32, bool) {
    let size = size(node, name).unwrap_or(default);
    (
        if size == 0.0 { 0 } else { pixels(size) },
        is_on(node.attribute("hidden")) || size == 0.0,
    )
}
