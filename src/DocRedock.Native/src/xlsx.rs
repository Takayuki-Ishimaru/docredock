//! XLSX hyperlink rectangle resolution.
mod link_coverage;

use std::collections::{BTreeSet, HashMap};
use std::mem::{align_of, size_of};

const MAX_ROWS: i32 = 1_048_576;
const MAX_COLUMNS: i32 = 16_384;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub row: i32,
    pub column: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub min_row: i32,
    pub max_row: i32,
    pub min_column: i32,
    pub max_column: i32,
}

#[derive(Clone, Copy)]
struct ValidArea {
    min_row: i32,
    end_row: i32,
    min_column: i32,
    max_column: i32,
    original_id: i32,
}

#[derive(Clone, Copy)]
struct Event {
    row: i32,
    index: usize,
    add: bool,
}

/// Resolve each input cell to the last input rectangle containing it.
///
/// # Safety
/// For each positive count, its pointer must reference that many properly aligned,
/// initialized elements readable for this call; `winners` must reference `cell_count`
/// writable `i32`s. The input and output regions must not overlap. Null pointers are
/// accepted when their corresponding count is zero. Lengths are checked for address
/// space overflow before slices are formed.
#[no_mangle]
pub unsafe extern "C" fn dr_xlsx_resolve_hyperlinks(
    cells: *const Cell,
    cell_count: i32,
    areas: *const Area,
    area_count: i32,
    winners: *mut i32,
) -> i32 {
    if cell_count < 0 || area_count < 0 {
        return -1;
    }
    let nc = cell_count as usize;
    let na = area_count as usize;
    if !valid_region(cells, nc, size_of::<Cell>(), align_of::<Cell>())
        || !valid_region(areas, na, size_of::<Area>(), align_of::<Area>())
        || !valid_region(
            winners.cast_const(),
            nc,
            size_of::<i32>(),
            align_of::<i32>(),
        )
    {
        return -1;
    }
    if nc == 0 {
        return 0;
    }
    let cs = unsafe { std::slice::from_raw_parts(cells, nc) };
    let ars = if na == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(areas, na) }
    };
    let out = unsafe { std::slice::from_raw_parts_mut(winners, nc) };
    out.fill(-1);
    if na == 0 {
        return 0;
    }

    let mut valid = Vec::new();
    for (id, a) in ars.iter().enumerate() {
        if a.min_row < 1
            || a.min_row > MAX_ROWS
            || a.min_column < 1
            || a.min_column > MAX_COLUMNS
            || a.max_row < a.min_row
            || a.max_column < a.min_column
        {
            continue;
        }
        valid.push(ValidArea {
            min_row: a.min_row,
            end_row: a.max_row.min(MAX_ROWS) + 1,
            min_column: a.min_column,
            max_column: a.max_column.min(MAX_COLUMNS),
            original_id: id as i32,
        });
    }
    if valid.is_empty() {
        return 0;
    }
    if let [area] = valid.as_slice() {
        for (cell, winner) in cs.iter().zip(out) {
            if (area.min_row..area.end_row).contains(&cell.row)
                && (area.min_column..=area.max_column).contains(&cell.column)
            {
                *winner = area.original_id;
            }
        }
        return 0;
    }

    let mut events = Vec::with_capacity(valid.len().saturating_mul(2));
    for (i, a) in valid.iter().enumerate() {
        events.push(Event {
            row: a.min_row,
            index: i,
            add: true,
        });
        events.push(Event {
            row: a.end_row,
            index: i,
            add: false,
        });
    }
    events.sort_unstable_by_key(|e| (e.row, e.add));

    // Preserve the common already-row-ordered input without allocating an index sort.
    let ordered = cs.windows(2).all(|w| w[0].row <= w[1].row);
    let mut order: Vec<usize> = if ordered {
        Vec::new()
    } else {
        (0..nc).collect()
    };
    if !ordered {
        order.sort_unstable_by_key(|&i| (cs[i].row, i));
    }
    let mut tree: HashMap<usize, BTreeSet<i32>> = HashMap::new();
    let mut next = 0;
    let mut visit = |ci: usize| {
        let c = cs[ci];
        if c.row < 1 || c.row > MAX_ROWS {
            return;
        }
        while next < events.len() && events[next].row <= c.row {
            let e = events[next];
            next += 1;
            let a = valid[e.index];
            update(
                &mut tree,
                1,
                1,
                MAX_COLUMNS,
                a.min_column,
                a.max_column,
                a.original_id,
                e.add,
            );
        }
        if !tree.is_empty() && (1..=MAX_COLUMNS).contains(&c.column) {
            out[ci] = query(&tree, 1, 1, MAX_COLUMNS, c.column, -1);
        }
    };
    if ordered {
        for ci in 0..nc {
            visit(ci);
        }
    } else {
        for &ci in &order {
            visit(ci);
        }
    }
    0
}

fn valid_region<T>(p: *const T, len: usize, element_size: usize, alignment: usize) -> bool {
    if len == 0 {
        return true;
    }
    if p.is_null() || (p as usize) % alignment != 0 {
        return false;
    }
    len.checked_mul(element_size).is_some_and(|bytes| {
        bytes <= isize::MAX as usize && (p as usize).checked_add(bytes).is_some()
    })
}

fn update(
    tree: &mut HashMap<usize, BTreeSet<i32>>,
    node: usize,
    low: i32,
    high: i32,
    from: i32,
    to: i32,
    id: i32,
    add: bool,
) {
    if from <= low && high <= to {
        if add {
            tree.entry(node).or_default().insert(id);
        } else if let Some(active) = tree.get_mut(&node) {
            active.remove(&id);
            if active.is_empty() {
                tree.remove(&node);
            }
        }
        return;
    }
    let mid = low + (high - low) / 2;
    if from <= mid {
        update(tree, node * 2, low, mid, from, to, id, add);
    }
    if to > mid {
        update(tree, node * 2 + 1, mid + 1, high, from, to, id, add);
    }
}

fn query(
    tree: &HashMap<usize, BTreeSet<i32>>,
    node: usize,
    low: i32,
    high: i32,
    column: i32,
    mut best: i32,
) -> i32 {
    if let Some(ids) = tree.get(&node) {
        if let Some(&id) = ids.iter().next_back() {
            best = best.max(id);
        }
    }
    if low == high {
        return best;
    }
    let mid = low + (high - low) / 2;
    if column <= mid {
        query(tree, node * 2, low, mid, column, best)
    } else {
        query(tree, node * 2 + 1, mid + 1, high, column, best)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;
    fn run(c: &[Cell], a: &[Area]) -> Vec<i32> {
        let mut out = vec![99; c.len()];
        let cp = if c.is_empty() {
            ptr::null()
        } else {
            c.as_ptr()
        };
        let ap = if a.is_empty() {
            ptr::null()
        } else {
            a.as_ptr()
        };
        let op = if out.is_empty() {
            ptr::null_mut()
        } else {
            out.as_mut_ptr()
        };
        assert_eq!(
            unsafe { dr_xlsx_resolve_hyperlinks(cp, c.len() as i32, ap, a.len() as i32, op) },
            0
        );
        out
    }
    fn cell(row: i32, column: i32) -> Cell {
        Cell { row, column }
    }
    fn area(min_row: i32, max_row: i32, min_column: i32, max_column: i32) -> Area {
        Area {
            min_row,
            max_row,
            min_column,
            max_column,
        }
    }

    #[test]
    fn overlap_last_area_wins_and_preserves_original_ids() {
        let cells = [cell(2, 2), cell(3, 3), cell(1, 1), cell(2, 2)];
        let areas = [
            area(1, 4, 1, 4),
            area(-1, 9, 1, 4),
            area(2, 3, 2, 3),
            area(2, 2, 2, 2),
        ];
        assert_eq!(run(&cells, &areas), vec![3, 2, 0, 3]);
    }
    #[test]
    fn invalid_clipped_and_edges() {
        let cells = [
            cell(1, 1),
            cell(MAX_ROWS, MAX_COLUMNS),
            cell(MAX_ROWS + 1, 1),
            cell(1, MAX_COLUMNS + 1),
            cell(2, 2),
        ];
        let areas = [
            area(0, 5, 1, 1),
            area(1, MAX_ROWS + 9, MAX_COLUMNS, MAX_COLUMNS + 9),
            area(3, 2, 1, 2),
            area(1, 1, 0, 2),
        ];
        assert_eq!(run(&cells, &areas), vec![-1, 1, -1, -1, -1]);
    }
    #[test]
    fn unsorted_duplicate_cells_and_empty_inputs() {
        let cells = [cell(9, 4), cell(1, 4), cell(9, 4), cell(2, 4), cell(1, 5)];
        let areas = [area(2, 9, 4, 4), area(1, 1, 4, 5)];
        assert_eq!(run(&cells, &areas), vec![0, 1, 0, 0, 1]);
        assert!(run(&[], &areas).is_empty());
        assert_eq!(run(&[cell(1, 1)], &[]), vec![-1]);
        assert!(run(&[], &[]).is_empty());
    }
    #[test]
    fn full_sheet_area() {
        let cells = [cell(1, 1), cell(MAX_ROWS, MAX_COLUMNS), cell(500, 900)];
        assert_eq!(
            run(&cells, &[area(1, MAX_ROWS, 1, MAX_COLUMNS)]),
            vec![0, 0, 0]
        );
    }
    #[test]
    fn randomized_matches_scalar_last_match() {
        let mut seed = 0x1234_5678u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed
        };
        for _ in 0..100 {
            let mut areas = Vec::new();
            for _ in 0..25 {
                let r = (next() % 20) as i32;
                let r2 = (next() % 20) as i32;
                let c = (next() % 20) as i32;
                let c2 = (next() % 20) as i32;
                areas.push(area(r.min(r2), r.max(r2), c.min(c2), c.max(c2)));
            }
            let cells: Vec<Cell> = (0..80)
                .map(|_| cell((next() % 23) as i32, (next() % 23) as i32))
                .collect();
            let got = run(&cells, &areas);
            let expected: Vec<i32> = cells
                .iter()
                .map(|p| {
                    areas
                        .iter()
                        .enumerate()
                        .filter(|(_, a)| {
                            a.min_row >= 1
                                && a.min_column >= 1
                                && p.row >= a.min_row
                                && p.row <= a.max_row.min(MAX_ROWS)
                                && p.column >= a.min_column.max(1)
                                && p.column <= a.max_column.min(MAX_COLUMNS)
                                && a.min_row <= MAX_ROWS
                                && a.min_column <= MAX_COLUMNS
                                && a.max_row >= a.min_row
                                && a.max_column >= a.min_column
                        })
                        .map(|(i, _)| i as i32)
                        .last()
                        .unwrap_or(-1)
                })
                .collect();
            assert_eq!(got, expected);
        }
    }
    #[test]
    fn rejects_bad_lengths_and_null_nonempty() {
        assert_eq!(
            unsafe { dr_xlsx_resolve_hyperlinks(ptr::null(), 1, ptr::null(), 0, ptr::null_mut()) },
            -1
        );
        assert_eq!(
            unsafe { dr_xlsx_resolve_hyperlinks(ptr::null(), -1, ptr::null(), 0, ptr::null_mut()) },
            -1
        );
        assert_eq!(
            unsafe { dr_xlsx_resolve_hyperlinks(ptr::null(), 0, ptr::null(), -1, ptr::null_mut()) },
            -1
        );
    }
}
