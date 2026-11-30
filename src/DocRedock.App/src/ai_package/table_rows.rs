use crate::{
    cancellation,
    office::{cell_address, XlsxSourceRow},
    Error,
};
use std::ops::Range;

pub(super) struct TableRows {
    first_row: usize,
    first_column: usize,
    last_column: usize,
}

impl TableRows {
    pub(super) fn rectangle(rows: &[XlsxSourceRow], displayed_rows: usize) -> Option<Self> {
        let header = rows.first()?;
        let (first_column, last_column) = header.columns?;
        if rows.len() != displayed_rows
            || rows.iter().enumerate().any(|(offset, row)| {
                row.index != header.index + offset
                    || row.columns != Some((first_column, last_column))
            })
        {
            return None;
        }
        Some(Self {
            first_row: header.index,
            first_column,
            last_column,
        })
    }

    fn address_range(&self, first_row: usize, last_row: usize) -> String {
        format!(
            "{}:{}",
            cell_address(first_row, self.first_column),
            cell_address(last_row, self.last_column)
        )
    }

    pub(super) fn header_range(&self) -> String {
        self.address_range(self.first_row, self.first_row)
    }

    pub(super) fn data_range(&self, group: &Range<usize>) -> String {
        self.address_range(self.first_row + group.start + 1, self.first_row + group.end)
    }

    pub(super) fn cell_count(&self, data_rows: usize, group_count: usize) -> usize {
        (self.last_column - self.first_column + 1) * (data_rows + group_count)
    }

    pub(super) fn addresses(&self, group: &Range<usize>) -> Vec<String> {
        std::iter::once(self.first_row)
            .chain(self.first_row + group.start + 1..=self.first_row + group.end)
            .flat_map(|row| {
                (self.first_column..=self.last_column).map(move |column| cell_address(row, column))
            })
            .collect()
    }
}

pub(super) fn partitions(
    rows: &[&str],
    prefix_characters: usize,
    target: usize,
    limit: usize,
) -> Result<Vec<Range<usize>>, Error> {
    let mut groups = Vec::new();
    let mut start = 0;
    let mut used = prefix_characters;
    for (position, row) in rows.iter().enumerate() {
        cancellation::checkpoint()?;
        let characters = row.encode_utf16().count();
        if position > start && used + characters > target {
            groups.push(start..position);
            start = position;
            used = prefix_characters;
        }
        if groups.len() >= limit {
            return Err(Error::Unsupported("The AI package has too many parts."));
        }
        used += characters;
    }
    if start < rows.len() {
        groups.push(start..rows.len());
    }
    Ok(groups)
}
