use super::{Area, Cell, MAX_COLUMNS, MAX_ROWS};
use std::alloc::{alloc, Layout};
use std::mem::size_of;
use std::slice;

#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CoverageError {
    InvalidArgument = -1,
    Capacity = -2,
}

#[derive(Clone, Copy)]
struct FiledSpan {
    node: u32,
    from: u16,
    to: u16,
}

pub struct LinkAreaCoverage {
    cuts: Vec<i32>,
    leaf_start: usize,
    offsets: Vec<u32>,
    spans: Vec<FiledSpan>,
}

impl LinkAreaCoverage {
    fn build(areas: &[Area]) -> Result<Self, CoverageError> {
        if areas.iter().any(|area| {
            area.min_row < 1
                || area.max_row < area.min_row
                || area.max_row > MAX_ROWS
                || area.min_column < 1
                || area.max_column < area.min_column
                || area.max_column > MAX_COLUMNS
        }) {
            return Err(CoverageError::InvalidArgument);
        }
        let mut cuts = Vec::new();
        let cut_capacity = areas.len().checked_mul(2).ok_or(CoverageError::Capacity)?;
        cuts.try_reserve_exact(cut_capacity)
            .map_err(|_| CoverageError::Capacity)?;
        for area in areas {
            cuts.push(area.min_row);
            cuts.push(area.max_row + 1);
        }
        cuts.sort_unstable();
        cuts.dedup();
        if cuts.is_empty() {
            return Ok(Self {
                cuts,
                leaf_start: 0,
                offsets: Vec::new(),
                spans: Vec::new(),
            });
        }

        // Each leaf represents a band of rows with no interior range boundary.
        // A range is filed under the maximal nodes that partition its bands.
        // MAX_ROWS bounds all node IDs below 2 * MAX_ROWS, well within u32.
        let leaf_start = (cuts.len() - 1).next_power_of_two();
        let node_end = leaf_start * 2;
        let mut spans = Vec::new();
        spans
            .try_reserve_exact(areas.len())
            .map_err(|_| CoverageError::Capacity)?;
        for area in areas {
            let start_band = cuts.partition_point(|&cut| cut < area.min_row);
            let end_band = cuts.partition_point(|&cut| cut <= area.max_row);
            let (mut left, mut right) = (leaf_start + start_band, leaf_start + end_band);
            while left < right {
                if left % 2 == 1 {
                    file_span(&mut spans, left, area)?;
                    left += 1;
                }
                if right % 2 == 1 {
                    right -= 1;
                    file_span(&mut spans, right, area)?;
                }
                left /= 2;
                right /= 2;
            }
        }

        spans.sort_unstable_by_key(|span| (span.node, span.from, span.to));
        let mut offsets = Vec::new();
        offsets
            .try_reserve_exact(node_end + 1)
            .map_err(|_| CoverageError::Capacity)?;
        offsets.resize(node_end + 1, 0);

        // Join touching or overlapping column spans within each node. Compact
        // the spans in place, so the builder never needs a second span vector.
        let (mut read, mut write) = (0, 0);
        for (node, offset) in offsets.iter_mut().enumerate().take(node_end).skip(1) {
            *offset = write as u32;
            let start = write;
            while read < spans.len() && spans[read].node == node as u32 {
                let span = spans[read];
                read += 1;
                if write > start && span.from <= spans[write - 1].to + 1 {
                    spans[write - 1].to = spans[write - 1].to.max(span.to);
                } else {
                    spans[write] = span;
                    write += 1;
                }
            }
        }
        offsets[node_end] = write as u32;
        spans.truncate(write);
        Ok(Self {
            cuts,
            leaf_start,
            offsets,
            spans,
        })
    }

    fn covers(&self, row: i32, column: i32) -> bool {
        if !(1..=MAX_ROWS).contains(&row) || !(1..=MAX_COLUMNS).contains(&column) {
            return false;
        }
        let after = self.cuts.partition_point(|&cut| cut <= row);
        if after == 0 || after == self.cuts.len() {
            return false;
        }
        let column = column as u16;
        let mut node = self.leaf_start + after - 1;
        while node != 0 {
            let spans = &self.spans[self.offsets[node] as usize..self.offsets[node + 1] as usize];
            let candidate = spans.partition_point(|span| span.to < column);
            if spans.get(candidate).is_some_and(|span| span.from <= column) {
                return true;
            }
            node /= 2;
        }
        false
    }
}

fn file_span(spans: &mut Vec<FiledSpan>, node: usize, area: &Area) -> Result<(), CoverageError> {
    if spans.len() == u32::MAX as usize {
        return Err(CoverageError::Capacity);
    }
    if spans.len() == spans.capacity() {
        spans.try_reserve(1).map_err(|_| CoverageError::Capacity)?;
    }
    spans.push(FiledSpan {
        node: node as u32,
        from: area.min_column as u16,
        to: area.max_column as u16,
    });
    Ok(())
}

fn valid_input<T>(data: *const T, len: usize) -> bool {
    len == 0
        || (!data.is_null() && data.is_aligned() && len <= isize::MAX as usize / size_of::<T>())
}

/// Creates immutable coverage from valid, inclusive XLSX ranges. On error,
/// the output slot is untouched. Status is 0 on success, -1 for an invalid
/// argument, or -2 if index storage could not be allocated.
///
/// # Safety
/// For a nonzero count, areas points to that many readable ranges; output
/// points to one writable pointer and does not alias the input. Null or
/// misaligned pointers and unrepresentable sizes are rejected. The caller owns
/// the returned handle and must release it with dr_xlsx_link_coverage_drop.
#[no_mangle]
pub unsafe extern "C" fn dr_xlsx_link_coverage_create(
    areas: *const Area,
    area_count: usize,
    output: *mut *mut LinkAreaCoverage,
) -> i32 {
    if output.is_null() || !output.is_aligned() || !valid_input(areas, area_count) {
        return CoverageError::InvalidArgument as i32;
    }
    let areas = if area_count == 0 {
        &[]
    } else {
        // SAFETY: required input storage and lifetime are part of the ABI.
        unsafe { slice::from_raw_parts(areas, area_count) }
    };
    let coverage = match LinkAreaCoverage::build(areas) {
        Ok(coverage) => coverage,
        Err(error) => return error as i32,
    };
    // SAFETY: the nonzero layout matches the LinkAreaCoverage written below
    // and the matching Box used by the drop routine.
    let handle = unsafe { alloc(Layout::new::<LinkAreaCoverage>()).cast::<LinkAreaCoverage>() };
    if handle.is_null() {
        return CoverageError::Capacity as i32;
    }
    // SAFETY: the allocation and output slot are aligned, writable and disjoint.
    unsafe {
        handle.write(coverage);
        output.write(handle);
    }
    0
}

/// Returns 1 when a range covers this cell, or 0 otherwise.
///
/// # Safety
/// A non-null handle must remain live for this call. Queries may run
/// concurrently, but must not race with release of the handle.
#[no_mangle]
pub unsafe extern "C" fn dr_xlsx_link_coverage_covers(
    handle: *const LinkAreaCoverage,
    row: i32,
    column: i32,
) -> i32 {
    if handle.is_null() || !handle.is_aligned() {
        return 0;
    }
    // SAFETY: the caller keeps the immutable handle alive.
    i32::from(unsafe { &*handle }.covers(row, column))
}

/// Writes one 1 or 0 byte per cell. A malformed call leaves output untouched.
///
/// # Safety
/// The handle must remain live for this call. Cells points to cells_len
/// initialized coordinates and output points to at least output_len writable
/// bytes, disjoint from the inputs and handle. The output may be uninitialized.
#[no_mangle]
pub unsafe extern "C" fn dr_xlsx_link_coverage_query(
    handle: *const LinkAreaCoverage,
    cells: *const Cell,
    cells_len: usize,
    output: *mut u8,
    output_len: usize,
) -> i32 {
    if handle.is_null()
        || !handle.is_aligned()
        || !valid_input(cells, cells_len)
        || output_len < cells_len
        || (cells_len != 0 && output.is_null())
    {
        return CoverageError::InvalidArgument as i32;
    }
    if cells_len == 0 {
        return 0;
    }
    // SAFETY: the caller supplies the live handle and enough disjoint storage.
    let coverage = unsafe { &*handle };
    let cells = unsafe { slice::from_raw_parts(cells, cells_len) };
    for (index, cell) in cells.iter().enumerate() {
        let value = u8::from(coverage.covers(cell.row, cell.column));
        // SAFETY: index is in the checked writable bound; no byte is read.
        unsafe { output.add(index).write(value) };
    }
    0
}

/// Releases the index. A null handle is a no-op.
///
/// # Safety
/// A non-null handle must be owned by the caller and returned by create.
/// No concurrent query may still be using it.
#[no_mangle]
pub unsafe extern "C" fn dr_xlsx_link_coverage_drop(handle: *mut LinkAreaCoverage) {
    if !handle.is_null() {
        // SAFETY: the handle came from the Rust global allocator, uses the
        // exact LinkAreaCoverage layout, and is owned exclusively by this call.
        drop(unsafe { Box::from_raw(handle) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr;
    use std::time::Instant;

    fn range(min_row: i32, max_row: i32, min_column: i32, max_column: i32) -> Area {
        Area {
            min_row,
            max_row,
            min_column,
            max_column,
        }
    }

    #[test]
    fn joins_and_searches_mixed_ranges_at_their_boundaries() {
        let areas = [
            range(3, 7, 6, 9),
            range(3, 7, 10, 10),
            range(4, 9, 8, 14),
            range(4, 9, 16, 20),
            range(8, 8, 4, 4),
            range(12, 12, 2, 3),
        ];
        let index = LinkAreaCoverage::build(&areas).unwrap();
        for (row, column) in [(3, 6), (3, 10), (4, 14), (9, 20), (8, 4), (12, 3)] {
            assert!(index.covers(row, column));
        }
        for (row, column) in [(2, 6), (3, 11), (4, 15), (10, 20), (11, 3), (13, 3)] {
            assert!(!index.covers(row, column));
        }
    }

    #[test]
    fn empty_and_whole_sheet_indexes_have_correct_limits() {
        let empty = LinkAreaCoverage::build(&[]).unwrap();
        assert!(!empty.covers(1, 1));
        let whole = LinkAreaCoverage::build(&[range(1, MAX_ROWS, 1, MAX_COLUMNS)]).unwrap();
        assert!(whole.covers(1, 1));
        assert!(whole.covers(MAX_ROWS, MAX_COLUMNS));
        assert!(whole.covers(10, 29));
        for (row, column) in [
            (0, 1),
            (1, 0),
            (MAX_ROWS + 1, MAX_COLUMNS),
            (MAX_ROWS, MAX_COLUMNS + 1),
            (i32::MIN, i32::MAX),
            (i32::MAX, i32::MIN),
        ] {
            assert!(!whole.covers(row, column));
        }
        assert_eq!(whole.cuts, [1, MAX_ROWS + 1]);
        assert_eq!(whole.spans.len(), 1);
    }

    #[test]
    fn many_mixed_ranges_match_brute_force_in_either_order() {
        let mut seed = 1u32;
        let mut random = |max| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as i32 % max
        };
        for _ in 0..32 {
            let mut areas = Vec::new();
            for _ in 0..80 {
                let (row, column) = (1 + random(80), 1 + random(63));
                areas.push(range(row, row + random(20), column, column + random(17)));
            }
            let direct = LinkAreaCoverage::build(&areas).unwrap();
            areas.reverse();
            let reversed = LinkAreaCoverage::build(&areas).unwrap();
            for row in -1..102 {
                for column in -1..86 {
                    let expected = areas.iter().any(|area| {
                        (area.min_row..=area.max_row).contains(&row)
                            && (area.min_column..=area.max_column).contains(&column)
                    });
                    assert_eq!(direct.covers(row, column), expected, "R{row}C{column}");
                    assert_eq!(reversed.covers(row, column), expected, "R{row}C{column}");
                }
            }
        }
    }

    #[test]
    fn ffi_create_query_and_drop_use_the_same_layouts() {
        let areas = [range(3, 7, 6, 9), range(5, 15, 3, 5)];
        let cells = [
            Cell { row: 3, column: 6 },
            Cell { row: 7, column: 9 },
            Cell { row: 4, column: 5 },
            Cell { row: 0, column: 7 },
            Cell { row: 15, column: 3 },
        ];
        let mut handle = ptr::null_mut();
        let mut answers = [8; 6];
        unsafe {
            assert_eq!(
                dr_xlsx_link_coverage_create(areas.as_ptr(), areas.len(), &mut handle),
                0
            );
            assert!(!handle.is_null());
            assert_eq!(
                dr_xlsx_link_coverage_query(
                    handle,
                    cells.as_ptr(),
                    cells.len(),
                    answers.as_mut_ptr(),
                    answers.len()
                ),
                0
            );
            assert_eq!(answers, [1, 1, 0, 0, 1, 8]);
            for (cell, answer) in cells.iter().zip(answers) {
                assert_eq!(
                    dr_xlsx_link_coverage_covers(handle, cell.row, cell.column),
                    i32::from(answer)
                );
            }
            dr_xlsx_link_coverage_drop(handle);
        }
    }

    #[test]
    fn ffi_failure_leaves_outputs_untouched_and_empty_is_safe() {
        let bad_range = range(7, 1, 3, 4);
        let cell = Cell { row: 3, column: 6 };
        let mut sentinel = std::mem::MaybeUninit::<LinkAreaCoverage>::uninit();
        let mut handle = sentinel.as_mut_ptr();
        let mut answer = 7u8;
        unsafe {
            assert_eq!(dr_xlsx_link_coverage_create(&bad_range, 1, &mut handle), -1);
            assert_eq!(handle, sentinel.as_mut_ptr());
            assert_eq!(
                dr_xlsx_link_coverage_create(ptr::null(), 1, &mut handle),
                -1
            );
            assert_eq!(handle, sentinel.as_mut_ptr());
            assert_eq!(
                dr_xlsx_link_coverage_create(ptr::null(), 0, ptr::null_mut()),
                -1
            );
            assert_eq!(dr_xlsx_link_coverage_create(ptr::null(), 0, &mut handle), 0);
            assert_eq!(dr_xlsx_link_coverage_covers(handle, 1, 1), 0);
            assert_eq!(
                dr_xlsx_link_coverage_query(handle, &cell, 1, &mut answer, 0),
                -1
            );
            assert_eq!(answer, 7);
            assert_eq!(
                dr_xlsx_link_coverage_query(handle, ptr::null(), 0, ptr::null_mut(), 0),
                0
            );
            assert_eq!(dr_xlsx_link_coverage_covers(ptr::null(), 1, 1), 0);
            dr_xlsx_link_coverage_drop(handle);
            dr_xlsx_link_coverage_drop(ptr::null_mut());
        }
    }

    #[test]
    fn immutable_index_can_be_queried_concurrently() {
        let index =
            LinkAreaCoverage::build(&[range(1, MAX_ROWS, 13, 15), range(3, 6, 1, 2)]).unwrap();
        std::thread::scope(|scope| {
            for id in 0..4 {
                let index = &index;
                scope.spawn(move || {
                    for row in (id + 1..20_000).step_by(4) {
                        assert!(index.covers(row, 13));
                        assert!(!index.covers(row, 16));
                        assert_eq!(index.covers(row, 1), (3..=6).contains(&row));
                    }
                });
            }
        });
    }

    #[test]
    fn builds_and_queries_three_hundred_thousand_row_ranges() {
        const ROWS: i32 = 300_000;
        let areas: Vec<_> = (1..=ROWS).map(|row| range(row, row, 1, 3)).collect();
        let started = Instant::now();
        let index = LinkAreaCoverage::build(&areas).unwrap();
        assert_eq!(index.cuts.len(), ROWS as usize + 1);
        assert_eq!(index.spans.len(), ROWS as usize);
        let build_elapsed = started.elapsed();
        let checked = Instant::now();
        for row in 1..=ROWS {
            assert!(index.covers(row, 2));
            assert!(!index.covers(row, 4));
        }
        assert!(!index.covers(ROWS + 1, 2));
        eprintln!(
            "300,000 ranges: build {build_elapsed:?}, query 600,000 cells {:?}",
            checked.elapsed()
        );
    }
}
