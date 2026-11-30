use std::mem::size_of;
use std::slice;

const INVALID_ABI: i32 = -1;
const INVALID_CELL_SPANS: i32 = 1;
const ROW_WIDTH_OVERFLOW: i32 = 2;
const EMPTY_WIDTH: i32 = 3;
const COLUMN_OVERRUN: i32 = 4;
const MISSING_VERTICAL_ORIGIN: i32 = 5;
const MISMATCHED_VERTICAL_ORIGIN: i32 = 6;
const ROW_SPAN_OVERRUN: i32 = 7;
const OVERLAPPING_SPANS: i32 = 8;
const INCONSISTENT_WIDTH: i32 = 9;
const UNASSIGNED_SLOT: i32 = 10;

#[repr(C)]
pub struct CellSpan {
    pub columns: i32,
    pub rows: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct GridSlot {
    pub origin_row: i32,
    pub origin_cell: i32,
    pub is_continuation: i32,
}

const EMPTY_SLOT: GridSlot = GridSlot {
    origin_row: -1,
    origin_cell: -1,
    is_continuation: 0,
};

/// Expands the physical cells into a row-major grid using a caller-owned buffer.
/// A null output with zero capacity validates spans and reports width without
/// writing slots. On any layout error the output slots must be discarded.
///
/// # Safety
/// For each nonempty input, its pointer must refer to the specified count of
/// initialized elements throughout the call. The output must be writable for
/// its capacity, and width must refer to one writable i32. The two writable
/// regions must be disjoint from each other and from both inputs.
#[no_mangle]
pub unsafe extern "C" fn dr_expand_table_grid(
    spans: *const CellSpan,
    span_count: i32,
    rows: *const i32,
    row_count: i32,
    output: *mut GridSlot,
    capacity: i32,
    width: *mut i32,
) -> i32 {
    let (Ok(span_count), Ok(row_count), Ok(capacity)) = (
        usize::try_from(span_count),
        usize::try_from(row_count),
        usize::try_from(capacity),
    ) else {
        return INVALID_ABI;
    };
    let (Some(span_region), Some(row_region), Some(output_region), Some(width_region)) = (
        region(spans, span_count),
        region(rows, row_count),
        region(output.cast_const(), capacity),
        region(width.cast_const(), 1),
    ) else {
        return INVALID_ABI;
    };
    if output_region.overlaps(span_region)
        || output_region.overlaps(row_region)
        || output_region.overlaps(width_region)
        || width_region.overlaps(span_region)
        || width_region.overlaps(row_region)
    {
        return INVALID_ABI;
    }

    let spans = if span_count == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(spans, span_count) }
    };
    let rows = if row_count == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(rows, row_count) }
    };
    let represented_spans = rows.iter().try_fold(0usize, |sum, &count| {
        let count = usize::try_from(count).ok()?;
        sum.checked_add(count)
    });
    if represented_spans != Some(span_count) {
        return INVALID_ABI;
    }

    let grid_width = match measure_width(spans, rows) {
        Ok(value) => value,
        Err(code) => return code,
    };
    if output.is_null() {
        unsafe { width.write(grid_width) };
        return 0;
    }

    let grid_width = grid_width as usize;
    if row_count.checked_mul(grid_width) != Some(capacity) {
        return INVALID_ABI;
    }
    unsafe { width.write(grid_width as i32) };
    if capacity == 0 {
        return 0;
    }
    // Initialize before forming a slice, since an FFI caller may have reserved
    // the output storage without writing to it.
    for index in 0..capacity {
        unsafe { output.add(index).write(EMPTY_SLOT) };
    }
    let slots = unsafe { slice::from_raw_parts_mut(output, capacity) };
    expand(spans, rows, grid_width, slots)
}

#[derive(Clone, Copy)]
struct Region {
    start: usize,
    end: usize,
}

impl Region {
    fn overlaps(self, other: Self) -> bool {
        self.start < other.end && other.start < self.end
    }
}

fn region<T>(pointer: *const T, count: usize) -> Option<Region> {
    if count == 0 {
        return Some(Region { start: 0, end: 0 });
    }
    if pointer.is_null() || !pointer.is_aligned() {
        return None;
    }
    let bytes = count.checked_mul(size_of::<T>())?;
    if bytes > isize::MAX as usize {
        return None;
    }
    let start = pointer as usize;
    Some(Region {
        start,
        end: start.checked_add(bytes)?,
    })
}

fn measure_width(mut spans: &[CellSpan], rows: &[i32]) -> Result<i32, i32> {
    let mut width = 0;
    for &count in rows {
        let (row, remaining) = spans.split_at(count as usize);
        spans = remaining;
        let mut row_width = 0_i32;
        for cell in row {
            if cell.columns < 1 || cell.rows < 0 {
                return Err(INVALID_CELL_SPANS);
            }
            row_width = row_width
                .checked_add(cell.columns)
                .ok_or(ROW_WIDTH_OVERFLOW)?;
        }
        width = width.max(row_width);
    }
    if !rows.is_empty() && width == 0 {
        return Err(EMPTY_WIDTH);
    }
    Ok(width)
}

fn expand(mut spans: &[CellSpan], rows: &[i32], width: usize, slots: &mut [GridSlot]) -> i32 {
    for (row_index, &count) in rows.iter().enumerate() {
        let (row, remaining) = spans.split_at(count as usize);
        spans = remaining;
        let mut column = 0;
        for (cell_index, cell) in row.iter().enumerate() {
            let end_column = column + cell.columns as usize;
            if end_column > width {
                return COLUMN_OVERRUN;
            }
            if cell.rows == 0 {
                let start = row_index * width;
                let origin = slots[start + column];
                if origin.origin_row == EMPTY_SLOT.origin_row
                    || origin.origin_row == row_index as i32
                {
                    return MISSING_VERTICAL_ORIGIN;
                }
                for covered in &mut slots[start + column..start + end_column] {
                    if covered.origin_row != origin.origin_row
                        || covered.origin_cell != origin.origin_cell
                    {
                        return MISMATCHED_VERTICAL_ORIGIN;
                    }
                    covered.is_continuation = 1;
                }
            } else {
                let row_span = cell.rows as usize;
                if row_span > rows.len() - row_index {
                    return ROW_SPAN_OVERRUN;
                }
                for target_row in row_index..row_index + row_span {
                    let start = target_row * width;
                    for (offset, slot) in slots[start + column..start + end_column]
                        .iter_mut()
                        .enumerate()
                    {
                        if slot.origin_row != EMPTY_SLOT.origin_row {
                            return OVERLAPPING_SPANS;
                        }
                        *slot = GridSlot {
                            origin_row: row_index as i32,
                            origin_cell: cell_index as i32,
                            is_continuation: i32::from(target_row != row_index || offset != 0),
                        };
                    }
                }
            }
            column = end_column;
        }
        if column != width {
            return INCONSISTENT_WIDTH;
        }
    }

    if slots
        .iter()
        .any(|slot| slot.origin_row == EMPTY_SLOT.origin_row)
    {
        return UNASSIGNED_SLOT;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;

    fn cell(columns: i32, rows: i32) -> CellSpan {
        CellSpan { columns, rows }
    }

    fn slot(origin_row: i32, origin_cell: i32, is_continuation: i32) -> GridSlot {
        GridSlot {
            origin_row,
            origin_cell,
            is_continuation,
        }
    }

    fn measure(cells: &[CellSpan], rows: &[i32]) -> Result<i32, i32> {
        let mut width = -1;
        let status = unsafe {
            dr_expand_table_grid(
                cells.as_ptr(),
                cells.len() as i32,
                rows.as_ptr(),
                rows.len() as i32,
                ptr::null_mut(),
                0,
                &mut width,
            )
        };
        if status == 0 {
            Ok(width)
        } else {
            Err(status)
        }
    }

    fn layout(cells: &[CellSpan], rows: &[i32]) -> Result<Vec<GridSlot>, i32> {
        let mut width = measure(cells, rows)?;
        let mut slots = vec![EMPTY_SLOT; rows.len() * width as usize];
        let status = unsafe {
            dr_expand_table_grid(
                cells.as_ptr(),
                cells.len() as i32,
                rows.as_ptr(),
                rows.len() as i32,
                slots.as_mut_ptr(),
                slots.len() as i32,
                &mut width,
            )
        };
        if status == 0 {
            Ok(slots)
        } else {
            Err(status)
        }
    }

    #[test]
    fn tracks_origins_and_continuations_in_row_major_order() {
        let cells = [cell(2, 2), cell(1, 1), cell(2, 0), cell(1, 1)];
        assert_eq!(measure(&cells, &[2, 2]), Ok(3));
        assert_eq!(
            layout(&cells, &[2, 2]),
            Ok(vec![
                slot(0, 0, 0),
                slot(0, 0, 1),
                slot(0, 1, 0),
                slot(0, 0, 1),
                slot(0, 0, 1),
                slot(1, 1, 0),
            ])
        );
    }

    #[test]
    fn permits_adjacent_explicit_continuations_with_one_origin() {
        let cells = [cell(3, 2), cell(1, 0), cell(2, 0)];
        assert_eq!(
            layout(&cells, &[1, 2]),
            Ok(vec![
                slot(0, 0, 0),
                slot(0, 0, 1),
                slot(0, 0, 1),
                slot(0, 0, 1),
                slot(0, 0, 1),
                slot(0, 0, 1),
            ])
        );
    }

    #[test]
    fn sizing_tests_spans_before_layout() {
        assert_eq!(layout(&[], &[]), Ok(vec![]));
        assert_eq!(measure(&[], &[0]), Err(EMPTY_WIDTH));
        let cells = [cell(1, 0), cell(0, 1)];
        assert_eq!(measure(&cells, &[1, 1]), Err(INVALID_CELL_SPANS));
        let cells = [cell(i32::MAX, 1), cell(1, 1), cell(1, -1)];
        assert_eq!(measure(&cells, &[2, 1]), Err(ROW_WIDTH_OVERFLOW));
        assert_eq!(measure(&[cell(i32::MAX, 1)], &[1]), Ok(i32::MAX));
    }

    #[test]
    fn rejects_orphan_or_inconsistent_continuations() {
        let orphan = [cell(1, 0)];
        assert_eq!(measure(&orphan, &[1]), Ok(1));
        assert_eq!(layout(&orphan, &[1]), Err(MISSING_VERTICAL_ORIGIN));
        let two_origins = [cell(1, 2), cell(1, 2), cell(2, 0)];
        assert_eq!(
            layout(&two_origins, &[2, 1]),
            Err(MISMATCHED_VERTICAL_ORIGIN)
        );
    }

    #[test]
    fn validates_physical_width_even_when_origins_fill_the_visual_row() {
        let cells = [cell(2, 2), cell(1, 0)];
        assert_eq!(layout(&cells, &[1, 1]), Err(INCONSISTENT_WIDTH));
        assert_eq!(layout(&[cell(1, 2)], &[1, 0]), Err(INCONSISTENT_WIDTH));
    }

    #[test]
    fn row_span_overrun_precedes_overlap_and_does_not_wrap() {
        let prior_origin = [cell(1, 2), cell(1, 1)];
        assert_eq!(layout(&prior_origin, &[1, 1]), Err(OVERLAPPING_SPANS));
        let overrun = [cell(1, 2), cell(1, i32::MAX)];
        assert_eq!(layout(&overrun, &[1, 1]), Err(ROW_SPAN_OVERRUN));
        assert_eq!(layout(&[cell(1, 2)], &[1]), Err(ROW_SPAN_OVERRUN));
    }

    #[test]
    fn rejects_bad_ffi_buffers_before_writing() {
        let cells = [cell(2, 1)];
        let rows = [1];
        let mut slots = [EMPTY_SLOT; 1];
        let mut width = -1;
        assert_eq!(measure(&cells, &[2]), Err(INVALID_ABI));
        assert_eq!(measure(&cells, &[-1]), Err(INVALID_ABI));
        assert_eq!(
            unsafe {
                dr_expand_table_grid(
                    cells.as_ptr(),
                    1,
                    rows.as_ptr(),
                    1,
                    slots.as_mut_ptr(),
                    1,
                    &mut width,
                )
            },
            INVALID_ABI
        );
        assert_eq!(width, -1);
        assert_eq!(slots, [EMPTY_SLOT]);
        assert_eq!(
            unsafe {
                dr_expand_table_grid(
                    cells.as_ptr(),
                    1,
                    rows.as_ptr(),
                    1,
                    ptr::null_mut(),
                    2,
                    &mut width,
                )
            },
            INVALID_ABI
        );
        assert_eq!(
            unsafe {
                dr_expand_table_grid(
                    cells.as_ptr(),
                    1,
                    rows.as_ptr(),
                    1,
                    ptr::null_mut(),
                    0,
                    ptr::null_mut(),
                )
            },
            INVALID_ABI
        );
        let mut aliased = slot(99, 99, 99);
        let aliased_pointer = &mut aliased as *mut GridSlot;
        assert_eq!(
            unsafe {
                dr_expand_table_grid(
                    cells.as_ptr(),
                    1,
                    rows.as_ptr(),
                    1,
                    aliased_pointer,
                    1,
                    aliased_pointer.cast(),
                )
            },
            INVALID_ABI
        );
        assert_eq!(aliased, slot(99, 99, 99));
    }

    #[test]
    fn accepts_null_buffers_for_an_empty_grid() {
        let mut width = -1;
        assert_eq!(
            unsafe {
                dr_expand_table_grid(
                    ptr::null(),
                    0,
                    ptr::null(),
                    0,
                    ptr::null_mut(),
                    0,
                    &mut width,
                )
            },
            0
        );
        assert_eq!(width, 0);
    }
}
