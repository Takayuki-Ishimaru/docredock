//! Applies verified edits to XLSX cell grids.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::File,
    io::{Read, Seek},
    ops::Range,
};

use roxmltree::{Document, Node, ParsingOptions};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    editable::{open_unsigned_package, Prepared},
    hash_matches, hex_digest, invalid, read_bounded, read_json, Error, MAX_METADATA_BYTES,
};

pub(crate) mod additions;
mod expression;
mod formula;
pub(crate) mod shared;
pub(crate) mod structure;

const MAX_EDITS: usize = 10_000;
const MAX_RANGE_PROBES: usize = 1_000_000;
const WORKBOOK: &str = "xl/workbook.xml";
const SS: [&str; 2] = [
    "http://schemas.openxmlformats.org/spreadsheetml/2006/main",
    "http://purl.oclc.org/ooxml/spreadsheetml/main",
];

#[derive(Clone, Copy, PartialEq)]
enum CellKind {
    Number,
    Inline,
    Shared(usize),
    Formula,
    Vacant,
    Blank,
}

impl CellKind {
    fn empty(self) -> bool {
        matches!(self, Self::Vacant | Self::Blank)
    }
}

#[derive(Clone, Copy)]
struct Cell<'a> {
    id: &'a str,
    part: &'a str,
    sheet: &'a str,
    address: &'a str,
    original: &'a str,
    kind: CellKind,
    calculated: bool,
    indirect_input: bool,
    formula: Option<formula::Baseline<'a>>,
    rich_runs: Option<&'a [Value]>,
}

struct CellEdit<'a> {
    cell: Cell<'a>,
    span: Range<usize>,
    replacement: Cow<'a, str>,
    rich_runs: Option<Vec<String>>,
    projected_only: bool,
    value_override: bool,
    new_formula: bool,
}

struct TableEdits<'a> {
    block_id: String,
    span: Range<usize>,
    edits: Vec<CellEdit<'a>>,
    structure: Option<SheetStructure<'a>>,
}

struct SheetStructure<'a> {
    node: &'a str,
    part: &'a str,
    sheet: &'a str,
    directive_start: usize,
    operations: Vec<structure::Operation>,
}

pub(super) fn describe_edits(
    markdown_bytes: &[u8],
    graph: &Value,
    projection_map: &[u8],
    baseline_hash: &Value,
    original: impl FnOnce() -> Result<File, Error>,
) -> Result<(Vec<super::revision::Mutation>, BTreeSet<String>), Error> {
    let markdown =
        std::str::from_utf8(markdown_bytes).map_err(|error| invalid(error.to_string()))?;
    let tables = plan(markdown, graph, projection_map, baseline_hash)?;
    let structures = tables.iter().filter_map(|table| table.structure.as_ref());
    let mutations = structures
        .flat_map(|sheet| {
            sheet.operations.iter().map(|operation| {
                let description = operation.describe();
                let insertion = matches!(operation.kind(), "insert_row" | "insert_column");
                let (before, after) = if insertion {
                    (None, Some(description))
                } else {
                    (Some(description), None)
                };
                super::revision::Mutation {
                    id: None,
                    part: sheet.part.to_owned(),
                    kind: operation.kind(),
                    before,
                    after,
                }
            })
        })
        .collect::<Vec<_>>();
    let edits = tables
        .iter()
        .flat_map(|table| &table.edits)
        .filter(|edit| !edit.projected_only)
        .map(|edit| {
            let (before, after) = if let Some(formula) = edit.cell.formula {
                (
                    format!("={}", formula.expression),
                    if edit.value_override {
                        edit.replacement.to_string()
                    } else {
                        format!("={}", edit.replacement)
                    },
                )
            } else if edit.new_formula {
                (
                    edit.cell.original.to_owned(),
                    format!("={}", edit.replacement),
                )
            } else if let Some(runs) = &edit.rich_runs {
                (edit.cell.original.to_owned(), runs.concat())
            } else {
                (edit.cell.original.to_owned(), edit.replacement.to_string())
            };
            let vacant = edit.cell.kind == CellKind::Vacant;
            super::revision::Mutation {
                id: Some(edit.cell.id.to_owned()),
                part: edit.cell.part.to_owned(),
                kind: if vacant {
                    "insert_cell"
                } else {
                    "replace_content"
                },
                before: (!vacant).then_some(before),
                after: Some(after),
            }
        })
        .chain(mutations)
        .collect::<Vec<_>>();
    let check_indirect = has_verified_indirect_input(graph);
    let changed_parts = if (check_indirect && !edits.is_empty())
        || tables.iter().any(|table| {
            table.structure.is_some() || table.edits.iter().any(formula::needs_verified_book)
        }) {
        prepare_planned(original()?, tables, check_indirect)?
            .changed_parts()
            .map(str::to_owned)
            .collect()
    } else {
        if !edits.is_empty() {
            let mut archive = open_unsigned_package(original()?)?;
            let mut edited_parts = BTreeMap::<&str, Vec<&str>>::new();
            for edit in tables
                .iter()
                .flat_map(|table| &table.edits)
                .filter(|edit| !edit.projected_only)
            {
                edited_parts
                    .entry(edit.cell.part)
                    .or_default()
                    .push(edit.cell.address);
            }
            for (part, addresses) in edited_parts {
                let xml = read_xml(&mut archive, part)?;
                structure::guard_table_values(
                    &mut archive,
                    part,
                    &xml,
                    addresses.into_iter().map(parse_coord),
                )?;
            }
        }
        BTreeSet::new()
    };
    Ok((edits, changed_parts))
}

pub(super) fn prepare(
    original: File,
    markdown_bytes: &[u8],
    graph: &Value,
    projection_map: &[u8],
    baseline_hash: &Value,
) -> Result<Prepared, Error> {
    let markdown =
        std::str::from_utf8(markdown_bytes).map_err(|error| invalid(error.to_string()))?;
    prepare_planned(
        original,
        plan(markdown, graph, projection_map, baseline_hash)?,
        has_verified_indirect_input(graph),
    )
}

fn has_verified_indirect_input(graph: &Value) -> bool {
    graph["partitions"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|part| part["nodes"].as_array().into_iter().flatten())
        .any(|node| {
            node["extensions"]["verified_indirect_workbook"] == true
                || node["extensions"]["verified_indirect_input"] == true
        })
}

fn prepare_planned(
    original: File,
    tables: Vec<TableEdits<'_>>,
    check_indirect: bool,
) -> Result<Prepared, Error> {
    let mut by_part: BTreeMap<&str, Vec<CellEdit<'_>>> = BTreeMap::new();
    let mut structural_changes = BTreeMap::new();
    for table in tables {
        for edit in table.edits {
            if !edit.projected_only {
                by_part.entry(edit.cell.part).or_default().push(edit);
            }
        }
        if let Some(sheet) = table.structure {
            if structural_changes.insert(sheet.part, sheet).is_some() {
                return Err(structure::unsupported());
            }
        }
    }

    let additions = by_part
        .values()
        .flatten()
        .filter(|edit| edit.cell.kind.empty() && !edit.new_formula)
        .map(|edit| (edit.cell.part, edit.cell.sheet))
        .collect::<BTreeSet<_>>();
    let original_for_additions = (!additions.is_empty())
        .then(|| original.try_clone())
        .transpose()?;
    let original_for_structure = (!structural_changes.is_empty()
        || (check_indirect && !by_part.is_empty())
        || by_part.values().flatten().any(formula::needs_verified_book))
    .then(|| original.try_clone())
    .transpose()?;
    let mut archive = open_unsigned_package(original)?;
    if by_part.is_empty() && structural_changes.is_empty() {
        return Ok(Prepared::new(archive, BTreeMap::new()));
    }
    if let Some(source) = original_for_additions {
        let relationship =
            super::editable::package_relationship(&mut archive, "_rels/.rels", "officeDocument")?;
        if !matches!(
            relationship.as_deref(),
            Some("xl/workbook.xml" | "/xl/workbook.xml")
        ) {
            return Err(unsupported());
        }
        additions::verify_workbook(source, &additions)?;
    }
    let mut structural_sheets = if let Some(source) = original_for_structure {
        let original = zip::ZipArchive::new(source).map_err(|error| invalid(error.to_string()))?;
        let sheets = crate::office::source_sheet_names(original)
            .map_err(|error| invalid(error.to_string()))?;
        let verified = structure::verify_book(&mut archive, &sheets)?;
        for edit in by_part.values().flatten() {
            if verified.is_table_header(edit.cell.sheet, edit.cell.address)? {
                return Err(Error::Unsupported(
                    "An Excel structural edit cannot also change a table header value.",
                ));
            }
        }
        for (part, edit) in &structural_changes {
            if !sheets.as_array().is_some_and(|sheets| {
                sheets.iter().any(|sheet| {
                    sheet["part"] == *part
                        && sheet["name"] == edit.sheet
                        && sheet["hidden"] == false
                })
            }) {
                return Err(structure::unsupported());
            }
        }
        Some((sheets, verified))
    } else {
        None
    };
    let mut updated = BTreeMap::new();
    let workbook = read_xml(&mut archive, WORKBOOK)?;
    let shared_strings = if by_part
        .values()
        .flatten()
        .any(|edit| matches!(edit.cell.kind, CellKind::Shared(_)))
    {
        Some(shared::load(&mut archive)?.ok_or_else(unsupported)?)
    } else {
        None
    };
    let formulas: Vec<_> = by_part
        .values()
        .flatten()
        .filter(|edit| edit.cell.formula.is_some() || edit.new_formula)
        .collect();
    let verify_indirect = structural_sheets.as_ref().is_some_and(|(_, book)| {
        book.has_indirect_inputs()
            || formulas
                .iter()
                .any(|edit| !edit.value_override && structure::mentions_indirect(&edit.replacement))
    });
    let mut changed_addresses = BTreeMap::<String, BTreeSet<String>>::new();
    if verify_indirect && structural_changes.is_empty() {
        for edit in by_part.values().flatten() {
            changed_addresses
                .entry(edit.cell.sheet.to_uppercase())
                .or_default()
                .insert(edit.cell.address.to_owned());
        }
    }
    let removed_shared_reference = formulas
        .iter()
        .any(|edit| edit.new_formula && matches!(edit.cell.kind, CellKind::Shared(_)));
    let discarded_chain = if formulas.is_empty() && structural_sheets.is_none() {
        None
    } else {
        formula::verify_workbook(
            &mut archive,
            &workbook,
            &formulas,
            &mut updated,
            structural_sheets.as_mut().map(|(_, verified)| verified),
        )?
    };
    let has_value_edits = !by_part.is_empty();
    for (part, changes) in by_part {
        let xml = read_xml(&mut archive, part)?;
        if structural_sheets.is_none() {
            structure::guard_table_values(
                &mut archive,
                part,
                &xml,
                changes.iter().map(|edit| parse_coord(edit.cell.address)),
            )?;
        }
        updated.insert(
            part.to_owned(),
            patch_sheet(&xml, &changes, shared_strings.as_ref())?,
        );
    }
    let structural_formulas = if !structural_changes.is_empty() {
        let (sheets, verified) = structural_sheets
            .as_ref()
            .ok_or_else(structure::unsupported)?;
        let operations = structural_changes
            .values()
            .map(|change| (change.sheet.to_uppercase(), change.operations.as_slice()))
            .collect();
        structure::patch_book(&mut archive, sheets, verified, &operations, &mut updated)?
    } else {
        false
    };
    if removed_shared_reference {
        structure::clear_shared_string_counts(&mut archive, &mut updated)?;
    }
    if verify_indirect {
        let (sheets, _) = structural_sheets
            .as_ref()
            .ok_or_else(structure::unsupported)?;
        structure::verify_indirect_result(&mut archive, sheets, &mut updated, &changed_addresses)?;
    }
    if has_value_edits || structural_formulas {
        let source = updated
            .get(WORKBOOK)
            .map_or(workbook.as_str(), String::as_str);
        let recalculated = mark_recalculation(source)?;
        updated.insert(WORKBOOK.to_owned(), recalculated);
    }
    let mut prepared = Prepared::new(archive, updated);
    if let Some(part) = discarded_chain {
        prepared.remove_part(part);
    }
    Ok(prepared)
}

fn read_xml<R: Read + Seek>(archive: &mut zip::ZipArchive<R>, part: &str) -> Result<String, Error> {
    let entry = archive
        .by_name(part)
        .map_err(|error| invalid(error.to_string()))?;
    let size = entry.size();
    if !entry.is_file() || entry.encrypted() || entry.is_symlink() || size > MAX_METADATA_BYTES {
        return Err(unsupported());
    }
    let data = read_bounded(entry, size)?;
    if data.len() as u64 != size {
        return Err(invalid(
            "Worksheet size does not match the original archive.",
        ));
    }
    String::from_utf8(data).map_err(|error| invalid(error.to_string()))
}

fn eligible_cells(graph: &Value) -> Result<HashMap<(&str, &str), Cell<'_>>, Error> {
    let mut cells = HashMap::new();
    for partition in graph["partitions"].as_array().into_iter().flatten() {
        let Some(partition_id) = partition["id"].as_str() else {
            continue;
        };
        for node in partition["nodes"].as_array().into_iter().flatten() {
            let info = &node["extensions"];
            if node["kind"] != "cell"
                || node["layer"] != "body"
                || node["editability"] != "editable_in_place"
                || node["content"]["$kind"] != "text"
                || info["hidden_row"] != false
                || info["hidden_column"] != false
                || info["sheet_state"] != "visible"
            {
                continue;
            }
            let kind = match (
                info["cell_type"].as_str(),
                info["is_numeric"].as_bool(),
                info["is_formula"].as_bool(),
            ) {
                (None | Some("n"), Some(_), Some(true)) => CellKind::Formula,
                (None | Some("n"), Some(true), Some(false)) => CellKind::Number,
                (Some("vacant"), Some(false), Some(false)) if info["absent_cell"] == true => {
                    CellKind::Vacant
                }
                (Some("blank"), Some(false), Some(false)) if info["absent_cell"] == false => {
                    CellKind::Blank
                }
                (Some("inlineStr"), Some(false), Some(false)) => CellKind::Inline,
                (Some("s"), Some(false), Some(false)) => {
                    let Some(index) = info["shared_string_index"]
                        .as_u64()
                        .and_then(|value| usize::try_from(value).ok())
                    else {
                        continue;
                    };
                    CellKind::Shared(index)
                }
                _ => continue,
            };
            let source = &node["source"];
            let Some(id) = node["id"].as_str() else {
                continue;
            };
            let Some(part) = source["part_uri"]
                .as_str()
                .map(|path| path.strip_prefix('/').unwrap_or(path))
                .filter(|part| part.starts_with("xl/worksheets/") && part.ends_with(".xml"))
            else {
                continue;
            };
            let Some(address) = info["address"]
                .as_str()
                .filter(|value| address_parts(value).is_some())
            else {
                continue;
            };
            if !source["locators"].as_array().is_some_and(|locators| {
                locators
                    .iter()
                    .filter(|locator| locator["kind"] == "cell_address")
                    .count()
                    == 1
                    && locators.iter().any(|locator| {
                        locator["kind"] == "cell_address" && locator["value"] == address
                    })
            }) {
                continue;
            }
            let Some(original) = node["content"]["text"].as_str() else {
                continue;
            };
            let sheet = info["sheet_name"].as_str().unwrap_or_default();
            if kind.empty()
                && (sheet.is_empty()
                    || partition["source_part_uri"]
                        .as_str()
                        .and_then(|uri| uri.strip_prefix('/'))
                        != Some(part))
            {
                continue;
            }
            let rich_runs = if let Some(values) = info["rich_text_runs"].as_array() {
                let Some(runs) = rich_values(values) else {
                    continue;
                };
                if !matches!(kind, CellKind::Shared(_) | CellKind::Inline)
                    || runs.concat() != original
                    || shared::project(&runs).is_none()
                {
                    continue;
                }
                Some(values.as_slice())
            } else {
                None
            };
            let formula = if kind == CellKind::Formula {
                let Some(value) = formula::baseline(info, original) else {
                    continue;
                };
                Some(value)
            } else {
                if rich_runs.is_none()
                    && !(kind.empty() && original.is_empty())
                    && !eligible_value(original, kind)
                {
                    continue;
                }
                None
            };
            if cells
                .insert(
                    (partition_id, address),
                    Cell {
                        id,
                        part,
                        sheet,
                        address,
                        original,
                        kind,
                        calculated: info["verified_calculated_column"] == true,
                        indirect_input: info["verified_indirect_input"] == true,
                        formula,
                        rich_runs,
                    },
                )
                .is_some()
            {
                return Err(invalid("Worksheet edit anchors are ambiguous."));
            }
        }
    }
    Ok(cells)
}

fn rich_values(values: &[Value]) -> Option<Vec<&str>> {
    values.iter().map(Value::as_str).collect()
}

fn plan<'a>(
    markdown: &'a str,
    graph: &'a Value,
    map: &[u8],
    baseline_hash: &Value,
) -> Result<Vec<TableEdits<'a>>, Error> {
    let cells = eligible_cells(graph)?;
    let mut tables = Vec::new();
    let mut changed_sheets = BTreeSet::new();
    let mut partition = None;
    let mut edit_count = 0;
    let mut structure_count = 0;
    let mut lines = markdown
        .split_inclusive('\n')
        .scan(0usize, |offset, line| {
            let start = *offset;
            *offset += line.len();
            Some((start, line))
        })
        .peekable();
    while let Some((offset, raw)) = lines.next() {
        let line = raw.trim_end_matches(['\r', '\n']);
        if let Some(fields) = marker(line, "partition-begin") {
            partition = fields
                .strip_prefix("id=")
                .and_then(|fields| fields.rsplit_once(" baseline_nodes="))
                .map(|(id, _)| id)
                .or_else(|| field(fields, "id"));
        } else if marker(line, "partition-end").is_some() || line == "<!--drmd:partition-end-->" {
            partition = None;
        } else if let (Some(partition), Some(fields)) = (partition, marker(line, "sheet-table")) {
            if field(fields, "editability") != Some("cell-grid")
                || !field(fields, "operations")
                    .is_some_and(|ops| ops.split(',').any(|op| op == "replace-cell"))
            {
                continue;
            }
            let Some(range) = field(fields, "range") else {
                continue;
            };
            let Some(columns) = field(fields, "source-columns") else {
                continue;
            };
            let Some(rows) = field(fields, "source-rows") else {
                continue;
            };
            let columns: Vec<_> = columns.split(',').collect();
            let rows: Vec<_> = rows.split(',').collect();
            if !ordered_coordinates(&columns, &rows) {
                return Err(unsupported());
            }
            let directive_start = offset + raw.len();
            let mut operations = Vec::new();
            let mut last_row = rows
                .last()
                .and_then(|row| row.parse().ok())
                .ok_or_else(unsupported)?;
            let mut last_column = columns
                .last()
                .and_then(|column| column_number(column))
                .ok_or_else(unsupported)?;
            while let Some(fields) = lines
                .peek()
                .and_then(|(_, line)| marker(line.trim_end_matches(['\r', '\n']), "sheet-edit"))
            {
                if structure_count == structure::MAX_OPERATIONS {
                    return Err(structure::unsupported());
                }
                let operation = structure::Operation::parse(fields)?;
                operation.constrain(&mut last_row, &mut last_column)?;
                operations.push(operation);
                structure_count += 1;
                lines.next();
            }
            let start = lines.peek().map_or(directive_start, |(offset, _)| *offset);
            let structure = if operations.is_empty() {
                None
            } else {
                if !field(fields, "constraints").is_some_and(|values| {
                    values
                        .split(',')
                        .any(|value| value == "source-structure-v1")
                }) {
                    return Err(structure::unsupported());
                }
                let (node, part, sheet) = structure_target(graph, partition, range)?;
                if !changed_sheets.insert(part) {
                    return Err(structure::unsupported());
                }
                Some(SheetStructure {
                    node,
                    part,
                    sheet,
                    directive_start,
                    operations,
                })
            };
            let mut end = start;
            let mut table = TableEdits {
                block_id: format!("sheet-table:{partition}:{range}"),
                span: start..start,
                edits: Vec::new(),
                structure,
            };
            let formula_policy = field(fields, "constraints").is_some_and(|constraints| {
                constraints
                    .split(',')
                    .any(|constraint| constraint == "safe-formula")
            });
            let insert_policy = field(fields, "operations")
                .is_some_and(|ops| ops.split(',').any(|op| op == "insert-cell"));
            for row in rows
                .iter()
                .copied()
                .take(1)
                .chain(std::iter::once(""))
                .chain(rows.iter().copied().skip(1))
            {
                let (offset, line) = lines.next().ok_or_else(unsupported)?;
                let ranges =
                    cells_in_row(line.trim_end_matches(['\r', '\n'])).ok_or_else(unsupported)?;
                if ranges.len() != columns.len() {
                    return Err(unsupported());
                }
                end = offset + line.len();
                if row.is_empty() {
                    if !ranges.iter().all(|span| {
                        line[span.clone()]
                            .trim_matches(':')
                            .bytes()
                            .all(|byte| byte == b'-')
                            && line[span.clone()].trim_matches(':').len() >= 3
                    }) {
                        return Err(unsupported());
                    }
                    continue;
                }
                for (column, span) in columns.iter().zip(ranges) {
                    let address = format!("{column}{row}");
                    let Some(&cell) = cells.get(&(partition, &address)) else {
                        continue;
                    };
                    let value = &line[span.clone()];
                    let mut rich_runs = None;
                    let mut projected_only = false;
                    let mut value_override = false;
                    let override_formula = (formula_policy
                        && cell.calculated
                        && cell.formula.is_none()
                        && value != cell.original)
                        .then(|| formula::decode_override(value))
                        .flatten()
                        .filter(|_| {
                            cell.rich_runs.is_none_or(|runs| {
                                !shared::equivalent_unmarked(runs.len(), cell.original, value)
                                    && rich_values(runs)
                                        .and_then(|runs| shared::project(&runs))
                                        .is_some_and(|baseline| baseline != value)
                            })
                        });
                    let new_formula = override_formula.is_some();
                    let replacement = override_formula.or_else(|| {
                        match (cell.formula, cell.rich_runs, cell.kind) {
                            (Some(formula), _, _) if formula_policy => formula::decode_edit(
                                formula, value,
                            )
                            .map(|(replacement, is_value)| {
                                value_override = is_value;
                                replacement
                            }),
                            (None, Some(runs), _) => {
                                projected_only =
                                    shared::equivalent_unmarked(runs.len(), cell.original, value);
                                rich_runs = rich_values(runs)
                                    .and_then(|runs| shared::decode_edit(&runs, value));
                                (projected_only || rich_runs.is_some())
                                    .then_some(Cow::Borrowed(value))
                            }
                            (None, None, kind) if kind.empty() && insert_policy => {
                                additions::decode(value).map(Cow::Owned)
                            }
                            (None, None, _)
                                if value != cell.original && eligible_value(value, cell.kind) =>
                            {
                                Some(Cow::Borrowed(value))
                            }
                            _ => None,
                        }
                    });
                    let Some(replacement) = replacement else {
                        continue;
                    };
                    edit_count += 1;
                    if edit_count > MAX_EDITS {
                        return Err(unsupported());
                    }
                    // Empty table cells have no payload. Reconstruct their
                    // original padding along with the added or removed text.
                    let span = if cell.kind.empty() || (value_override && value.is_empty()) {
                        let start = line[..span.start].trim_end().len();
                        let end =
                            span.end + line[span.end..].len() - line[span.end..].trim_start().len();
                        start..end
                    } else {
                        span
                    };
                    table.edits.push(CellEdit {
                        cell,
                        span: offset + span.start..offset + span.end,
                        replacement,
                        rich_runs,
                        projected_only,
                        value_override,
                        new_formula,
                    });
                }
            }
            if let Some(structure) = &table.structure {
                for edit in table.edits.iter().filter(|edit| !edit.projected_only) {
                    if edit.cell.part != structure.part
                        || !structure::retains(edit.cell.address, &structure.operations)?
                    {
                        return Err(structure::unsupported());
                    }
                }
            }
            if !table.edits.is_empty() || table.structure.is_some() {
                table.span.end = end;
                tables.push(table);
            }
        }
    }
    if tables.is_empty() {
        return Err(unsupported());
    }
    verify_reconstruction(markdown, &tables, map, baseline_hash)?;
    Ok(tables)
}

fn structure_target<'a>(
    graph: &'a Value,
    partition: &str,
    range: &str,
) -> Result<(&'a str, &'a str, &'a str), Error> {
    let mut partitions = graph["partitions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|value| value["id"] == partition);
    let partition = partitions.next().ok_or_else(structure::unsupported)?;
    let mut candidates = partition["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|node| {
            node["kind"] == "table"
                && node["layer"] == "body"
                && node["editability"] == "editable_with_constraints"
                && node["extensions"]["xlsx_sheet_structure"] == true
                && node["extensions"]["range"] == range
                && node["source"]["format"] == "xlsx"
                && node["source"]["part_uri"] == partition["source_part_uri"]
        });
    let candidate = candidates.next().ok_or_else(structure::unsupported)?;
    if candidates.next().is_some() || partitions.next().is_some() {
        return Err(structure::unsupported());
    }
    let id = candidate["id"]
        .as_str()
        .ok_or_else(structure::unsupported)?;
    let part = candidate["source"]["part_uri"]
        .as_str()
        .and_then(|part| part.strip_prefix('/'))
        .filter(|part| part.starts_with("xl/worksheets/") && part.ends_with(".xml"))
        .ok_or_else(structure::unsupported)?;
    let sheet = candidate["extensions"]["sheet_name"]
        .as_str()
        .ok_or_else(structure::unsupported)?;
    Ok((id, part, sheet))
}

fn verify_reconstruction(
    markdown: &str,
    tables: &[TableEdits<'_>],
    map: &[u8],
    baseline_hash: &Value,
) -> Result<(), Error> {
    let mut changed = HashMap::new();
    for table in tables {
        for edit in &table.edits {
            if changed
                .insert(edit.cell.id, ("table_cell", table.block_id.as_str()))
                .is_some()
            {
                return Err(unsupported());
            }
        }
        if let Some(structure) = &table.structure {
            if changed
                .insert(structure.node, ("primary_text", structure.node))
                .is_some()
            {
                return Err(unsupported());
            }
        }
    }
    let map = std::str::from_utf8(map).map_err(|error| invalid(error.to_string()))?;
    let mut ranges = HashMap::new();
    for line in map
        .trim_start_matches('\u{feff}')
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let entry = read_json(line.as_bytes())?;
        let (Some(id), Some(block)) = (
            entry["node_id"].as_str(),
            entry["projection_block_id"].as_str(),
        ) else {
            continue;
        };
        let Some((&id, (expected_role, expected_block))) = changed.get_key_value(id) else {
            continue;
        };
        if entry["role"] != *expected_role || block != *expected_block {
            return Err(unsupported());
        }
        let range = &entry["markdown_range"];
        let start = range["start"].as_u64().ok_or_else(unsupported)?;
        let length = range["length"].as_u64().ok_or_else(unsupported)?;
        let end = range["end"].as_u64().ok_or_else(unsupported)?;
        if start.checked_add(length) != Some(end) || ranges.insert(id, start..end).is_some() {
            return Err(unsupported());
        }
    }
    let mut hash = Sha256::new();
    let mut position = 0;
    let mut units = 0u64;
    let mut append = |text: &str| {
        hash.update(text.as_bytes());
        units += text.encode_utf16().count() as u64;
        units
    };
    for table in tables {
        let marker_end = table
            .structure
            .as_ref()
            .map_or(table.span.start, |structure| structure.directive_start);
        let start = append(&markdown[position..marker_end]);
        position = table.span.start;
        for edit in &table.edits {
            append(&markdown[position..edit.span.start]);
            if let Some(formula) = edit.cell.formula {
                let cleared = edit.value_override && edit.replacement.is_empty();
                if cleared {
                    append(" ");
                }
                append(&formula::project(formula));
                if cleared {
                    append(" ");
                }
            } else if let Some(runs) = edit.cell.rich_runs {
                let runs = rich_values(runs).ok_or_else(unsupported)?;
                append(&shared::project(&runs).ok_or_else(unsupported)?);
            } else if edit.cell.kind.empty() {
                append("  ");
            } else {
                append(edit.cell.original);
            }
            position = edit.span.end;
        }
        let end = append(&markdown[position..table.span.end]);
        if !table
            .edits
            .iter()
            .all(|edit| ranges.get(edit.cell.id) == Some(&(start..end)))
        {
            return Err(unsupported());
        }
        if let Some(structure) = &table.structure {
            if ranges.get(structure.node) != Some(&(start..end)) {
                return Err(structure::unsupported());
            }
        }
        position = table.span.end;
    }
    append(&markdown[position..]);
    if !hash_matches(&hex_digest(&hash.finalize()), baseline_hash) {
        return Err(unsupported());
    }
    Ok(())
}

fn marker<'a>(line: &'a str, kind: &str) -> Option<&'a str> {
    line.strip_prefix("<!--drmd:")?
        .strip_prefix(kind)?
        .strip_prefix(' ')?
        .strip_suffix("-->")
}

fn field<'a>(marker: &'a str, key: &str) -> Option<&'a str> {
    marker
        .split_ascii_whitespace()
        .filter_map(|field| field.split_once('='))
        .find_map(|(name, value)| (name == key).then_some(value))
}

fn cells_in_row(line: &str) -> Option<Vec<Range<usize>>> {
    let bytes = line.as_bytes();
    if !line.starts_with('|') || !line.ends_with('|') {
        return None;
    }
    let mut cells = Vec::new();
    let mut start = 1;
    let mut escaped = false;
    for (index, byte) in bytes.iter().copied().enumerate().skip(1) {
        if byte == b'|' && !escaped {
            let raw = &line[start..index];
            let value = raw.trim();
            let left = raw.len() - raw.trim_start().len();
            cells.push(start + left..start + left + value.len());
            start = index + 1;
        }
        escaped = byte == b'\\' && !escaped;
    }
    (start == line.len()).then_some(cells)
}

fn column_number(column: &str) -> Option<usize> {
    if column.is_empty()
        || column.len() > 3
        || !column.bytes().all(|byte| byte.is_ascii_uppercase())
    {
        return None;
    }
    let number = column
        .bytes()
        .fold(0, |sum, byte| sum * 26 + usize::from(byte - b'A') + 1);
    (number <= 16_384).then_some(number)
}

fn address_parts(address: &str) -> Option<(&str, usize)> {
    let first_digit = address.find(|character: char| character.is_ascii_digit())?;
    let (column, row) = address.split_at(first_digit);
    column_number(column)?;
    let number = row.parse().ok()?;
    (!row.starts_with('0')
        && row.bytes().all(|byte| byte.is_ascii_digit())
        && (1..=1_048_576).contains(&number))
    .then_some((column, number))
}

fn ordered_coordinates(columns: &[&str], rows: &[&str]) -> bool {
    let ascending = |values: Vec<Option<usize>>| {
        values.iter().all(Option::is_some) && values.windows(2).all(|pair| pair[0] < pair[1])
    };
    columns.len().saturating_mul(rows.len()) <= 500_000
        && ascending(columns.iter().map(|column| column_number(column)).collect())
        && ascending(
            rows.iter()
                .map(|row| address_parts(&format!("A{row}")).map(|(_, number)| number))
                .collect(),
        )
}

fn eligible_value(text: &str, kind: CellKind) -> bool {
    if text.is_empty() || text.len() > 64_000 || text.trim() != text {
        return false;
    }
    match kind {
        CellKind::Number => {
            text.bytes().all(|byte| {
                byte.is_ascii_digit() || matches!(byte, b'+' | b'-' | b'.' | b'e' | b'E')
            }) && text.parse::<f64>().is_ok_and(f64::is_finite)
        }
        CellKind::Inline | CellKind::Shared(_) => {
            !text.starts_with(['=', '+', '-', '@', '#', '>'])
                && !text.contains([
                    '\\', '|', '<', '>', '&', '*', '_', '~', '`', '[', ']', '\u{fffe}', '\u{ffff}',
                ])
                && !text.chars().any(char::is_control)
        }
        CellKind::Formula | CellKind::Vacant | CellKind::Blank => false,
    }
}

pub(super) fn projection_cell(info: &Value, text: &str) -> Option<String> {
    if info["is_formula"] == true {
        return formula::baseline(info, text).map(formula::project);
    }
    if let Some(runs) = info["rich_text_runs"].as_array() {
        let runs = rich_values(runs)?;
        return (runs.concat() == text)
            .then(|| shared::project(&runs))
            .flatten();
    }
    let kind = match info["cell_type"].as_str()? {
        "n" => CellKind::Number,
        "inlineStr" => CellKind::Inline,
        "vacant" if text.is_empty() && info["absent_cell"] == true => return Some(String::new()),
        "blank" if text.is_empty() && info["absent_cell"] == false => return Some(String::new()),
        "s" => CellKind::Shared(usize::try_from(info["shared_string_index"].as_u64()?).ok()?),
        _ => return None,
    };
    eligible_value(text, kind).then(|| text.to_owned())
}

fn ss(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == name
        && node
            .tag_name()
            .namespace()
            .is_some_and(|uri| SS.contains(&uri))
}

fn patch_sheet(
    xml: &str,
    changes: &[CellEdit<'_>],
    shared_strings: Option<&shared::Table>,
) -> Result<String, Error> {
    let doc = parse_xml(xml)?;
    let root = doc.root_element();
    if !ss(root, "worksheet") {
        return Err(unsupported());
    }
    let data = only_sheet_data(root)?;
    let wanted: HashMap<_, _> = changes
        .iter()
        .map(|edit| (edit.cell.address, edit))
        .collect();
    if wanted.len() != changes.len() {
        return Err(unsupported());
    }
    let mut formats = root.children().filter(|&node| ss(node, "sheetFormatPr"));
    let default_hidden =
        xml_flag(formats.next().and_then(|node| node.attribute("zeroHeight")))?.unwrap_or(false);
    if formats.next().is_some() {
        return Err(unsupported());
    }
    check_range_owners(root, data, wanted.keys().copied())?;
    formula::verify_sheet(
        root,
        changes
            .iter()
            .filter(|edit| edit.cell.formula.is_some() || edit.new_formula)
            .map(|edit| edit.cell.address),
    )?;
    if changes
        .iter()
        .any(|edit| edit.cell.kind.empty() && !edit.new_formula)
    {
        additions::verify_sheet(root, data)?;
    }
    let mut replacements = Vec::new();
    let mut shared_replacements = Vec::new();
    let mut matched = BTreeSet::new();
    for row in data.children().filter(|&child| ss(child, "row")) {
        for cell in row.children().filter(|&child| ss(child, "c")) {
            let Some(edit) = cell.attribute("r").and_then(|address| wanted.get(address)) else {
                continue;
            };
            if !matched.insert(edit.cell.address)
                || xml_flag(row.attribute("hidden"))?.unwrap_or(default_hidden)
            {
                return Err(unsupported());
            }
            if edit.cell.kind == CellKind::Vacant {
                return Err(unsupported());
            }
            if edit.cell.kind == CellKind::Blank {
                shared_replacements.push(additions::fill_blank(xml, row, cell, edit)?);
                continue;
            }
            if let Some(baseline) = edit.cell.formula {
                formula::patch_cell(xml, row, cell, edit, baseline, &mut shared_replacements)?;
                continue;
            }
            if cell.children().any(|child| ss(child, "f")) {
                return Err(unsupported());
            }
            if let CellKind::Shared(index) = edit.cell.kind {
                let strings = shared_strings.ok_or_else(unsupported)?;
                shared_replacements.extend(patch_shared_string(xml, cell, edit, index, strings)?);
                continue;
            }
            if edit.rich_runs.is_some() || (edit.new_formula && edit.cell.rich_runs.is_some()) {
                if cell.attribute("t") != Some("inlineStr") {
                    return Err(unsupported());
                }
                let current = only_element(cell, "is")?;
                let source = shared::rich(xml, current).ok_or_else(unsupported)?;
                verify_rich(edit, &source)?;
                if edit.new_formula {
                    formula::patch_scalar(
                        cell,
                        current,
                        &edit.replacement,
                        &mut shared_replacements,
                    )?;
                } else {
                    shared_replacements.push(
                        source.replace_runs(edit.rich_runs.as_ref().ok_or_else(unsupported)?)?,
                    );
                }
                continue;
            }
            let leaf = match (edit.cell.kind, cell.attribute("t")) {
                (CellKind::Number, None | Some("n")) => only_element(cell, "v")?,
                (CellKind::Inline, Some("inlineStr")) => {
                    only_element(only_element(cell, "is")?, "t")?
                }
                _ => return Err(unsupported()),
            };
            let mut text = leaf.children();
            let child = text.next().filter(Node::is_text).ok_or_else(unsupported)?;
            if text.next().is_some()
                || child.text() != Some(edit.cell.original)
                || &xml[child.range()] != edit.cell.original
            {
                return Err(unsupported());
            }
            if edit.new_formula {
                let element = if edit.cell.kind == CellKind::Inline {
                    leaf.parent().ok_or_else(unsupported)?
                } else {
                    leaf
                };
                formula::patch_scalar(cell, element, &edit.replacement, &mut shared_replacements)?;
            } else {
                replacements.push((child.range(), edit.replacement.as_ref()));
            }
        }
    }
    let empty = changes
        .iter()
        .filter(|edit| edit.cell.kind.empty() && !edit.new_formula);
    let inserted = additions::patch(xml, root, data, empty, &mut shared_replacements)?;
    let mut replacements = replacements
        .into_iter()
        .map(|(span, text)| (span, Cow::Borrowed(text)))
        .chain(
            shared_replacements
                .into_iter()
                .map(|(span, text)| (span, Cow::Owned(text))),
        )
        .collect::<Vec<_>>();
    replacements.sort_unstable_by_key(|(span, _)| (span.start, span.end));
    if matched.len() + inserted != wanted.len()
        || replacements
            .windows(2)
            .any(|pair| pair[0].0.end > pair[1].0.start)
    {
        return Err(unsupported());
    }
    let mut output = xml.to_owned();
    for (span, text) in replacements.into_iter().rev() {
        output.replace_range(span, text.as_ref());
    }
    if output.len() as u64 > MAX_METADATA_BYTES {
        return Err(unsupported());
    }
    Ok(output)
}

fn patch_shared_string(
    xml: &str,
    cell: Node<'_, '_>,
    edit: &CellEdit<'_>,
    index: usize,
    strings: &shared::Table,
) -> Result<[(Range<usize>, String); 2], Error> {
    let typ = cell
        .attribute_node("t")
        .filter(|typ| typ.value() == "s")
        .ok_or_else(unsupported)?;
    let value = only_element(cell, "v")?;
    let mut children = value.children();
    let text = children
        .next()
        .filter(Node::is_text)
        .ok_or_else(unsupported)?;
    let index_text = text.text().ok_or_else(unsupported)?;
    if children.next().is_some()
        || value.attributes().len() != 0
        || index_text != &xml[text.range()]
        || !index_text.bytes().all(|byte| byte.is_ascii_digit())
        || index_text.parse::<usize>().ok() != Some(index)
    {
        return Err(unsupported());
    }
    let namespace = cell.tag_name().namespace().ok_or_else(unsupported)?;
    let string = strings
        .entries
        .get(index)
        .and_then(Option::as_ref)
        .ok_or_else(unsupported)?;
    if string.text != edit.cell.original {
        return Err(unsupported());
    }
    if edit.new_formula {
        match (&string.rich, edit.cell.rich_runs) {
            (Some(source), Some(_)) => verify_rich(edit, source)?,
            (None, None) => (),
            _ => return Err(unsupported()),
        }
        return Ok([
            (typ.range_value(), "n".to_owned()),
            (
                value.range(),
                formula::replacement_element(cell, &edit.replacement)?,
            ),
        ]);
    }
    let replacement = &edit.replacement;
    let inline = match (&string.rich, &edit.rich_runs) {
        (Some(source), Some(values)) => {
            verify_rich(edit, source)?;
            source.inline(values, namespace)?
        }
        (None, None) => {
            format!(r#"<is xmlns="{namespace}"><t xml:space="preserve">{replacement}</t></is>"#)
        }
        _ => return Err(unsupported()),
    };
    Ok([
        (typ.range_value(), "inlineStr".into()),
        (value.range(), inline),
    ])
}

fn only_sheet_data<'a, 'b>(root: Node<'a, 'b>) -> Result<Node<'a, 'b>, Error> {
    let mut data = root.children().filter(|&child| ss(child, "sheetData"));
    let first = data.next().ok_or_else(unsupported)?;
    if data.next().is_some() {
        return Err(unsupported());
    }
    Ok(first)
}

fn verify_rich(edit: &CellEdit<'_>, source: &shared::Rich) -> Result<(), Error> {
    let expected = edit
        .cell
        .rich_runs
        .and_then(rich_values)
        .ok_or_else(unsupported)?;
    if expected != source.values {
        return Err(unsupported());
    }
    Ok(())
}
fn xml_flag(value: Option<&str>) -> Result<Option<bool>, Error> {
    match value {
        Some("1" | "true") => Ok(Some(true)),
        Some("0" | "false") => Ok(Some(false)),
        Some(_) => Err(unsupported()),
        None => Ok(None),
    }
}

fn check_range_owners<'a>(
    root: Node<'_, '_>,
    data: Node<'_, '_>,
    addresses: impl Iterator<Item = &'a str>,
) -> Result<(), Error> {
    let targets = addresses
        .map(parse_coord)
        .collect::<Result<BTreeSet<_>, _>>()?;
    let mut remaining = MAX_RANGE_PROBES;
    let mut intersects = |reference: &str, allow_top_left: bool| -> Result<bool, Error> {
        let (start, end) = reference.split_once(':').unwrap_or((reference, reference));
        let (r0, c0) = parse_coord(start)?;
        let (r1, c1) = parse_coord(end)?;
        if r0 > r1 || c0 > c1 {
            return Err(unsupported());
        }
        for &(r, c) in targets.range((r0, 0)..=(r1, 16_384)) {
            remaining = remaining.checked_sub(1).ok_or_else(unsupported)?;
            if (c0..=c1).contains(&c) && (!allow_top_left || (r, c) != (r0, c0)) {
                return Ok(true);
            }
        }
        Ok(false)
    };
    if let Some(merges) = root.children().find(|&node| ss(node, "mergeCells")) {
        for merge in merges.children().filter(|&node| ss(node, "mergeCell")) {
            if intersects(merge.attribute("ref").ok_or_else(unsupported)?, true)? {
                return Err(Error::Unsupported(
                    "Cannot replace a covered cell of an Excel merge.",
                ));
            }
        }
    }
    for row in data.children().filter(|&child| ss(child, "row")) {
        for cell in row.children().filter(|&child| ss(child, "c")) {
            let Some(formula) = cell.children().find(|&child| ss(child, "f")) else {
                continue;
            };
            let reference = formula.attribute("ref");
            if reference.is_none() && matches!(formula.attribute("t"), Some("array" | "dataTable"))
            {
                return Err(unsupported());
            }
            if let Some(reference) = reference {
                if intersects(reference, false)? {
                    return Err(Error::Unsupported(
                        "Cannot replace a cell owned by a ranged Excel formula.",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn parse_coord(value: &str) -> Result<(usize, usize), Error> {
    let (column, row) = address_parts(value).ok_or_else(unsupported)?;
    Ok((row, column_number(column).ok_or_else(unsupported)?))
}

fn parse_xml(xml: &str) -> Result<Document<'_>, Error> {
    Document::parse_with_options(
        xml,
        ParsingOptions {
            nodes_limit: 4_000_000,
            ..Default::default()
        },
    )
    .map_err(|error| invalid(error.to_string()))
}

fn mark_recalculation(xml: &str) -> Result<String, Error> {
    let doc = parse_xml(xml)?;
    let root = doc.root_element();
    if !ss(root, "workbook") {
        return Err(unsupported());
    }
    let mut settings = root.children().filter(|&child| ss(child, "calcPr"));
    let mut output = xml.to_owned();
    if let Some(calc) = settings.next() {
        if settings.next().is_some() {
            return Err(unsupported());
        }
        let start = calc.range().start;
        let end = opening_tag_end(xml, start)?;
        let insert = if xml.as_bytes()[end - 1] == b'/' {
            end - 1
        } else {
            end
        };
        let mut patch = Vec::new();
        let mut extra = String::new();
        for (key, value) in [
            ("fullCalcOnLoad", "1"),
            ("forceFullCalc", "1"),
            ("calcCompleted", "0"),
        ] {
            if let Some(attribute) = calc.attribute_node(key) {
                patch.push((attribute.range_value(), value));
            } else {
                use std::fmt::Write as _;
                write!(extra, " {key}=\"{value}\"").map_err(|error| invalid(error.to_string()))?;
            }
        }
        output.insert_str(insert, &extra);
        patch.sort_unstable_by_key(|(span, _)| span.start);
        for (span, value) in patch.into_iter().rev() {
            output.replace_range(span, value);
        }
    } else {
        let after = root.children().find(|child| {
            child.is_element()
                && child.tag_name().namespace() == root.tag_name().namespace()
                && matches!(
                    child.tag_name().name(),
                    "oleSize"
                        | "customWorkbookViews"
                        | "pivotCaches"
                        | "smartTagPr"
                        | "smartTagTypes"
                        | "webPublishing"
                        | "fileRecoveryPr"
                        | "webPublishObjects"
                        | "extLst"
                )
        });
        let insert = match after {
            Some(after) => after.range().start,
            None => xml[..root.range().end]
                .rfind("</")
                .filter(|&point| point > root.range().start)
                .ok_or_else(unsupported)?,
        };
        let namespace = root.tag_name().namespace().ok_or_else(unsupported)?;
        output.insert_str(insert, &format!("<calcPr xmlns=\"{namespace}\" fullCalcOnLoad=\"1\" forceFullCalc=\"1\" calcCompleted=\"0\"/>"));
    }
    Ok(output)
}

fn opening_tag_end(xml: &str, start: usize) -> Result<usize, Error> {
    let mut quote = None;
    xml.as_bytes()[start..]
        .iter()
        .enumerate()
        .find_map(|(offset, &byte)| {
            match quote {
                Some(delimiter) if delimiter == byte => quote = None,
                None if matches!(byte, b'"' | b'\'') => quote = Some(byte),
                None if byte == b'>' => return Some(start + offset),
                _ => (),
            }
            None
        })
        .ok_or_else(unsupported)
}

fn only_element<'a, 'i>(parent: Node<'a, 'i>, name: &str) -> Result<Node<'a, 'i>, Error> {
    let mut elements = parent.children().filter(Node::is_element);
    let first = elements
        .next()
        .filter(|&node| ss(node, name))
        .ok_or_else(unsupported)?;
    if elements.next().is_some() {
        return Err(unsupported());
    }
    Ok(first)
}

fn unsupported() -> Error {
    Error::Unsupported(
        "Excel editable restore requires verified cell values, rich text runs, vacant coordinates, or supported arithmetic formulas.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cell_node(id: &str, address: &str, original: &str, numeric: bool) -> Value {
        json!({
            "id": id, "kind": "cell", "layer": "body", "editability": "editable_in_place",
            "content": { "$kind": "text", "text": original },
            "source": {"part_uri": "xl/worksheets/sheet1.xml",
                "locators": [{"kind": "cell_address", "value": address}] },
            "extensions": {"address": address, "is_numeric": numeric, "is_formula": false,
                "hidden_row": false, "hidden_column": false, "sheet_state": "visible",
                "cell_type": if numeric { "n" } else { "inlineStr" } },
        })
    }

    #[test]
    fn proven_scalar_edits_preserve_the_unmodified_projection_bytes_and_cell_xml() {
        let prefix = "日本😀\n<!--drmd:partition-begin id=sheet-Data-->\n<!--drmd:sheet-table range=A1:B2 source-columns=A,B source-rows=1,2 editability=cell-grid operations=replace-cell-->\n";
        let table = "| Description | Count |\n| --- | --- |\n| Old | 10 |\n";
        let baseline = format!("{prefix}{table}");
        let draft = format!(
            "{prefix}{}",
            table.replace("Old", "新しい").replace("10", "-25")
        );
        let graph = json!({"partitions": [{"id": "sheet-Data", "nodes": [
            cell_node("cell-a", "A2", "Old", false), cell_node("cell-b", "B2", "10", true)
        ]}]});
        let start = prefix.encode_utf16().count();
        let length = table.encode_utf16().count();
        let map = ["cell-a", "cell-b"].map(|node_id| json!({
            "node_id": node_id, "role": "table_cell", "projection_block_id": "sheet-table:sheet-Data:A1:B2",
            "markdown_range": {"start": start, "length": length, "end": start + length}
        }).to_string()).join("\n");
        let hash = json!(hex_digest(&Sha256::digest(baseline.as_bytes())));
        let edits = plan(&draft, &graph, map.as_bytes(), &hash).unwrap();
        assert_eq!(edits[0].edits.len(), 2);
        let original = format!(
            r#"<worksheet xmlns="{}"><sheetData><row r="2">
<c r="A2" s="13" t="inlineStr"><is><t>Old</t></is></c>
<c r="B2" s="7"><v>10</v></c><c r="C2"><f>B2*2</f><v>20</v></c>
</row></sheetData></worksheet>"#,
            SS[0]
        );
        let patched = patch_sheet(&original, &edits[0].edits, None).unwrap();
        assert_eq!(
            patched,
            original
                .replace(">Old<", ">新しい<")
                .replace(">10<", ">-25<")
        );
        assert!(plan(
            &draft.replace("Description", "Other header"),
            &graph,
            map.as_bytes(),
            &hash
        )
        .is_err());
        assert!(plan(
            &draft.replace("-25", "=UPPER(A2)"),
            &graph,
            map.as_bytes(),
            &hash
        )
        .is_err());
    }

    #[test]
    fn recalculation_flags_preserve_other_properties_and_the_workbook_element_order() {
        let workbook = format!(
            r#"<s:workbook xmlns:s="{}"><s:sheets/><s:calcPr calcMode="manual" fullCalcOnLoad='0'/>
<s:extLst/></s:workbook>"#,
            SS[0]
        );
        let patched = mark_recalculation(&workbook).unwrap();
        assert!(patched.contains(r#"calcMode="manual" fullCalcOnLoad='1'"#));
        let parsed = parse_xml(&patched).unwrap();
        let calc = parsed
            .root_element()
            .children()
            .find(|&child| ss(child, "calcPr"))
            .unwrap();
        assert_eq!(calc.attribute("calcCompleted"), Some("0"));
        assert_eq!(calc.attribute("forceFullCalc"), Some("1"));
        let workbook = format!(
            r#"<s:workbook xmlns:s="{}"><s:sheets/><s:extLst/></s:workbook>"#,
            SS[1]
        );
        let patched = mark_recalculation(&workbook).unwrap();
        assert!(patched.find("<calcPr").unwrap() < patched.find("<s:extLst").unwrap());
        assert!(parse_xml(&patched)
            .unwrap()
            .root_element()
            .children()
            .any(|child| ss(child, "calcPr")));
    }

    #[test]
    fn formula_edits_reconstruct_the_projection_and_drop_only_the_edited_cache() {
        let prefix = "<!--drmd:partition-begin id=sheet-Annual 2026 baseline_nodes=1-->\n<!--drmd:sheet-table range=A2:B2 source-columns=A,B source-rows=2 editability=cell-grid operations=replace-cell constraints=safe-formula-->\n";
        let table = "| 3 | `=A2\\*2` → 6 |\n| --- | --- |\n";
        let draft = format!(
            "{prefix}{}",
            table.replace("`=A2\\*2` → 6", "`=($A$2+1)*3`")
        );
        let mut node = cell_node("cell-b", "B2", "6", true);
        node["extensions"]["is_formula"] = json!(true);
        node["extensions"]["formula"] = json!("A2*2");
        node["extensions"]["sheet_name"] = json!("Annual 2026");
        node["extensions"]["has_cached_value"] = json!(true);
        let graph = json!({"partitions": [{"id": "sheet-Annual 2026", "nodes": [node]}]});
        let hash = json!(hex_digest(&Sha256::digest(format!("{prefix}{table}"))));
        let start = prefix.encode_utf16().count();
        let length = table.encode_utf16().count();
        let map = json!({
            "node_id": "cell-b", "role": "table_cell", "projection_block_id": "sheet-table:sheet-Annual 2026:A2:B2",
            "markdown_range": {"start": start, "length": length, "end": start + length}
        }).to_string();
        let edits = plan(&draft, &graph, map.as_bytes(), &hash).unwrap();
        let source = format!(
            r#"<worksheet xmlns="{}"><sheetData><row r="2">
<c r="A2"><v>3</v></c><c r="B2" s="7"><f>A2*2</f><v>6</v></c>
<c r="C2"><f>B2+1</f><v>7</v></c></row></sheetData></worksheet>"#,
            SS[0]
        );
        assert_eq!(
            patch_sheet(&source, &edits[0].edits, None).unwrap(),
            source.replace("<f>A2*2</f><v>6</v>", "<f>($A$2+1)*3</f>")
        );
        assert!(plan(
            &draft.replace("($A$2+1)*3", "WEBSERVICE(A2)"),
            &graph,
            map.as_bytes(),
            &hash
        )
        .is_err());
        assert!(plan(
            &draft.replace("| 3 |", "| 4 |"),
            &graph,
            map.as_bytes(),
            &hash
        )
        .is_err());
        assert!(patch_sheet(
            &source.replace("<f>A2*2", "<f t=\"shared\" si=\"0\">A2*2"),
            &edits[0].edits,
            None,
        )
        .is_err());
        assert!(patch_sheet(&source.replace("<v>6", "<v>0"), &edits[0].edits, None).is_err());
        let hidden = source.replace(
            "<sheetData>",
            "<sheetFormatPr zeroHeight=\"1\"/><sheetData>",
        );
        assert!(patch_sheet(&hidden, &edits[0].edits, None).is_err());
        let visible = hidden.replace("<row r=\"2\"", "<row r=\"2\" hidden=\"0\"");
        assert!(patch_sheet(&visible, &edits[0].edits, None).is_ok());
        let hidden_column = source.replace(
            "<sheetData>",
            "<cols><col min=\"2\" max=\"2\" hidden=\"true\"/></cols><sheetData>",
        );
        assert!(patch_sheet(&hidden_column, &edits[0].edits, None).is_err());
    }

    #[test]
    fn rejects_changes_to_cached_array_formula_results_and_covered_merge_cells() {
        let xml = format!(
            r#"<worksheet xmlns="{}"><sheetData><row r="1"><c r="A1"><f t="array" ref="A1:B1">A2:A3</f><v>12</v></c><c r="B1"><v>9</v></c></row></sheetData><mergeCells><mergeCell ref="A2:B2"/></mergeCells></worksheet>"#,
            SS[0]
        );
        let document = parse_xml(&xml).unwrap();
        let root = document.root_element();
        let data = root
            .children()
            .find(|&child| ss(child, "sheetData"))
            .unwrap();
        assert!(check_range_owners(root, data, ["B1"].into_iter())
            .unwrap_err()
            .to_string()
            .contains("ranged Excel formula"));
        assert!(check_range_owners(root, data, ["B2"].into_iter())
            .unwrap_err()
            .to_string()
            .contains("covered cell"));
        assert!(check_range_owners(root, data, ["A2"].into_iter()).is_ok());
    }
}
