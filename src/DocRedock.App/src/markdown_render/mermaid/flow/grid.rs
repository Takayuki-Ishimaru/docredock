//! Grid placement and measurement for a diagram's direct siblings.

use std::collections::BTreeMap;

const MAX_ITEMS: usize = 400;
const MAX_DIM: f64 = 8192.0;
const MAX_GAP: f64 = 1024.0;
const MAX_COORD: u64 = 9_007_199_254_740_991;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Horizontal {
    Left,
    #[default]
    Center,
    Right,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Vertical {
    Top,
    #[default]
    Center,
    Bottom,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Placement {
    pub(super) row: Option<i64>,
    pub(super) column: Option<i64>,
    pub(super) horizontal: Horizontal,
    pub(super) vertical: Vertical,
}

#[derive(Default)]
struct Track {
    size: f64,
    origin: f64,
}

fn track_origins(tracks: &mut BTreeMap<i64, Track>, gap: f64) {
    let mut origin = 0.0;
    for track in tracks.values_mut() {
        track.origin = origin;
        origin += track.size + gap;
    }
}

fn stack_size(items: &[(Placement, [f64; 2])], stack: &[usize], gap: f64) -> [f64; 2] {
    let mut width = 0.0_f64;
    let mut height = gap * (stack.len() - 1) as f64;
    for &index in stack {
        let [w, h] = items[index].1;
        width = width.max(w);
        height += h;
    }
    [width, height]
}

pub(super) fn measure(
    items: &[(Placement, [f64; 2])],
    columns: usize,
    [column_gap, row_gap, cell_gap]: [f64; 3],
) -> Result<Vec<[f64; 2]>, &'static str> {
    if items.len() > MAX_ITEMS || columns > MAX_ITEMS {
        return Err("Mermaid grid has too many items or columns");
    }
    if [column_gap, row_gap, cell_gap]
        .iter()
        .any(|gap| !(0.0..=MAX_GAP).contains(gap))
    {
        return Err("Invalid Mermaid grid spacing");
    }
    // Explicit cells are reserved before any omitted coordinate is filled.
    let mut cells = BTreeMap::<(i64, i64), Vec<usize>>::new();
    for (index, (placement, size)) in items.iter().enumerate() {
        if size
            .iter()
            .any(|dimension| !(0.0..=MAX_DIM).contains(dimension))
            || [placement.row, placement.column]
                .into_iter()
                .flatten()
                .any(|coordinate| coordinate.unsigned_abs() > MAX_COORD)
        {
            return Err("Mermaid grid coordinates or dimensions exceed the supported range");
        }
        if let (Some(row), Some(column)) = (placement.row, placement.column) {
            cells.entry((row, column)).or_default().push(index);
        }
    }

    let columns = if columns == 0 {
        (items.len() as f64).sqrt().ceil().max(1.0) as usize
    } else {
        columns
    };
    let mut next = 0;
    for (index, (placement, _)) in items.iter().enumerate() {
        let cell = match (placement.row, placement.column) {
            (Some(_), Some(_)) => continue,
            (Some(row), None) => {
                let mut column = 1;
                while cells.contains_key(&(row, column)) {
                    column += 1;
                }
                (row, column)
            }
            (None, Some(column)) => {
                let mut row = 1;
                while cells.contains_key(&(row, column)) {
                    row += 1;
                }
                (row, column)
            }
            (None, None) => loop {
                let cell = ((next / columns + 1) as i64, (next % columns + 1) as i64);
                next += 1;
                if !cells.contains_key(&cell) {
                    break cell;
                }
            },
        };
        cells.entry(cell).or_default().push(index);
    }

    let mut rows = BTreeMap::<i64, Track>::new();
    let mut columns = BTreeMap::<i64, Track>::new();
    for (&(row, column), stack) in &cells {
        let vertical = items[stack[0]].0.vertical;
        if stack
            .iter()
            .any(|&index| items[index].0.vertical != vertical)
        {
            return Err("Mermaid grid cell has conflicting vertical alignment");
        }
        let [width, height] = stack_size(items, stack, cell_gap);
        let row = rows.entry(row).or_default();
        row.size = row.size.max(height);
        let column = columns.entry(column).or_default();
        column.size = column.size.max(width);
    }
    // Only occupied tracks contribute to the drawing, regardless of coordinate magnitude.
    track_origins(&mut rows, row_gap);
    track_origins(&mut columns, column_gap);
    let mut origins = vec![[0.0; 2]; items.len()];
    for ((row, column), stack) in cells {
        let (row, column) = (&rows[&row], &columns[&column]);
        let vertical = match items[stack[0]].0.vertical {
            Vertical::Top => 0.0,
            Vertical::Center => 0.5,
            Vertical::Bottom => 1.0,
        };
        let height = stack_size(items, &stack, cell_gap)[1];
        let mut y = row.origin + (row.size - height) * vertical;
        for index in stack {
            let (placement, [width, height]) = items[index];
            let horizontal = match placement.horizontal {
                Horizontal::Left => 0.0,
                Horizontal::Center => 0.5,
                Horizontal::Right => 1.0,
            };
            origins[index] = [column.origin + (column.size - width) * horizontal, y];
            y += height + cell_gap;
        }
    }
    Ok(origins)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(row: Option<i64>, column: Option<i64>) -> Placement {
        Placement {
            row,
            column,
            ..Placement::default()
        }
    }

    fn aligned(
        row: Option<i64>,
        column: Option<i64>,
        horizontal: Horizontal,
        vertical: Vertical,
    ) -> Placement {
        Placement {
            row,
            column,
            horizontal,
            vertical,
        }
    }

    #[test]
    fn defaults_are_center() {
        assert_eq!(Horizontal::default(), Horizontal::Center);
        assert_eq!(Vertical::default(), Vertical::Center);
        let placement = Placement::default();
        assert_eq!(placement.row, None);
        assert_eq!(placement.column, None);
        assert_eq!(placement.horizontal, Horizontal::Center);
        assert_eq!(placement.vertical, Vertical::Center);
    }

    #[test]
    fn interleaved_conditional_and_auto_reserve_cells() {
        let items = vec![
            (at(Some(1), Some(1)), [10.0, 10.0]),
            (at(Some(1), None), [10.0, 10.0]),
            (at(None, Some(1)), [10.0, 10.0]),
            (at(None, None), [10.0, 10.0]),
            (at(None, None), [10.0, 10.0]),
        ];
        let origins = measure(&items, 2, [1.0, 2.0, 0.0]).unwrap();
        assert_eq!(origins[0], [0.0, 0.0]);
        assert_eq!(origins[1], [11.0, 0.0]);
        assert_eq!(origins[2], [0.0, 12.0]);
        assert_eq!(origins[3], [11.0, 12.0]);
        assert_eq!(origins[4], [0.0, 24.0]);
    }

    #[test]
    fn irregular_signed_tracks_skip_empty_tracks() {
        let items = vec![
            (at(Some(-5), Some(-3)), [10.0, 20.0]),
            (at(Some(0), Some(7)), [30.0, 5.0]),
            (at(Some(2), Some(7)), [10.0, 5.0]),
        ];
        let origins = measure(&items, 0, [4.0, 3.0, 0.0]).unwrap();
        assert_eq!(origins[0], [0.0, 0.0]);
        assert_eq!(origins[1], [14.0, 23.0]);
        assert_eq!(origins[2], [24.0, 31.0]);
    }

    #[test]
    fn explicit_and_automatic_column_counts() {
        let items = vec![
            (at(None, None), [1.0, 1.0]),
            (at(None, None), [1.0, 1.0]),
            (at(None, None), [1.0, 1.0]),
            (at(None, None), [1.0, 1.0]),
            (at(None, None), [1.0, 1.0]),
        ];
        let origins = measure(&items, 2, [1.0, 1.0, 0.0]).unwrap();
        assert_eq!(origins[2], [0.0, 2.0]);
        assert_eq!(origins[4], [0.0, 4.0]);
        let origins = measure(&items, 0, [1.0, 1.0, 0.0]).unwrap();
        assert_eq!(origins[2], [4.0, 0.0]);
        assert_eq!(origins[4], [2.0, 2.0]);
    }

    #[test]
    fn alignment_and_stack_with_gaps() {
        let items = vec![
            (
                aligned(Some(1), Some(1), Horizontal::Left, Vertical::Top),
                [10.0, 10.0],
            ),
            (
                aligned(Some(1), Some(1), Horizontal::Right, Vertical::Top),
                [4.0, 6.0],
            ),
            (
                aligned(Some(1), Some(2), Horizontal::Right, Vertical::Bottom),
                [4.0, 4.0],
            ),
        ];
        let origins = measure(&items, 0, [2.0, 3.0, 5.0]).unwrap();
        assert_eq!(origins[0], [0.0, 0.0]);
        assert_eq!(origins[1], [6.0, 15.0]);
        assert_eq!(origins[2], [12.0, 17.0]);
    }

    #[test]
    fn conflicting_vertical_alignment_in_stack_is_rejected() {
        let items = vec![
            (
                aligned(Some(1), Some(1), Horizontal::Center, Vertical::Top),
                [1.0, 1.0],
            ),
            (
                aligned(Some(1), Some(1), Horizontal::Center, Vertical::Bottom),
                [1.0, 1.0],
            ),
        ];
        assert!(measure(&items, 0, [0.0, 0.0, 0.0]).is_err());
        let same = vec![
            (
                aligned(Some(1), Some(1), Horizontal::Left, Vertical::Top),
                [1.0, 1.0],
            ),
            (
                aligned(Some(1), Some(1), Horizontal::Right, Vertical::Top),
                [1.0, 1.0],
            ),
        ];
        assert!(measure(&same, 0, [0.0, 0.0, 0.0]).is_ok());
    }

    #[test]
    fn malformed_inputs_are_rejected() {
        let base = at(Some(1), Some(1));
        assert!(measure(&[(base, [f64::NAN, 1.0])], 0, [0.0, 0.0, 0.0]).is_err());
        assert!(measure(&[(base, [f64::INFINITY, 1.0])], 0, [0.0, 0.0, 0.0]).is_err());
        assert!(measure(&[(base, [-0.5, 1.0])], 0, [0.0, 0.0, 0.0]).is_err());
        assert!(measure(&[(base, [8192.0, 8192.0001])], 0, [0.0, 0.0, 0.0]).is_err());
        assert!(measure(&[(base, [1.0, 1.0])], 0, [0.0, 1024.5, 0.0]).is_err());
        assert!(measure(&[(base, [1.0, 1.0])], 0, [-1.0, 0.0, 0.0]).is_err());
        assert!(measure(&[(base, [1.0, 1.0])], 401, [0.0, 0.0, 0.0]).is_err());
        let huge = at(Some(9_007_199_254_740_992), Some(1));
        assert!(measure(&[(huge, [1.0, 1.0])], 0, [0.0, 0.0, 0.0]).is_err());
        let edge = at(Some(-9_007_199_254_740_991), Some(9_007_199_254_740_991));
        assert!(measure(&[(edge, [1.0, 1.0])], 0, [0.0, 0.0, 0.0]).is_ok());
        let too_many = vec![(at(None, None), [1.0, 1.0]); MAX_ITEMS + 1];
        assert!(measure(&too_many, 0, [0.0, 0.0, 0.0]).is_err());
        let capped = vec![(at(None, None), [1.0, 1.0]); MAX_ITEMS];
        assert_eq!(
            measure(&capped, 0, [0.0, 0.0, 0.0]).unwrap().len(),
            MAX_ITEMS
        );
    }

    #[test]
    fn auto_starts_at_one_and_stack_gap_applies() {
        let items = vec![
            (at(Some(0), Some(0)), [5.0, 5.0]),
            (at(None, None), [1.0, 1.0]),
            (at(Some(1), Some(1)), [2.0, 2.0]),
            (at(Some(1), Some(1)), [1.0, 1.0]),
        ];
        let origins = measure(&items, 0, [4.0, 3.0, 3.0]).unwrap();
        assert_eq!(origins[0], [0.0, 0.0]);
        assert_eq!(origins[1], [15.0, 10.5]);
        assert_eq!(origins[2], [9.0, 8.0]);
        assert_eq!(origins[3], [9.5, 13.0]);
    }

    #[test]
    fn empty_returns_empty() {
        assert_eq!(
            measure(&[], 0, [0.0, 0.0, 0.0]).unwrap(),
            Vec::<[f64; 2]>::new()
        );
        assert_eq!(measure(&[], 3, [1.0, 1.0, 1.0]).unwrap().len(), 0);
    }

    #[test]
    fn automatic_placement_respects_source_order_of_partial_and_unconstrained_items() {
        let placements = [
            at(None, None),
            at(Some(1), None),
            at(None, Some(1)),
            at(Some(1), Some(1)),
        ];
        let items = placements.map(|placement| (placement, [10.0; 2]));
        assert_eq!(
            measure(&items, 2, [0.0; 3]).unwrap(),
            [[10.0, 0.0], [20.0, 0.0], [0.0, 10.0], [0.0, 0.0]]
        );
    }

    #[test]
    fn equal_partial_placements_use_distinct_cells() {
        for (placement, next) in [
            (at(Some(1), None), [10.0, 0.0]),
            (at(None, Some(1)), [0.0, 10.0]),
        ] {
            assert_eq!(
                measure(&[(placement, [10.0; 2]); 2], 0, [0.0; 3]).unwrap(),
                [[0.0, 0.0], next]
            );
        }
    }
}
