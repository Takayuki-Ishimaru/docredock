use super::pdf_lexer::{is_space, valid_region};
use core::{mem::MaybeUninit, ops::Range};
use std::time::{Duration, Instant};

const BFCHAR: i32 = 0;
const BFRANGE_SCALAR: i32 = 1;
const BFRANGE_ARRAY: i32 = 2;
const ARRAY_VALUE: i32 = 3;
const INVALID_ARGUMENT: i32 = -1;
const TIMED_OUT: i32 = -2;
const COUNT_OVERFLOW: i32 = -3;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[repr(C)]
struct TextRange {
    start: i32,
    length: i32,
}

impl TextRange {
    fn new(start: usize, end: usize) -> Self {
        Self {
            start: start as i32,
            length: (end - start) as i32,
        }
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct CMapMatch {
    kind: i32,
    first: TextRange,
    last: TextRange,
    target: TextRange,
}

#[derive(Clone, Copy)]
struct Timeout(Option<Duration>);

impl Timeout {
    fn start(self) -> SearchBudget {
        SearchBudget {
            deadline: self.0.and_then(|limit| Instant::now().checked_add(limit)),
            steps: 0,
        }
    }
}

struct SearchBudget {
    deadline: Option<Instant>,
    steps: usize,
}

impl SearchBudget {
    fn find(
        &mut self,
        domain: Range<usize>,
        mut predicate: impl FnMut(usize) -> bool,
    ) -> Result<Option<usize>, i32> {
        for index in domain {
            self.steps = (self.steps + 1) & 4095;
            if self.steps == 0 && self.deadline.is_some_and(|end| Instant::now() >= end) {
                return Err(TIMED_OUT);
            }
            if predicate(index) {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }
}

struct Output<'a> {
    slots: &'a mut [MaybeUninit<CMapMatch>],
    count: usize,
}

impl Output<'_> {
    fn set(&mut self, index: usize, value: CMapMatch) {
        if let Some(slot) = self.slots.get_mut(index) {
            slot.write(value);
        }
    }

    fn push(&mut self, value: CMapMatch) {
        self.set(self.count, value);
        self.count += 1;
    }
}

/// Finds the old parser's bfchar/bfrange matches in order. All source offsets
/// index UTF-16 code units. A scalar destination uses a text range. An array
/// destination uses a run of following ARRAY_VALUE rows in its target field.
/// The result is the required row count, even when fewer output rows fit.
/// A zero timeout disables timing; positive values are .NET ticks (100 ns).
///
/// # Safety
///
/// Non-empty buffers must be aligned, valid for the given lengths, and
/// disjoint. The text must be initialized; the destination may be uninitialized.
#[no_mangle]
pub unsafe extern "C" fn dr_pdf_cmap_ranges(
    text: *const u16,
    length: i32,
    output: *mut CMapMatch,
    capacity: i32,
    timeout_ticks: i64,
) -> i32 {
    if !valid_region(text, length)
        || !valid_region(output, capacity)
        || !(0..=(i64::from(i32::MAX) - 1) * 10_000).contains(&timeout_ticks)
    {
        return INVALID_ARGUMENT;
    }
    // SAFETY: the caller provides disjoint, valid buffers and the guards above
    // ensure their sizes fit in isize. Empty buffers may be null.
    let (text, slots) = unsafe {
        (
            if length == 0 {
                &[]
            } else {
                core::slice::from_raw_parts(text, length as usize)
            },
            if capacity == 0 {
                &mut []
            } else {
                core::slice::from_raw_parts_mut(
                    output.cast::<MaybeUninit<CMapMatch>>(),
                    capacity as usize,
                )
            },
        )
    };
    let timeout =
        Timeout((timeout_ticks != 0).then(|| Duration::from_nanos(timeout_ticks as u64 * 100)));
    let mut matches = Output { slots, count: 0 };
    let result = scan_blocks(
        text,
        b"beginbfchar",
        b"endbfchar",
        timeout,
        &mut matches,
        scan_pairs,
    )
    .and_then(|_| {
        scan_blocks(
            text,
            b"beginbfrange",
            b"endbfrange",
            timeout,
            &mut matches,
            scan_ranges,
        )
    });
    match result {
        Ok(()) => i32::try_from(matches.count).unwrap_or(COUNT_OVERFLOW),
        Err(status) => status,
    }
}

fn is_hex(unit: u16) -> bool {
    matches!(unit, 0x30..=0x39 | 0x41..=0x46 | 0x61..=0x66)
}

fn keyword(
    text: &[u16],
    start: usize,
    needle: &[u8],
    budget: &mut SearchBudget,
) -> Result<Option<usize>, i32> {
    let Some(last) = text.len().checked_sub(needle.len()) else {
        return Ok(None);
    };
    budget.find(start..last + 1, |index| {
        text[index..index + needle.len()]
            .iter()
            .zip(needle)
            .all(|(&a, &b)| a == u16::from(b))
    })
}

fn scan_blocks(
    text: &[u16],
    opening: &[u8],
    closing: &[u8],
    timeout: Timeout,
    output: &mut Output<'_>,
    scan: fn(&[u16], usize, Timeout, &mut Output<'_>) -> Result<(), i32>,
) -> Result<(), i32> {
    let mut cursor = 0;
    loop {
        let mut budget = timeout.start();
        let Some(open) = keyword(text, cursor, opening, &mut budget)? else {
            return Ok(());
        };
        let start = open + opening.len();
        let Some(end) = keyword(text, start, closing, &mut budget)? else {
            return Ok(());
        };
        scan(&text[start..end], start, timeout, output)?;
        cursor = end + closing.len();
    }
}

/// The interior of an old regex hex token. A whitespace-only interior
/// also matches; empty interiors do not.
fn hex_at(
    text: &[u16],
    start: usize,
    budget: &mut SearchBudget,
) -> Result<Option<Range<usize>>, i32> {
    if text.get(start) != Some(&60) {
        return Ok(None);
    }
    let inner = start + 1;
    let end = budget.find(inner..text.len(), |index| {
        !is_hex(text[index]) && !is_space(text[index])
    })?;
    Ok(end
        .filter(|&at| at > inner && text[at] == 62)
        .map(|at| inner..at))
}

fn next_hex(
    text: &[u16],
    cursor: &mut usize,
    timeout: Timeout,
) -> Result<Option<Range<usize>>, i32> {
    let mut budget = timeout.start();
    while let Some(start) = budget.find(*cursor..text.len(), |index| text[index] == 60)? {
        *cursor = start + 1;
        if let Some(value) = hex_at(text, start, &mut budget)? {
            *cursor = value.end + 1;
            return Ok(Some(value));
        }
    }
    Ok(None)
}

fn absolute(offset: usize, range: Range<usize>) -> TextRange {
    TextRange::new(offset + range.start, offset + range.end)
}

fn scan_pairs(
    text: &[u16],
    offset: usize,
    timeout: Timeout,
    output: &mut Output<'_>,
) -> Result<(), i32> {
    let mut cursor = 0;
    while let Some(first) = next_hex(text, &mut cursor, timeout)? {
        let Some(target) = next_hex(text, &mut cursor, timeout)? else {
            break;
        };
        output.push(CMapMatch {
            kind: BFCHAR,
            first: absolute(offset, first),
            target: absolute(offset, target),
            ..Default::default()
        });
    }
    Ok(())
}

fn scan_ranges(
    text: &[u16],
    mut offset: usize,
    timeout: Timeout,
    output: &mut Output<'_>,
) -> Result<(), i32> {
    for line in text.split(|&unit| unit == 10) {
        scan_range_line(line, offset, timeout, output)?;
        offset += line.len() + 1;
    }
    Ok(())
}

fn scan_range_line(
    line: &[u16],
    offset: usize,
    timeout: Timeout,
    output: &mut Output<'_>,
) -> Result<(), i32> {
    // Avoid rescanning a suffix already found to contain no closing ']'.
    let mut no_array_close_after = line.len();
    let mut cursor = 0;
    let mut budget = timeout.start();
    while let Some(start) = budget.find(cursor..line.len(), |index| line[index] == 60)? {
        cursor = start + 1;
        let Some(first) = hex_at(line, start, &mut budget)? else {
            continue;
        };
        let Some(second) =
            budget.find(first.end + 1..line.len(), |index| !is_space(line[index]))?
        else {
            continue;
        };
        let Some(last) = hex_at(line, second, &mut budget)? else {
            continue;
        };
        let Some(target) = budget.find(last.end + 1..line.len(), |index| !is_space(line[index]))?
        else {
            continue;
        };
        let mut found = CMapMatch {
            kind: BFRANGE_SCALAR,
            first: absolute(offset, first),
            last: absolute(offset, last),
            target: TextRange::default(),
        };
        if line[target] == 91 {
            if target >= no_array_close_after {
                continue;
            }
            let Some(end) =
                budget.find(target + 1..no_array_close_after, |index| line[index] == 93)?
            else {
                no_array_close_after = target;
                continue;
            };
            cursor = end + 1;
            let row = output.count;
            output.push(found);
            let mut values = target + 1;
            while let Some(range) = next_hex(&line[..end], &mut values, timeout)? {
                output.push(CMapMatch {
                    kind: ARRAY_VALUE,
                    target: absolute(offset, range),
                    ..Default::default()
                });
            }
            found.kind = BFRANGE_ARRAY;
            found.target = TextRange::new(row + 1, output.count);
            output.set(row, found);
        } else if let Some(value) = hex_at(line, target, &mut budget)? {
            cursor = value.end + 1;
            found.target = absolute(offset, value);
            output.push(found);
        } else {
            continue;
        }
        budget = timeout.start();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(text: &[u16], rows: &mut [CMapMatch]) -> i32 {
        // SAFETY: safe slices supply valid, disjoint buffers and lengths.
        unsafe {
            dr_pdf_cmap_ranges(
                text.as_ptr(),
                text.len() as i32,
                rows.as_mut_ptr(),
                rows.len() as i32,
                0,
            )
        }
    }

    fn fields(text: &str) -> Vec<(i32, String, String, String)> {
        let text: Vec<_> = text.encode_utf16().collect();
        let count = scan(&text, &mut []);
        assert!(count >= 0);
        let mut rows = vec![CMapMatch::default(); count as usize];
        assert_eq!(scan(&text, &mut rows), count);
        let decode = |range: TextRange| {
            let start = range.start as usize;
            String::from_utf16_lossy(&text[start..start + range.length as usize])
        };
        rows.into_iter()
            .map(|row| {
                let target = if row.kind == BFRANGE_ARRAY {
                    format!("rows {}+{}", row.target.start, row.target.length)
                } else {
                    decode(row.target)
                };
                (row.kind, decode(row.first), decode(row.last), target)
            })
            .collect()
    }

    #[test]
    fn pairs_precede_ranges_and_ascii_keywords_are_substrings() {
        let rows = fields(
            "🛠beginbfrange<01><10><0041>endbfrange \
            2 beginbfchar<10><0061><11>< 00\t62 >endbfchar",
        );
        assert_eq!(
            rows,
            [
                (BFCHAR, "10".into(), "".into(), "0061".into()),
                (BFCHAR, "11".into(), "".into(), " 00\t62 ".into()),
                (BFRANGE_SCALAR, "01".into(), "10".into(), "0041".into()),
            ]
        );
    }

    #[test]
    fn successful_ranges_are_nonoverlapping_and_stay_on_one_line() {
        let rows = fields(
            "beginbfrange <03>\n<04><05><0061> <08>\t<09>[<0062><0063>] \
            <0A><0B>[] endbfrange",
        );
        assert_eq!(
            rows,
            [
                (BFRANGE_SCALAR, "04".into(), "05".into(), "0061".into()),
                (BFRANGE_ARRAY, "08".into(), "09".into(), "rows 2+2".into()),
                (ARRAY_VALUE, "".into(), "".into(), "0062".into()),
                (ARRAY_VALUE, "".into(), "".into(), "0063".into()),
                (BFRANGE_ARRAY, "0A".into(), "0B".into(), "rows 5+0".into()),
            ]
        );
    }

    #[test]
    fn malformed_candidates_do_not_hide_subsequent_matches() {
        let rows = fields("beginbfchar <> <Z<29> <\u{0085}> <30> endbfchar \
            beginbfrange <AA><BB>invalid <CC>\u{3000}<DD>[<<0012> \"x\"<AB>] <EE><FF>[bad <12><13><0023> endbfrange");
        assert_eq!(
            rows,
            [
                (BFCHAR, "29".into(), "".into(), "\u{0085}".into()),
                (BFRANGE_ARRAY, "CC".into(), "DD".into(), "rows 2+2".into()),
                (ARRAY_VALUE, "".into(), "".into(), "0012".into()),
                (ARRAY_VALUE, "".into(), "".into(), "AB".into()),
                (BFRANGE_SCALAR, "12".into(), "13".into(), "0023".into()),
            ]
        );
    }

    #[test]
    fn first_matching_closer_and_repeated_blocks_keep_source_order() {
        let rows = fields(
            "beginbfchar <01><A> beginbfchar <02><B> endbfchar <03><C> endbfchar \
            beginbfchar<04><D>endbfchar beginbfchar<05><E>",
        );
        assert_eq!(
            rows.iter().map(|row| row.1.as_str()).collect::<Vec<_>>(),
            ["01", "02", "04"]
        );
    }

    #[test]
    fn short_output_reports_total_and_preserves_prefix_and_canaries() {
        let text: Vec<_> = "beginbfrange<00><01>[<71><72>]endbfrange"
            .encode_utf16()
            .collect();
        let canary = CMapMatch {
            kind: -42,
            ..Default::default()
        };
        let mut rows = [canary; 4];
        assert_eq!(scan(&text, &mut rows[1..2]), 3);
        assert_eq!(rows[0], canary);
        assert_eq!(
            rows[1].target,
            TextRange {
                start: 1,
                length: 2
            }
        );
        assert_eq!(rows[2..], [canary, canary]);
    }

    #[test]
    fn discarded_array_candidates_do_not_repeatedly_search_for_missing_closers() {
        let text = format!(
            "beginbfrange {} <01><02><003A> endbfrange",
            "<AA><BB>[".repeat(16_384)
        );
        let text: Vec<_> = text.encode_utf16().collect();
        let mut rows = [CMapMatch::default()];
        assert_eq!(scan(&text, &mut rows), 1);
        assert_eq!(rows[0].kind, BFRANGE_SCALAR);
    }

    #[test]
    fn timeout_is_polled_inside_a_large_nonmatching_search() {
        let mut budget = SearchBudget {
            deadline: Some(Instant::now()),
            steps: 0,
        };
        assert_eq!(budget.find(0..65_536, |_| false), Err(TIMED_OUT));
    }
}
