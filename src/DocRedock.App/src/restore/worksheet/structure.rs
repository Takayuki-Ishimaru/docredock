//! Bounded row and column shifts for source-verified SpreadsheetML worksheets.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    io::{Read, Seek},
    ops::Range,
};

use roxmltree::Node;
use serde_json::Value;

use super::{
    address_parts, column_number, expression, formula::CALC_CHAIN, parse_coord, parse_xml,
    read_xml, shared, ss, xml_flag, Error, WORKBOOK,
};
use crate::{cancellation, office::cell_address};
use expression::{Reference, ReferenceKind, Selector};

mod indirect;
mod names;
mod ranges;
mod tables;
pub(super) use indirect::mentions_indirect;
pub(super) use tables::guard_table_values;

const ROWS: usize = 1_048_576;
const COLUMNS: usize = 16_384;
const MAX_STEP: usize = 1_024;
const BOOK_SCAN_BUDGET: usize = 32 * 1024 * 1024;
const SHARED_STRINGS: &str = "xl/sharedStrings.xml";
const PACKAGE_REL: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const OFFICE_REL: [&str; 2] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships/",
    "http://purl.oclc.org/ooxml/officeDocument/relationships/",
];

pub(super) const MAX_OPERATIONS: usize = 32;
type FormulaDependencies = BTreeMap<String, BTreeSet<(usize, usize)>>;

#[derive(Clone, Copy, PartialEq)]
enum Axis {
    Row,
    Column,
}

#[derive(Clone, Copy)]
pub(super) struct Operation {
    axis: Axis,
    insert: bool,
    at: usize,
    count: usize,
}

impl Operation {
    pub(super) fn parse(fields: &str) -> Result<Self, Error> {
        let mut fields = fields.split_ascii_whitespace();
        let (axis, insert) = match fields
            .next()
            .and_then(|field| field.strip_prefix("operation="))
        {
            Some("insert-row") => (Axis::Row, true),
            Some("delete-row") => (Axis::Row, false),
            Some("insert-column") => (Axis::Column, true),
            Some("delete-column") => (Axis::Column, false),
            _ => return Err(unsupported()),
        };
        let at = fields
            .next()
            .and_then(|field| field.strip_prefix("at="))
            .ok_or_else(unsupported)?;
        let at = match axis {
            Axis::Row => unsigned(at, ROWS),
            Axis::Column => column_number(at),
        }
        .ok_or_else(unsupported)?;
        let count = match fields.next() {
            None => 1,
            Some(field) => field
                .strip_prefix("count=")
                .and_then(|value| unsigned(value, MAX_STEP))
                .ok_or_else(unsupported)?,
        };
        if fields.next().is_some() {
            return Err(unsupported());
        }
        Ok(Self {
            axis,
            insert,
            at,
            count,
        })
    }

    pub(super) fn kind(self) -> &'static str {
        match (self.axis, self.insert) {
            (Axis::Row, true) => "insert_row",
            (Axis::Row, false) => "delete_row",
            (Axis::Column, true) => "insert_column",
            (Axis::Column, false) => "delete_column",
        }
    }

    pub(super) fn describe(self) -> String {
        let at = match self.axis {
            Axis::Row => self.at.to_string(),
            Axis::Column => cell_address(0, self.at - 1)
                .trim_end_matches('1')
                .to_owned(),
        };
        format!("at={at} count={}", self.count)
    }

    pub(super) fn constrain(self, rows: &mut usize, columns: &mut usize) -> Result<(), Error> {
        let (last, limit) = match self.axis {
            Axis::Row => (rows, ROWS),
            Axis::Column => (columns, COLUMNS),
        };
        // Insert before an existing projected position. Excel's implicit grid
        // beyond its used range has no distinct row or column to shift.
        if self.at > *last || (!self.insert && self.at + self.count - 1 > *last) {
            return Err(unsupported());
        }
        *last = if self.insert {
            last.checked_add(self.count)
                .filter(|&size| size <= limit)
                .ok_or_else(unsupported)?
        } else {
            *last - self.count
        };
        Ok(())
    }

    fn interval(self, low: usize, high: usize) -> Option<(usize, usize)> {
        if self.insert {
            return Some((
                if low >= self.at {
                    low + self.count
                } else {
                    low
                },
                if high >= self.at {
                    high + self.count
                } else {
                    high
                },
            ));
        }
        let last = self.at + self.count - 1;
        if high < self.at {
            Some((low, high))
        } else if low > last {
            Some((low - self.count, high - self.count))
        } else if low >= self.at && high <= last {
            None
        } else {
            let start = if low < self.at { low } else { self.at };
            let end = if high > last {
                high - self.count
            } else {
                self.at - 1
            };
            Some((start, end))
        }
    }
}

fn transformed(
    mut low: usize,
    mut high: usize,
    axis: Axis,
    operations: &[Operation],
) -> Result<Option<(usize, usize)>, Error> {
    let limit = if axis == Axis::Row { ROWS } else { COLUMNS };
    for operation in operations.iter().filter(|operation| operation.axis == axis) {
        let Some(interval) = operation.interval(low, high) else {
            return Ok(None);
        };
        (low, high) = interval;
        if high > limit {
            return Err(unsupported());
        }
    }
    Ok(Some((low, high)))
}

fn unsigned(value: &str, max: usize) -> Option<usize> {
    if value.starts_with('0') || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value
        .parse()
        .ok()
        .filter(|&value| (1..=max).contains(&value))
}

pub(super) fn unsupported() -> Error {
    Error::Unsupported(
        "XLSX row and column restore requires a verified worksheet grid and coordinate-safe workbook parts.",
    )
}

pub(crate) struct VerifiedBook {
    names: names::DefinedNames,
    tables: tables::Tables,
    indirect_inputs: indirect::Inputs,
}

impl VerifiedBook {
    pub(super) fn is_table_header(&self, sheet: &str, address: &str) -> Result<bool, Error> {
        self.tables.is_header(sheet, address)
    }

    pub(crate) fn is_calculated_cell(&self, sheet: &str, address: &str) -> Result<bool, Error> {
        let (row, column) = parse_coord(address)?;
        Ok(self
            .tables
            .is_calculated(&sheet.to_uppercase(), row, column))
    }

    pub(crate) fn is_indirect_input(&self, sheet: &str, address: &str) -> bool {
        !self.indirect_inputs.is_empty()
            && self
                .indirect_inputs
                .get(&sheet.to_uppercase())
                .is_some_and(|addresses| addresses.contains(address))
    }

    pub(crate) fn has_indirect_inputs(&self) -> bool {
        !self.indirect_inputs.is_empty()
    }

    pub(super) fn verify_formula_edit(
        &mut self,
        sheet: &str,
        address: &str,
        expression_text: &str,
        available: impl Fn(&str) -> bool,
    ) -> Result<(), Error> {
        let (row, column) = parse_coord(address)?;
        let current = sheet.to_uppercase();
        let table = self.tables.context(&current, row, column);
        let mut columns = FormulaDependencies::new();
        expression::references(
            expression_text,
            table,
            available,
            |scope, name, selector| {
                scope.is_none()
                    && table.is_some_and(|table| name.to_uppercase() == table)
                    && note_table_references(&self.tables, name, selector, &mut columns)
            },
        )
        .ok_or_else(unsupported)?;
        self.tables.include_formula_columns(columns);
        Ok(())
    }
}

pub(crate) fn verify_book<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    sheets: &Value,
) -> Result<VerifiedBook, Error> {
    let source = read_xml(archive, WORKBOOK)?;
    let book = parse_xml(&source)?;
    let root = book.root_element();
    if !ss(root, "workbook")
        || root.children().filter(Node::is_element).any(|node| {
            !same_ns(
                root,
                node,
                &[
                    "fileVersion",
                    "workbookPr",
                    "bookViews",
                    "sheets",
                    "definedNames",
                    "calcPr",
                ],
            ) && !(same_ns(root, node, &["workbookProtection"])
                && node.attributes().len() == 0
                && !node.children().any(|child| child.is_element()))
        })
    {
        return Err(unsupported());
    }
    let sheet_list = optional_child(root, "sheets")?.ok_or_else(unsupported)?;
    if sheet_list.children().filter(Node::is_element).any(|node| {
        !ss(node, "sheet")
            || !matches!(
                node.attribute("state"),
                None | Some("visible" | "hidden" | "veryHidden")
            )
    }) {
        return Err(unsupported());
    }
    let sheets = sheets
        .as_array()
        .filter(|sheets| !sheets.is_empty())
        .ok_or_else(unsupported)?;
    if sheet_list.children().filter(Node::is_element).count() != sheets.len() {
        return Err(unsupported());
    }
    let mut names = BTreeSet::new();
    let mut ordered_names = Vec::with_capacity(sheets.len());
    let mut parts = BTreeSet::new();
    for sheet in sheets {
        let name = sheet["name"].as_str().ok_or_else(unsupported)?;
        let part = sheet["part"].as_str().ok_or_else(unsupported)?;
        if !names.insert(name.to_uppercase())
            || !parts.insert(part)
            || !part.starts_with("xl/worksheets/")
            || !part.ends_with(".xml")
        {
            return Err(unsupported());
        }
        ordered_names.push(name.to_uppercase());
    }
    let mut definitions = names::DefinedNames::read(root, &source, &ordered_names)?;
    verify_relationships(archive, "_rels/.rels", &parts)?;
    verify_relationships(archive, "xl/_rels/workbook.xml.rels", &parts)?;
    if archive.index_for_name(CALC_CHAIN).is_some()
        && super::formula::verify_workbook(archive, &source, &[], &mut BTreeMap::new(), None)?
            .is_none()
    {
        return Err(unsupported());
    }
    let mut remaining = BOOK_SCAN_BUDGET;
    let mut tables = tables::Tables::default();
    let mut worksheet_sources = Vec::with_capacity(sheets.len());
    for (sheet, current) in sheets.iter().zip(&ordered_names) {
        cancellation::checkpoint()?;
        let part = sheet["part"].as_str().ok_or_else(unsupported)?;
        let xml = read_xml(archive, part)?;
        remaining = remaining.checked_sub(xml.len()).ok_or_else(unsupported)?;
        let document = parse_xml(&xml)?;
        let worksheet = document.root_element();
        let data = super::only_sheet_data(worksheet)?;
        inspect_sheet(worksheet, data, false)?;
        tables.read_sheet(archive, part, current, worksheet, data, &mut remaining)?;
        worksheet_sources.push((current, sheet, xml));
    }
    tables.finish_reading();
    let mut formula_columns = FormulaDependencies::new();
    definitions.verify_expressions(&names, &tables, &mut formula_columns)?;
    let mut has_indirect_inputs = false;
    for (current, _, xml) in &worksheet_sources {
        cancellation::checkpoint()?;
        let document = parse_xml(xml)?;
        let data = super::only_sheet_data(document.root_element())?;
        tables.verify_calculated_cells(
            current,
            data,
            &definitions,
            &names,
            &mut formula_columns,
        )?;
        for formula in data.descendants().filter(|&node| ss(node, "f")) {
            if !formula.parent().is_some_and(|cell| {
                ss(cell, "c")
                    && cell
                        .parent()
                        .is_some_and(|row| ss(row, "row") && row.parent() == Some(data))
            }) {
                return Err(unsupported());
            }
            let text = formula.text().ok_or_else(unsupported)?;
            let (row, column) = parse_coord(
                formula
                    .parent()
                    .and_then(|cell| cell.attribute("r"))
                    .ok_or_else(unsupported)?,
            )?;
            let references = expression::references(
                text,
                tables.context(current, row, column),
                |name| names.contains(&name.to_uppercase()),
                |scope, name, selector| {
                    if selector.is_none() && definitions.exists(current, scope, name) {
                        return true;
                    }
                    scope.is_none()
                        && note_table_references(&tables, name, selector, &mut formula_columns)
                },
            )
            .ok_or_else(unsupported)?;
            has_indirect_inputs |= references
                .iter()
                .any(|reference| reference.reads_reference_text);
        }
    }
    let indirect_inputs = if has_indirect_inputs {
        indirect::validate(
            archive,
            worksheet_sources
                .iter()
                .map(|(_, info, xml)| (*info, xml.as_str())),
            &indirect::Inputs::new(),
        )?
        .inputs
    } else {
        indirect::Inputs::new()
    };
    tables.include_formula_columns(formula_columns);
    tables.verify_types(archive)?;
    if archive.file_names().flatten().any(|part| {
        part.get(..3)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("xl/"))
            && !part.ends_with('/')
            && !parts.contains(part.as_ref())
            && !tables.owns_part(part.as_ref())
            && !matches!(
                part.as_ref(),
                "xl/workbook.xml"
                    | "xl/_rels/workbook.xml.rels"
                    | "xl/styles.xml"
                    | "xl/sharedStrings.xml"
                    | CALC_CHAIN
            )
            && !(part.starts_with("xl/theme/")
                && part.ends_with(".xml")
                && part.matches('/').count() == 2)
    }) {
        return Err(unsupported());
    }
    Ok(VerifiedBook {
        names: definitions,
        tables,
        indirect_inputs,
    })
}

pub(super) fn verify_indirect_result<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    sheets: &Value,
    updated: &mut BTreeMap<String, String>,
    changed: &indirect::Inputs,
) -> Result<(), Error> {
    let sheets = sheets.as_array().ok_or_else(unsupported)?;
    let mut sources = Vec::with_capacity(sheets.len());
    let mut remaining = BOOK_SCAN_BUDGET;
    for sheet in sheets {
        cancellation::checkpoint()?;
        let part = sheet["part"].as_str().ok_or_else(unsupported)?;
        let xml = match updated.get(part) {
            Some(xml) => Cow::Borrowed(xml.as_str()),
            None => Cow::Owned(read_xml(archive, part)?),
        };
        remaining = remaining.checked_sub(xml.len()).ok_or_else(unsupported)?;
        sources.push((sheet, xml));
    }
    let report = indirect::validate(
        archive,
        sources.iter().map(|(sheet, xml)| (*sheet, xml.as_ref())),
        changed,
    )?;
    let mut patches = Vec::new();
    for (sheet, xml) in sources {
        let part = sheet["part"].as_str().ok_or_else(unsupported)?;
        if let Some(spans) = report.cached.get(part) {
            let removals = spans
                .iter()
                .cloned()
                .map(|span| (span, String::new()))
                .collect();
            patches.push((part.to_owned(), apply_replacements(&xml, removals)?));
        }
    }
    updated.extend(patches);
    Ok(())
}

fn verify_relationships<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    part: &str,
    sheets: &BTreeSet<&str>,
) -> Result<(), Error> {
    let xml = read_xml(archive, part)?;
    let document = parse_xml(&xml)?;
    let root = document.root_element();
    if !root.has_tag_name((PACKAGE_REL, "Relationships")) {
        return Err(unsupported());
    }
    let mut ids = BTreeSet::new();
    let mut workbook = 0;
    let mut sheet_parts = BTreeSet::new();
    for node in root.children().filter(Node::is_element) {
        let id = node.attribute("Id").ok_or_else(unsupported)?;
        let kind = node.attribute("Type").ok_or_else(unsupported)?;
        let target = node.attribute("Target").ok_or_else(unsupported)?;
        if !node.has_tag_name((PACKAGE_REL, "Relationship"))
            || !ids.insert(id)
            || !matches!(node.attribute("TargetMode"), None | Some("Internal"))
        {
            return Err(unsupported());
        }
        let absolute = target.strip_prefix('/');
        let path = absolute.unwrap_or(target);
        if part == "_rels/.rels" {
            if OFFICE_REL
                .iter()
                .any(|prefix| kind.strip_prefix(prefix) == Some("officeDocument"))
                && path == WORKBOOK
            {
                workbook += 1;
            } else if !matches!(
                kind.rsplit('/').next(),
                Some("core-properties" | "extended-properties" | "custom-properties" | "thumbnail")
            ) || !path.starts_with("docProps/")
            {
                return Err(unsupported());
            }
        } else {
            let normalized = absolute.map_or_else(|| format!("xl/{target}"), str::to_owned);
            let kind = OFFICE_REL
                .iter()
                .find_map(|prefix| kind.strip_prefix(prefix));
            let valid = match kind {
                Some("worksheet") => {
                    sheets.contains(normalized.as_str()) && sheet_parts.insert(normalized)
                }
                Some("styles") => normalized == "xl/styles.xml",
                Some("sharedStrings") => normalized == "xl/sharedStrings.xml",
                Some("calcChain") => {
                    normalized == CALC_CHAIN && archive.index_for_name(CALC_CHAIN).is_some()
                }
                Some("theme") => {
                    normalized.starts_with("xl/theme/")
                        && normalized.ends_with(".xml")
                        && normalized.matches('/').count() == 2
                }
                _ => false,
            };
            if !valid {
                return Err(unsupported());
            }
        }
    }
    if (part == "_rels/.rels" && workbook != 1)
        || (part != "_rels/.rels" && sheet_parts.len() != sheets.len())
    {
        return Err(unsupported());
    }
    Ok(())
}

fn same_ns(parent: Node<'_, '_>, node: Node<'_, '_>, allowed: &[&str]) -> bool {
    node.tag_name().namespace() == parent.tag_name().namespace()
        && allowed.contains(&node.tag_name().name())
}

pub(crate) fn inspect_sheet(
    root: Node<'_, '_>,
    data: Node<'_, '_>,
    target: bool,
) -> Result<(), Error> {
    if !ss(root, "worksheet")
        || root.children().filter(Node::is_element).any(|node| {
            !same_ns(
                root,
                node,
                &[
                    "sheetPr",
                    "dimension",
                    "sheetViews",
                    "sheetFormatPr",
                    "cols",
                    "sheetData",
                    "mergeCells",
                    "tableParts",
                    "printOptions",
                    "pageMargins",
                    "pageSetup",
                    "headerFooter",
                    "ignoredErrors",
                ],
            )
        })
        || root
            .descendants()
            .any(|node| matches!(node.tag_name().name(), "AlternateContent" | "extLst"))
        || (target
            && root
                .children()
                .filter(|&node| ss(node, "sheetFormatPr"))
                .any(|node| {
                    !matches!(
                        xml_flag(node.attribute("zeroHeight")),
                        Ok(None | Some(false))
                    )
                }))
    {
        return Err(unsupported());
    }
    let mut previous = 0;
    for row in data.children().filter(Node::is_element) {
        cancellation::checkpoint()?;
        let index = row
            .attribute("r")
            .and_then(|value| unsigned(value, ROWS))
            .ok_or_else(unsupported)?;
        if !ss(row, "row")
            || index <= previous
            || (target && xml_flag(row.attribute("hidden"))?.unwrap_or(false))
        {
            return Err(unsupported());
        }
        previous = index;
        let mut previous_column = 0;
        for cell in row.children().filter(Node::is_element) {
            let (cell_row, column) = parse_coord(cell.attribute("r").ok_or_else(unsupported)?)?;
            if !ss(cell, "c")
                || cell_row != index
                || column <= previous_column
                || cell.attributes().any(|attr| {
                    attr.namespace().is_some() || !matches!(attr.name(), "r" | "s" | "t")
                })
                || cell
                    .children()
                    .filter(Node::is_element)
                    .any(|child| !same_ns(cell, child, &["v", "is", "f"]))
            {
                return Err(unsupported());
            }
            formula_element(cell)?;
            previous_column = column;
        }
    }
    for cols in root.children().filter(|&node| ss(node, "cols")) {
        let mut previous = 0;
        for col in cols.children().filter(Node::is_element) {
            let low = col
                .attribute("min")
                .and_then(|value| unsigned(value, COLUMNS))
                .ok_or_else(unsupported)?;
            let high = col
                .attribute("max")
                .and_then(|value| unsigned(value, COLUMNS))
                .ok_or_else(unsupported)?;
            if !ss(col, "col")
                || low <= previous
                || low > high
                || (target && xml_flag(col.attribute("hidden"))?.unwrap_or(false))
            {
                return Err(unsupported());
            }
            previous = high;
        }
    }
    ranges::merged_areas(root, data)?;
    ranges::calculated_error_areas(root)?;
    if target {
        if let Some(reference) = sync_reference(root)? {
            parse_coord(reference.value())?;
        }
        if let Some(dimension) = optional_child(root, "dimension")? {
            range(dimension.attribute("ref").ok_or_else(unsupported)?, &[])?;
        }
        if let Some(views) = optional_child(root, "sheetViews")? {
            patch_views(views, &[], &mut Vec::new())?;
        }
    }
    Ok(())
}

pub(super) fn retains(address: &str, operations: &[Operation]) -> Result<bool, Error> {
    let (row, column) = parse_coord(address)?;
    Ok(transformed(row, row, Axis::Row, operations)?.is_some()
        && transformed(column, column, Axis::Column, operations)?.is_some())
}

pub(super) fn patch_book<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    sheets: &Value,
    verified: &VerifiedBook,
    operations: &BTreeMap<String, &[Operation]>,
    updated: &mut BTreeMap<String, String>,
) -> Result<bool, Error> {
    let mut has_formulas = verified.names.has_expressions();
    let mut removed_text = false;
    for sheet in sheets.as_array().ok_or_else(unsupported)? {
        cancellation::checkpoint()?;
        let part = sheet["part"].as_str().ok_or_else(unsupported)?;
        let name = sheet["name"]
            .as_str()
            .ok_or_else(unsupported)?
            .to_uppercase();
        let previous = updated.remove(part);
        let xml = match previous.as_deref() {
            Some(xml) => Cow::Borrowed(xml),
            None => Cow::Owned(read_xml(archive, part)?),
        };
        let mut patch = apply(&xml, &name, verified, operations)?;
        let generated = verified
            .tables
            .patch(&name, verified, operations, updated)?;
        if !generated.is_empty() {
            patch.xml = tables::add_generated(&patch.xml, generated)?;
        }
        has_formulas |= patch.has_formulas;
        removed_text |= patch.removed_text;
        if previous.is_some() || xml.as_ref() != patch.xml {
            updated.insert(part.to_owned(), patch.xml);
        }
    }
    let workbook = read_xml(archive, WORKBOOK)?;
    let patched = verified.names.patch(&workbook, operations)?;
    if patched != workbook {
        updated.insert(WORKBOOK.to_owned(), patched);
    }
    if removed_text {
        clear_shared_string_counts(archive, updated)?;
    }
    Ok(has_formulas)
}

pub(super) fn clear_shared_string_counts<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    updated: &mut BTreeMap<String, String>,
) -> Result<(), Error> {
    if updated.contains_key(SHARED_STRINGS) || archive.index_for_name(SHARED_STRINGS).is_none() {
        return Ok(());
    }
    let xml = read_xml(archive, SHARED_STRINGS)?;
    let document = parse_xml(&xml)?;
    let root = document.root_element();
    if !ss(root, "sst") {
        return Err(unsupported());
    }
    // Count attributes are optional as a pair. Clear stale aggregates
    // while retaining every string item and its original index.
    let counts = ["count", "uniqueCount"]
        .into_iter()
        .filter_map(|name| {
            root.attribute_node(name)
                .map(|attribute| (attribute.range(), String::new()))
        })
        .collect::<Vec<_>>();
    if !counts.is_empty() {
        updated.insert(SHARED_STRINGS.to_owned(), apply_replacements(&xml, counts)?);
    }
    Ok(())
}

struct SheetPatch {
    xml: String,
    has_formulas: bool,
    removed_text: bool,
}

fn apply(
    xml: &str,
    name: &str,
    verified: &VerifiedBook,
    book_operations: &BTreeMap<String, &[Operation]>,
) -> Result<SheetPatch, Error> {
    let operations = book_operations.get(name).copied().unwrap_or(&[]);
    let document = parse_xml(xml)?;
    let root = document.root_element();
    let data = super::only_sheet_data(root)?;
    inspect_sheet(root, data, !operations.is_empty())?;
    let mut replacements = Vec::new();
    let mut has_formulas = false;
    let mut removed_text = false;
    let columns_changed = operations
        .iter()
        .any(|operation| operation.axis == Axis::Column);
    for row in data.children().filter(Node::is_element) {
        cancellation::checkpoint()?;
        let number = row.attribute_node("r").ok_or_else(unsupported)?;
        let old = unsigned(number.value(), ROWS).ok_or_else(unsupported)?;
        let Some((new, _)) = transformed(old, old, Axis::Row, operations)? else {
            removed_text |= row.children().any(text_cell);
            replacements.push((row.range(), String::new()));
            continue;
        };
        if new != old {
            replacements.push((number.range_value(), new.to_string()));
        }
        if columns_changed {
            if let Some(spans) = row.attribute_node("spans") {
                replacements.push((spans.range(), String::new()));
            }
        }
        for cell in row.children().filter(Node::is_element) {
            let address = cell.attribute_node("r").ok_or_else(unsupported)?;
            let (_, old_column) = parse_coord(address.value())?;
            let Some((column, _)) = transformed(old_column, old_column, Axis::Column, operations)?
            else {
                removed_text |= text_cell(cell);
                replacements.push((cell.range(), String::new()));
                continue;
            };
            if new != old || column != old_column {
                replacements.push((address.range_value(), cell_address(new - 1, column - 1)));
            }
            if let Some(formula) = formula_element(cell)? {
                has_formulas = true;
                let expression = formula.first_child().ok_or_else(unsupported)?;
                let text = expression.text().ok_or_else(unsupported)?;
                let updated = shift_formula(
                    text,
                    name,
                    verified.tables.context(name, old, old_column),
                    verified,
                    book_operations,
                )?;
                if updated != text {
                    replacements.push((
                        expression.range(),
                        shared::escape_xml(&updated).into_owned(),
                    ));
                }
                if let Some(cache) = optional_child(cell, "v")? {
                    // A cell can depend on a rewritten value indirectly even
                    // when its own formula stays byte-identical.
                    replacements.push((cache.range(), String::new()));
                    removed_text |= text_cell(cell);
                }
            }
        }
    }
    if !operations.is_empty() {
        ranges::patch_merges(root, data, operations, &mut replacements)?;
        ranges::patch_calculated_errors(root, operations, &mut replacements)?;
        if let Some(reference) = sync_reference(root)? {
            let updated = view_cell(reference.value(), operations)?;
            replace_if_changed(&mut replacements, reference, updated);
        }
        if let Some(dimension) = optional_child(root, "dimension")? {
            let reference = dimension.attribute_node("ref").ok_or_else(unsupported)?;
            let updated = range(reference.value(), operations)?.unwrap_or_else(|| "A1".to_owned());
            replace_if_changed(&mut replacements, reference, updated);
        }
        if let Some(views) = optional_child(root, "sheetViews")? {
            patch_views(views, operations, &mut replacements)?;
        }
    }
    for cols in root
        .children()
        .filter(|&node| columns_changed && ss(node, "cols"))
    {
        let mut remaining = 0;
        let mut changes = Vec::new();
        for col in cols.children().filter(Node::is_element) {
            let min = col.attribute_node("min").ok_or_else(unsupported)?;
            let max = col.attribute_node("max").ok_or_else(unsupported)?;
            let low = unsigned(min.value(), COLUMNS).ok_or_else(unsupported)?;
            let high = unsigned(max.value(), COLUMNS).ok_or_else(unsupported)?;
            if let Some((low, high)) = transformed(low, high, Axis::Column, operations)? {
                remaining += 1;
                replace_if_changed(&mut changes, min, low.to_string());
                replace_if_changed(&mut changes, max, high.to_string());
            } else {
                changes.push((col.range(), String::new()));
            }
        }
        if remaining != 0 {
            replacements.extend(changes);
        } else {
            replacements.push((cols.range(), String::new()));
        }
    }
    Ok(SheetPatch {
        xml: apply_replacements(xml, replacements)?,
        has_formulas,
        removed_text,
    })
}

fn text_cell(node: Node<'_, '_>) -> bool {
    ss(node, "c") && matches!(node.attribute("t"), Some("s" | "inlineStr" | "str"))
}

fn formula_element<'a, 'i>(cell: Node<'a, 'i>) -> Result<Option<Node<'a, 'i>>, Error> {
    let Some(formula) = optional_child(cell, "f")? else {
        return Ok(None);
    };
    if formula
        .attributes()
        .any(|attr| attr.namespace().is_some() || attr.name() != "t" || attr.value() != "normal")
        || !matches!(cell.attribute("t"), None | Some("n" | "str" | "e" | "b"))
        || !formula.first_child().is_some_and(|child| child.is_text())
        || formula.children().count() != 1
        || optional_child(cell, "is")?.is_some()
    {
        return Err(unsupported());
    }
    optional_child(cell, "v")?;
    Ok(Some(formula))
}

fn shift_formula(
    text: &str,
    default_sheet: &str,
    table: Option<&str>,
    verified: &VerifiedBook,
    book_operations: &BTreeMap<String, &[Operation]>,
) -> Result<String, Error> {
    let references = formula_references(text, default_sheet, table, verified)?;
    shift_references(
        text,
        &references,
        Some(default_sheet),
        book_operations,
        None,
    )
}

fn formula_references(
    text: &str,
    default_sheet: &str,
    table: Option<&str>,
    verified: &VerifiedBook,
) -> Result<Vec<Reference>, Error> {
    expression::references(
        text,
        table,
        |_| true,
        |scope, name, selector| {
            (selector.is_none() && verified.names.exists(default_sheet, scope, name))
                || (scope.is_none() && verified.tables.referenced_columns(name, selector).is_some())
        },
    )
    .ok_or_else(unsupported)
}

fn note_table_references(
    tables: &tables::Tables,
    name: &str,
    selector: Option<Selector<'_>>,
    formula_columns: &mut FormulaDependencies,
) -> bool {
    let Some(columns) = tables.referenced_columns(name, selector) else {
        return false;
    };
    if !columns.is_empty() {
        formula_columns
            .entry(name.to_uppercase())
            .or_default()
            .insert((columns.start, columns.end));
    }
    true
}

fn shift_references(
    text: &str,
    references: &[Reference],
    default_sheet: Option<&str>,
    book_operations: &BTreeMap<String, &[Operation]>,
    table_rows: Option<(usize, usize)>,
) -> Result<String, Error> {
    let mut changes = Vec::new();
    for reference in references {
        let name = reference.name.as_ref().map(|name| name.to_uppercase());
        let sheet = name.as_deref().or(default_sheet).ok_or_else(unsupported)?;
        let operations = book_operations.get(sheet).copied().unwrap_or(&[]);
        if operations.is_empty() && table_rows.is_none() {
            continue;
        }
        let first = &text[reference.first.clone()];
        let last = reference
            .last
            .as_ref()
            .map_or(first, |span| &text[span.clone()]);
        if reference.kind != ReferenceKind::Cells {
            if table_rows.is_some()
                && reference.kind == ReferenceKind::Rows
                && (!first.starts_with('$') || !last.starts_with('$'))
            {
                return Err(unsupported());
            }
            let axis = if reference.kind == ReferenceKind::Rows {
                Axis::Row
            } else {
                Axis::Column
            };
            let position = |value: &str| {
                let value = value.strip_prefix('$').unwrap_or(value);
                match axis {
                    Axis::Row => unsigned(value, ROWS),
                    Axis::Column => column_number(&value.to_ascii_uppercase()),
                }
                .ok_or_else(unsupported)
            };
            let start = position(first)?;
            let end = position(last)?;
            let Some((low, high)) = transformed(start.min(end), start.max(end), axis, operations)?
            else {
                changes.push((reference.whole.clone(), "#REF!".to_owned()));
                continue;
            };
            let (new_start, new_end) = if start <= end {
                (low, high)
            } else {
                (high, low)
            };
            let label = |original: &str, position: usize| {
                let coordinate = match axis {
                    Axis::Row => position.to_string(),
                    Axis::Column => cell_address(0, position - 1)
                        .trim_end_matches('1')
                        .to_owned(),
                };
                if original.starts_with('$') {
                    format!("{}{}", '$', coordinate)
                } else {
                    coordinate
                }
            };
            if new_start != start {
                changes.push((reference.first.clone(), label(first, new_start)));
            }
            if new_end != end {
                let last_span = reference.last.as_ref().ok_or_else(unsupported)?;
                changes.push((last_span.clone(), label(last, new_end)));
            }
            continue;
        }
        let (row1, col1) = formula_coordinate(first)?;
        let (row2, col2) = formula_coordinate(last)?;
        let rows = if let Some((old_row, new_row)) =
            table_rows.filter(|_| relative_formula_row(first) || relative_formula_row(last))
        {
            if default_sheet != Some(sheet)
                || !relative_formula_row(first)
                || !relative_formula_row(last)
                || row1 != old_row
                || row2 != old_row
            {
                return Err(Error::Unsupported(
                    "An Excel calculated column has a relative reference outside its current row.",
                ));
            }
            Some((new_row, new_row))
        } else {
            transformed(row1.min(row2), row1.max(row2), Axis::Row, operations)?
        };
        let cols = transformed(col1.min(col2), col1.max(col2), Axis::Column, operations)?;
        let (Some((top, bottom)), Some((left, right))) = (rows, cols) else {
            changes.push((reference.whole.clone(), "#REF!".to_owned()));
            continue;
        };
        let (new1, new2) = if row1 <= row2 {
            (top, bottom)
        } else {
            (bottom, top)
        };
        let (newc1, newc2) = if col1 <= col2 {
            (left, right)
        } else {
            (right, left)
        };
        if (new1, newc1) != (row1, col1) {
            changes.push((
                reference.first.clone(),
                formula_address(first, new1, newc1)?,
            ));
        }
        if let Some(last_span) = &reference.last {
            if (new2, newc2) != (row2, col2) {
                changes.push((last_span.clone(), formula_address(last, new2, newc2)?));
            }
        }
    }
    apply_replacements(text, changes)
}

fn formula_coordinate(address: &str) -> Result<(usize, usize), Error> {
    parse_coord(&address.replace('$', "").to_ascii_uppercase())
}

fn relative_formula_row(address: &str) -> bool {
    !address.trim_start_matches('$').contains('$')
}

fn formula_address(address: &str, row: usize, col: usize) -> Result<String, Error> {
    let next = cell_address(row - 1, col - 1);
    let (letters, _) = address_parts(&next).ok_or_else(unsupported)?;
    let mut result = String::new();
    let unprefixed = if let Some(rest) = address.strip_prefix('$') {
        result.push('$');
        rest
    } else {
        address
    };
    result.push_str(letters);
    if unprefixed.contains('$') {
        result.push('$');
    }
    result.push_str(&next[letters.len()..]);
    Ok(result)
}

fn optional_child<'a, 'i>(root: Node<'a, 'i>, name: &str) -> Result<Option<Node<'a, 'i>>, Error> {
    let mut nodes = root.children().filter(|&node| ss(node, name));
    let result = nodes.next();
    if nodes.next().is_some() {
        return Err(unsupported());
    }
    Ok(result)
}

fn sync_reference<'a, 'i>(
    root: Node<'a, 'i>,
) -> Result<Option<roxmltree::Attribute<'a, 'i>>, Error> {
    let Some(properties) = optional_child(root, "sheetPr")? else {
        return Ok(None);
    };
    let horizontal = xml_flag(properties.attribute("syncHorizontal"))?.unwrap_or(false);
    let vertical = xml_flag(properties.attribute("syncVertical"))?.unwrap_or(false);
    if horizontal || vertical {
        Ok(Some(
            properties
                .attribute_node("syncRef")
                .ok_or_else(unsupported)?,
        ))
    } else {
        // Excel treats the stored value as a cell anchor only when synchronized.
        Ok(None)
    }
}

fn range(value: &str, operations: &[Operation]) -> Result<Option<String>, Error> {
    Ok(ranges::Rectangle::parse(value)?
        .shift(operations)?
        .map(ranges::Rectangle::format))
}

fn patch_views(
    views: Node<'_, '_>,
    operations: &[Operation],
    replacements: &mut Vec<(Range<usize>, String)>,
) -> Result<(), Error> {
    for view in views.children().filter(Node::is_element) {
        if !ss(view, "sheetView") {
            return Err(unsupported());
        }
        if let Some(cell) = view.attribute_node("topLeftCell") {
            let shifted = view_cell(cell.value(), operations)?;
            replace_if_changed(replacements, cell, shifted);
        }
        if let Some(pane) = optional_child(view, "pane")? {
            patch_frozen_pane(pane, operations, replacements)?;
        }
        for item in view.children().filter(Node::is_element) {
            if ss(item, "pane") {
                continue;
            }
            if !ss(item, "selection") {
                return Err(unsupported());
            }
            if let Some(cell) = item.attribute_node("activeCell") {
                let shifted = view_cell(cell.value(), operations)?;
                replace_if_changed(replacements, cell, shifted);
            }
            if let Some(set) = item.attribute_node("sqref") {
                // One range keeps activeCellId stable on delete.
                if set.value().split_ascii_whitespace().count() != 1 {
                    return Err(unsupported());
                }
                let shifted = range(set.value(), operations)?.unwrap_or(view_cell(
                    set.value().split(':').next().ok_or_else(unsupported)?,
                    operations,
                )?);
                replace_if_changed(replacements, set, shifted);
            }
        }
    }
    Ok(())
}

fn patch_frozen_pane(
    pane: Node<'_, '_>,
    operations: &[Operation],
    replacements: &mut Vec<(Range<usize>, String)>,
) -> Result<(), Error> {
    if pane.attribute("state") != Some("frozen") || pane.children().any(|node| node.is_element()) {
        return Err(unsupported());
    }
    for (name, axis, max) in [
        ("xSplit", Axis::Column, COLUMNS),
        ("ySplit", Axis::Row, ROWS),
    ] {
        let Some(split) = pane.attribute_node(name) else {
            continue;
        };
        let count = split
            .value()
            .parse::<f64>()
            .ok()
            .filter(|&value| value.fract() == 0.0 && (0.0..max as f64).contains(&value))
            .ok_or_else(unsupported)? as usize;
        if count == 0 {
            continue;
        }
        let (_, shifted) = transformed(1, count, axis, operations)?.ok_or_else(unsupported)?;
        if shifted >= max {
            return Err(unsupported());
        }
        if shifted != count {
            replace_if_changed(replacements, split, shifted.to_string());
        }
    }
    if let Some(cell) = pane.attribute_node("topLeftCell") {
        let shifted = view_cell(cell.value(), operations)?;
        replace_if_changed(replacements, cell, shifted);
    }
    Ok(())
}

fn view_cell(value: &str, operations: &[Operation]) -> Result<String, Error> {
    let (mut row, mut col) = parse_coord(value)?;
    for operation in operations {
        let position = if operation.axis == Axis::Row {
            &mut row
        } else {
            &mut col
        };
        *position = operation
            .interval(*position, *position)
            .map_or(operation.at, |interval| interval.0);
    }
    if row > ROWS || col > COLUMNS {
        return Err(unsupported());
    }
    Ok(cell_address(row - 1, col - 1))
}

fn replace_if_changed(
    replacements: &mut Vec<(Range<usize>, String)>,
    attribute: roxmltree::Attribute<'_, '_>,
    updated: String,
) {
    if updated != attribute.value() {
        replacements.push((attribute.range_value(), updated));
    }
}

fn apply_replacements(
    xml: &str,
    mut replacements: Vec<(Range<usize>, String)>,
) -> Result<String, Error> {
    replacements.sort_unstable_by_key(|(range, _)| range.start);
    let mut out = String::with_capacity(xml.len());
    let mut offset = 0;
    for (range, replacement) in replacements {
        if range.start < offset {
            return Err(unsupported());
        }
        out.push_str(&xml[offset..range.start]);
        out.push_str(&replacement);
        offset = range.end;
    }
    out.push_str(&xml[offset..]);
    if out.len() as u64 > super::MAX_METADATA_BYTES {
        return Err(unsupported());
    }
    Ok(out)
}
