use std::ops::Range;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Break {
    Column,
    Page,
    SavedPage,
}

impl Break {
    pub(super) fn is_page(self) -> bool {
        matches!(self, Self::Page | Self::SavedPage)
    }
}

pub(super) fn next_slot(slot: usize, columns: usize, kind: Break) -> usize {
    match kind {
        Break::Column => slot + 1,
        Break::Page | Break::SavedPage => slot + columns - slot % columns,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Block {
    pub height: u32,
    pub break_before: Option<Break>,
    pub keep_next: bool,
}

pub(super) fn text_fragments(
    lines: &[u32],
    first_room: u32,
    page_room: u32,
    before: u32,
    after: u32,
    widow_control: bool,
) -> Vec<Range<usize>> {
    let mut offset = Vec::with_capacity(lines.len() + 1);
    offset.push(0u64);
    for &height in lines {
        offset.push(offset.last().unwrap() + u64::from(height));
    }
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < lines.len() {
        let first = start == 0;
        let fit = |room: u32| {
            let remaining = u64::from(if first {
                room.saturating_sub(before)
            } else {
                room
            });
            if offset[lines.len()] - offset[start] + u64::from(after) <= remaining {
                return lines.len();
            }
            let mut end = offset
                .partition_point(|&position| position <= offset[start] + remaining)
                .saturating_sub(1);
            if end == lines.len() {
                // The last line carries the paragraph's following space.
                end -= 1;
            }
            if widow_control && lines.len() - end == 1 && end >= start + 3 {
                end -= 1;
            }
            end
        };
        let mut end = fit(if first { first_room } else { page_room });
        if first
            && first_room < page_room
            && (end == start
                || widow_control
                    && end < lines.len()
                    && (end == start + 1 || lines.len() - end == 1))
        {
            end = fit(page_room);
        }
        // A sequence of lines taller than the page stays in a single overflow
        // fragment. Splitting between those lines would not make any of them fit.
        if end == start {
            end += 1;
            if lines[start] > page_room {
                while end < lines.len() && lines[end] > page_room {
                    end += 1;
                }
            }
        }
        ranges.push(start..end);
        start = end;
    }
    ranges
}

pub(crate) struct TablePage {
    pub rows: Range<usize>,
    pub height: u32,
    pub repeat_headers: bool,
}

/// Split only between row groups that are not joined by a vertical merge.
pub(crate) fn plan_table_pages(
    heights: &[u32],
    spans: &[Vec<usize>],
    header_rows: usize,
    first_room: u32,
    full_room: impl Fn(usize) -> u32,
) -> Vec<TablePage> {
    let header_rows = if header_rows == heights.len() {
        0
    } else {
        header_rows
    };
    let mut groups = Vec::new();
    let mut group_start = 0;
    let mut group_end = 0;
    let mut group_height = 0u32;
    for (row, (height, spans)) in heights.iter().zip(spans).enumerate() {
        let span = spans.iter().copied().max().unwrap_or(1);
        group_end = group_end.max(row + span);
        group_height = group_height.saturating_add(*height);
        if row + 1 == group_end {
            groups.push((group_start..group_end, group_height));
            group_start = group_end;
            group_height = 0;
        }
    }

    let header_height = (header_rows != 0
        && header_rows < heights.len()
        && groups.iter().any(|(rows, _)| rows.end == header_rows))
    .then(|| {
        heights[..header_rows]
            .iter()
            .copied()
            .fold(0, u32::saturating_add)
    });
    let mut pages = Vec::new();
    let mut start = 0;
    let mut end = 0;
    let mut used = 0u32;
    let mut repeat_headers = false;
    let mut capacity = first_room;
    for (rows, height) in groups {
        // Repeat headers only when they fit alongside the first body group.
        // The first copy of the header stays with the first body row group.
        if end > start && end > header_rows && used.saturating_add(height) > capacity {
            pages.push(TablePage {
                rows: start..end,
                height: used,
                repeat_headers,
            });
            start = end;
            capacity = full_room(pages.len());
            let repeat = header_height.filter(|h| h.saturating_add(height) <= capacity);
            used = repeat.unwrap_or(0);
            repeat_headers = repeat.is_some();
        }
        used = used.saturating_add(height);
        end = rows.end;
    }
    if start < end {
        pages.push(TablePage {
            rows: start..end,
            height: used,
            repeat_headers,
        });
    }
    pages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_fragments_avoid_stranded_lines_and_preserve_overflow() {
        assert_eq!(
            text_fragments(&[3, 3, 3, 3], 9, 12, 0, 0, true),
            [0..2, 2..4]
        );
        assert_eq!(
            text_fragments(&[3, 3, 3, 3], 9, 12, 0, 0, false),
            [0..3, 3..4]
        );
        assert_eq!(text_fragments(&[3, 3, 3], 3, 12, 0, 0, true), [0..3]);
        assert_eq!(
            text_fragments(&[u32::MAX, u32::MAX, 3, 3], 6, 6, 0, 0, true),
            [0..2, 2..4]
        );
    }

    #[test]
    fn crossing_header_merge_stays_intact_and_is_not_repeated() {
        let pages = plan_table_pages(
            &[320, 320, 320],
            &[vec![2], vec![1], vec![1]],
            1,
            640,
            |_| 640,
        );
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].rows, 0..2);
        assert_eq!(pages[0].height, 640);
        assert_eq!(pages[1].rows, 2..3);
        assert!(!pages[1].repeat_headers);
    }
}
