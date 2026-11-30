use std::{collections::BTreeMap, fmt::Write};

use crate::{
    render::{check_size, write_cell},
    Error,
};

use super::Cell;

const HISTORY_NAMES: &[&str] = &[
    "変更履歴",
    "改訂履歴",
    "更新履歴",
    "changelog",
    "revision history",
];

pub(super) fn history_rank(name: &str) -> Option<usize> {
    HISTORY_NAMES
        .iter()
        .position(|candidate| name.trim().eq_ignore_ascii_case(candidate))
}

pub(super) fn sheet_file_name(order: usize, name: &str) -> String {
    let filtered: String = name
        .chars()
        .filter(|ch| {
            !ch.is_control() && !matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        })
        .collect();
    let stem = filtered.split_whitespace().collect::<Vec<_>>().join("_");
    let limited: String = stem.chars().take(60).collect();
    let limited = limited.trim_end_matches(['.', ' ', '_']);
    let name = if limited.is_empty() { "sheet" } else { limited };
    format!("{order:03}_{name}.md")
}

pub(super) fn readme(
    source: &str,
    policy: &str,
    sheets: &[(&str, &str)],
    has_history: bool,
    assets: usize,
) -> Result<String, Error> {
    let mut text = String::from("# ");
    inline(&mut text, source);
    text.push_str(" — レビュー / Review\n\n");
    if has_history {
        text.push_str("- [CHANGELOG.md](CHANGELOG.md)\n");
    }
    for (sheet, file) in sheets {
        text.push_str("- [");
        inline(&mut text, sheet);
        text.push_str("](sheets/");
        path_segment(&mut text, file);
        text.push_str(")\n");
        check_size(&text)?;
    }
    text.push_str(concat!(
        "- [layout.html](layout.html) — source worksheet layout\n",
        "- [manifest.json](manifest.json), [source-index.json](source-index.json), [conversion-report.json](conversion-report.json)\n",
    ));
    if assets != 0 {
        let _ = writeln!(
            text,
            "- assets/ — {assets} image file(s), deduplicated by SHA-256"
        );
    }
    text.push_str("\nCommonMark record tables with source cell references. Content policy `");
    text.push_str(policy);
    text.push_str("`. Formula results come from the saved workbook.\n\nThe report counts recognized objects and describes conversion limits.\n");
    Ok(text)
}

pub(super) fn sheet_header(
    source: &str,
    name: &str,
    has_history: bool,
    is_history: bool,
) -> String {
    let mut text = String::from("# ");
    inline(&mut text, source);
    text.push_str(" / ");
    inline(&mut text, name);
    text.push_str("\n\n");
    if has_history {
        text.push_str("> [変更履歴 / Change Log](../CHANGELOG.md)\n\n");
    }
    if is_history {
        text.push_str("[全履歴 / Full history](../CHANGELOG.md)\n\n");
    }
    text
}

pub(super) fn history_header(source: &str, sheets: &[&str]) -> String {
    let mut text = String::from("# ");
    inline(&mut text, source);
    text.push_str(" / 変更履歴 / Change Log\n\n");
    for sheet in sheets {
        text.push_str("> ");
        inline(&mut text, sheet);
        text.push('\n');
    }
    text.push('\n');
    text
}

pub(super) fn records(output: &mut String, rows: &[Vec<Cell>]) -> Result<(), Error> {
    let Some(first) = rows.first() else {
        return Ok(());
    };
    let headers: BTreeMap<_, _> = first
        .iter()
        .map(|cell| (cell.column, cell.value.as_str()))
        .collect();
    let mut merged_cells: BTreeMap<usize, (usize, &Cell)> = BTreeMap::new();
    for (index, row) in rows.iter().enumerate() {
        let Some(first_cell) = row.first() else {
            continue;
        };
        let _ = writeln!(output, "### Row {}\n", first_cell.row);
        merged_cells.retain(|_, (end, _)| first_cell.row <= *end);
        for cell in row {
            if let Some(end_row) = merged_end_row(cell).filter(|end| *end > cell.row) {
                merged_cells.insert(cell.column, (end_row, cell));
            }
            record(
                output,
                cell,
                if index == 0 {
                    None
                } else {
                    headers.get(&cell.column).copied()
                },
            );
            check_size(output)?;
        }
        for (column, (_, anchor)) in &merged_cells {
            if anchor.row < first_cell.row
                && row
                    .binary_search_by_key(column, |cell| cell.column)
                    .is_err()
            {
                record(output, anchor, headers.get(column).copied());
                check_size(output)?;
            }
        }
        output.push('\n');
    }
    Ok(())
}

fn merged_end_row(cell: &Cell) -> Option<usize> {
    let (_, end) = cell.merge_range.as_deref()?.split_once(':')?;
    end.trim_start_matches(|ch: char| ch.is_ascii_uppercase())
        .parse()
        .ok()
}

fn record(output: &mut String, cell: &Cell, header: Option<&str>) {
    output.push_str("- **");
    if let Some(header) = header.filter(|header| !header.trim().is_empty()) {
        inline(output, header);
        output.push_str("** (");
        output.push_str(cell.merge_range.as_deref().unwrap_or(&cell.address));
        output.push(')');
    } else {
        output.push_str(cell.merge_range.as_deref().unwrap_or(&cell.address));
        output.push_str("**");
    }
    output.push_str(" — ");
    inline(output, &cell.value);
    if let Some(formula) = &cell.formula {
        output.push_str(" (formula =");
        inline(output, formula);
        output.push(')');
    }
    output.push('\n');
}

pub(super) fn append_note(output: &mut String, address: &str, author: Option<&str>, text: &str) {
    output.push_str("\n> Note ");
    inline(output, address);
    if let Some(author) = author {
        output.push_str(" — ");
        inline(output, author);
    }
    output.push_str(" — ");
    inline(output, text);
    output.push_str("\n\n");
}

pub(super) fn append_image(
    output: &mut String,
    alt: &str,
    hashed_name: Option<&str>,
    asset_prefix: &str,
) {
    if let Some(name) = hashed_name {
        output.push_str("![");
        inline(output, alt);
        output.push_str("](");
        output.push_str(asset_prefix);
        path_segment(output, name);
        output.push_str(")\n\n");
    } else {
        output.push_str("Image — ");
        inline(output, alt);
        output.push_str("\n\n");
    }
}

fn inline(output: &mut String, value: &str) {
    let sanitized: String = value.chars().map(|ch| {
        if ch.is_control() || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            ' '
        } else { ch }
    }).collect();
    write_cell(output, &sanitized);
}

fn path_segment(output: &mut String, segment: &str) {
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            output.push(char::from(byte));
        } else {
            let _ = write!(output, "%{byte:02X}");
        }
    }
}
