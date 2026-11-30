use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs::File,
    ops::Range,
};

use roxmltree::Node;

use super::{
    eligible_value, formula, parse_coord, shared, ss, unsupported, xml_flag, CellEdit, CellKind,
    Error,
};

pub(crate) fn allowed(root: Node<'_, '_>) -> bool {
    !root.children().any(|child| {
        child.is_element()
            && child.tag_name().namespace() == root.tag_name().namespace()
            && matches!(
                child.tag_name().name(),
                "mergeCells" | "sheetProtection" | "protectedRanges" | "tableParts" | "extLst"
            )
    })
}

pub(crate) fn is_blank(cell: Node<'_, '_>) -> bool {
    if !matches!(cell.attribute("t"), None | Some("n" | "inlineStr"))
        || cell
            .attributes()
            .any(|attr| attr.namespace().is_some() || !matches!(attr.name(), "r" | "s" | "t"))
    {
        return false;
    }
    let whitespace = |child: Node<'_, '_>| {
        child.is_text() && child.text().is_some_and(|text| text.trim().is_empty())
    };
    let mut children = cell.children().filter(|node| !whitespace(*node));
    match children.next() {
        None => true,
        Some(value) if children.next().is_none() && value.attributes().len() == 0 => {
            if cell.attribute("t") == Some("inlineStr") {
                if !ss(value, "is") {
                    return false;
                }
                let mut content = value.children().filter(|node| !whitespace(*node));
                match content.next() {
                    None => true,
                    Some(text) => {
                        ss(text, "t")
                            && text.children().next().is_none()
                            && text.attributes().len() == 0
                            && content.next().is_none()
                    }
                }
            } else {
                ss(value, "v") && value.children().all(whitespace)
            }
        }
        _ => false,
    }
}

pub(super) fn decode(value: &str) -> Option<String> {
    if eligible_value(value, CellKind::Number) {
        return Some(value.to_owned());
    }
    let value = shared::decode_markdown(value)?;
    (!value.is_empty() && !value.starts_with(['=', '+', '-', '@', '#', '>'])).then_some(value)
}

pub(super) fn verify_workbook(source: File, targets: &BTreeSet<(&str, &str)>) -> Result<(), Error> {
    let archive =
        zip::ZipArchive::new(source).map_err(|error| super::invalid(error.to_string()))?;
    let sheets = crate::office::source_sheet_names(archive)
        .map_err(|error| super::invalid(error.to_string()))?;
    let sheets = sheets.as_array().ok_or_else(unsupported)?;
    let mut parts = BTreeMap::new();
    for sheet in sheets {
        let part = sheet["part"].as_str().ok_or_else(unsupported)?;
        let name = sheet["name"].as_str().ok_or_else(unsupported)?;
        if parts
            .insert(part, (name, sheet["hidden"] == false))
            .is_some()
        {
            return Err(unsupported());
        }
    }
    if targets
        .iter()
        .any(|(part, name)| parts.get(part) != Some(&(*name, true)))
    {
        return Err(unsupported());
    }
    Ok(())
}

pub(super) fn patch<'a, 'b: 'a>(
    xml: &str,
    root: Node<'_, '_>,
    data: Node<'_, '_>,
    edits: impl Iterator<Item = &'a CellEdit<'b>>,
    replacements: &mut Vec<(Range<usize>, String)>,
) -> Result<usize, Error> {
    let mut targets = BTreeMap::<usize, BTreeMap<usize, &CellEdit<'_>>>::new();
    let mut coordinates = Vec::new();
    let mut count = 0;
    for edit in edits {
        let (row, col) = parse_coord(edit.cell.address)?;
        coordinates.push((row, col));
        if edit.cell.kind != CellKind::Vacant {
            continue;
        }
        if targets.entry(row).or_default().insert(col, edit).is_some() {
            return Err(unsupported());
        }
        count += 1;
    }
    if !coordinates.is_empty() {
        update_dimension(root, &coordinates, replacements)?;
    }
    if targets.is_empty() {
        return Ok(0);
    }
    let namespace = root.tag_name().namespace().ok_or_else(unsupported)?;
    let mut previous_row = 0;
    for row in data.children().filter(|child| ss(*child, "row")) {
        let (_, row_id) =
            super::address_parts(&format!("A{}", row.attribute("r").ok_or_else(unsupported)?))
                .ok_or_else(unsupported)?;
        if row_id <= previous_row {
            return Err(unsupported());
        }
        previous_row = row_id;
        let Some(cells) = targets.remove(&row_id) else {
            continue;
        };
        if xml_flag(row.attribute("hidden"))?.unwrap_or(false) {
            return Err(unsupported());
        }
        update_spans(row, &cells, replacements)?;
        let end = row.range().end;
        let close = xml[..end]
            .rfind("</")
            .filter(|point| *point > row.range().start)
            .filter(|point| !xml[*point + 2..end - 1].contains(['<', '>']))
            .ok_or_else(unsupported)?;
        let mut remaining = cells.into_iter().peekable();
        let mut previous_column = 0;
        let mut trailing = close;
        let mut seen_trailing = false;
        let mut patches = BTreeMap::<usize, String>::new();
        for child in row.children().filter(Node::is_element) {
            if ss(child, "extLst") && !seen_trailing {
                trailing = child.range().start;
                seen_trailing = true;
                continue;
            }
            if !ss(child, "c") || seen_trailing {
                return Err(unsupported());
            }
            let (cell_row, cell_col) = parse_coord(child.attribute("r").ok_or_else(unsupported)?)?;
            if cell_row != row_id || cell_col <= previous_column {
                return Err(unsupported());
            }
            previous_column = cell_col;
            while remaining.peek().is_some_and(|(col, _)| *col < cell_col) {
                let (_, edit) = remaining.next().ok_or_else(unsupported)?;
                append_cell(
                    patches.entry(child.range().start).or_default(),
                    edit,
                    namespace,
                )?;
            }
            if remaining.peek().is_some_and(|(col, _)| *col == cell_col) {
                return Err(unsupported());
            }
        }
        if previous_column == 0 {
            return Err(unsupported());
        }
        for (_, edit) in remaining {
            append_cell(patches.entry(trailing).or_default(), edit, namespace)?;
        }
        replacements.extend(
            patches
                .into_iter()
                .map(|(point, value)| (point..point, value)),
        );
    }
    if !targets.is_empty() {
        return Err(unsupported());
    }
    Ok(count)
}

pub(crate) fn verify_sheet(root: Node<'_, '_>, data: Node<'_, '_>) -> Result<(), Error> {
    if !allowed(root)
        || root
            .children()
            .filter(|child| ss(*child, "sheetFormatPr"))
            .any(|format| !matches!(format.attribute("zeroHeight"), None | Some("0" | "false")))
        || root
            .children()
            .filter(|node| ss(*node, "cols"))
            .flat_map(|cols| cols.children())
            .any(|col| {
                ss(col, "col") && !matches!(col.attribute("hidden"), None | Some("0" | "false"))
            })
        || data.descendants().any(|node| {
            (ss(node, "c") && (node.attribute("cm").is_some() || node.attribute("vm").is_some()))
                || (ss(node, "f")
                    && (node.attribute("ref").is_some()
                        || node.attribute("t").is_some_and(|kind| kind != "normal")))
        })
    {
        return Err(unsupported());
    }
    Ok(())
}

fn update_spans(
    row: Node<'_, '_>,
    cells: &BTreeMap<usize, &CellEdit<'_>>,
    replacements: &mut Vec<(Range<usize>, String)>,
) -> Result<(), Error> {
    let Some(spans) = row.attribute_node("spans") else {
        return Ok(());
    };
    let ranges = spans
        .value()
        .split_ascii_whitespace()
        .map(|span| {
            let (low, high) = span.split_once(':').ok_or_else(unsupported)?;
            let low = low.parse().map_err(|_| unsupported())?;
            let high = high.parse().map_err(|_| unsupported())?;
            if low < 1 || high > 16_384 || low > high {
                return Err(unsupported());
            }
            Ok(low..=high)
        })
        .collect::<Result<Vec<_>, Error>>()?;
    if cells
        .keys()
        .any(|col| !ranges.iter().any(|span| span.contains(col)))
    {
        // The optional span hint is stale after a cell expands the row's range.
        replacements.push((spans.range(), String::new()));
    }
    Ok(())
}

pub(super) fn fill_blank(
    xml: &str,
    row: Node<'_, '_>,
    cell: Node<'_, '_>,
    edit: &CellEdit<'_>,
) -> Result<(Range<usize>, String), Error> {
    let (row_id, _) = parse_coord(edit.cell.address)?;
    if !is_blank(cell) || row.attribute("r").and_then(|value| value.parse().ok()) != Some(row_id) {
        return Err(unsupported());
    }
    let range = cell.range();
    let mut opening = super::opening_tag_end(xml, range.start)?;
    let raw = &xml[range.clone()];
    let close = if xml.as_bytes()[opening - 1] == b'/' {
        opening -= 1;
        let name = raw[1..]
            .split([' ', '\t', '\r', '\n', '/'])
            .next()
            .ok_or_else(unsupported)?;
        format!("</{name}>")
    } else {
        let point = raw.rfind("</").ok_or_else(unsupported)?;
        raw[point..].to_owned()
    };
    let mut new = xml[range.start..opening].to_owned();
    let value = edit.replacement.as_ref();
    let namespace = cell.tag_name().namespace().ok_or_else(unsupported)?;
    let numeric = edit.new_formula || eligible_value(value, CellKind::Number);
    let new_type = if numeric { "n" } else { "inlineStr" };
    if let Some(typ) = cell.attribute_node("t") {
        if typ.value() != new_type {
            let span = typ.range_value();
            new.replace_range(span.start - range.start..span.end - range.start, new_type);
        }
    } else if !numeric {
        new.push_str(r#" t="inlineStr""#);
    }
    if edit.new_formula {
        new.push('>');
        new.push_str(&formula::replacement_element(cell, value)?);
    } else if numeric {
        new.push_str(&format!(r#"><v xmlns="{namespace}">{value}</v>"#));
    } else {
        let value = shared::escape_xml(value);
        new.push_str(&format!(
            r#"><is xmlns="{namespace}"><t xml:space="preserve">{value}</t></is>"#
        ));
    }
    new.push_str(&close);
    Ok((range, new))
}

fn append_cell(out: &mut String, edit: &CellEdit<'_>, namespace: &str) -> Result<(), Error> {
    let address = edit.cell.address;
    let value = edit.replacement.as_ref();
    if eligible_value(value, CellKind::Number) {
        write!(out, r#"<c xmlns="{namespace}" r="{address}"><v>{value}</v></c>"#)
    } else {
        let value = shared::escape_xml(value);
        write!(out, r#"<c xmlns="{namespace}" r="{address}" t="inlineStr"><is><t xml:space="preserve">{value}</t></is></c>"#)
    }
    .map_err(|error| super::invalid(error.to_string()))
}

fn update_dimension(
    root: Node<'_, '_>,
    coordinates: &[(usize, usize)],
    replacements: &mut Vec<(Range<usize>, String)>,
) -> Result<(), Error> {
    let mut dimensions = root.children().filter(|child| ss(*child, "dimension"));
    let Some(dimension) = dimensions.next() else {
        return Ok(());
    };
    let reference = dimension.attribute_node("ref").ok_or_else(unsupported)?;
    if dimensions.next().is_some() {
        return Err(unsupported());
    }
    let value = reference.value();
    let (start, end) = value.split_once(':').unwrap_or((value, value));
    let (top, left) = parse_coord(start)?;
    let (bottom, right) = parse_coord(end)?;
    if top > bottom || left > right {
        return Err(unsupported());
    }
    let (mut first_row, mut first_col, mut last_row, mut last_col) = (top, left, bottom, right);
    for &(row, col) in coordinates {
        first_row = first_row.min(row);
        last_row = last_row.max(row);
        first_col = first_col.min(col);
        last_col = last_col.max(col);
    }
    if (top, left, bottom, right) != (first_row, first_col, last_row, last_col) {
        let ref1 = crate::office::cell_address(first_row - 1, first_col - 1);
        let ref2 = crate::office::cell_address(last_row - 1, last_col - 1);
        replacements.push((reference.range_value(), format!("{ref1}:{ref2}")));
    }
    Ok(())
}
