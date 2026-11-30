use super::{ranges::Rectangle, *};

const MAX_TABLES: usize = 128;
const MAX_CALCULATED_CELLS: usize = 131_072;
const MAX_GENERATED_CELLS: usize = 32_768;
const MAX_GENERATED_TEXT: usize = 8 * 1024 * 1024;
const CONTENT_TYPES: &str = "[Content_Types].xml";
const CONTENT_NS: &str = "http://schemas.openxmlformats.org/package/2006/content-types";
const TABLE_TYPE: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.table+xml";

#[derive(Default)]
pub(super) struct Tables {
    by_sheet: BTreeMap<String, Vec<Table>>,
    parts: BTreeSet<String>,
    relationship_parts: BTreeSet<String>,
    ids: BTreeSet<u32>,
    columns_by_name: BTreeMap<String, BTreeMap<String, usize>>,
    shared_strings: Option<shared::Table>,
    formula_columns: BTreeMap<String, Vec<(usize, usize)>>,
}

struct Column {
    id: u32,
    name: String,
    span: Range<usize>,
    calculated: Option<Calculation>,
}

struct Calculation {
    span: Range<usize>,
    text: String,
    style: Option<u32>,
}

struct Table {
    path: String,
    name: String,
    xml: String,
    bounds: Rectangle,
    namespace: String,
    reference: Range<usize>,
    filter: Option<Range<usize>>,
    count: Option<Range<usize>>,
    columns: Vec<Column>,
}

#[derive(Clone, Copy)]
enum Slot {
    Original(usize),
    Added(usize),
}

pub(super) struct GeneratedCell {
    row: usize,
    column: usize,
    value: GeneratedValue,
}

enum GeneratedValue {
    Header(String),
    Calculation { text: String, style: Option<u32> },
}

#[derive(Default)]
struct Generated {
    cells: Vec<GeneratedCell>,
    text_bytes: usize,
}

impl Generated {
    fn push(&mut self, cell: GeneratedCell) -> Result<(), Error> {
        self.text_bytes += match &cell.value {
            GeneratedValue::Header(title) => title.len(),
            GeneratedValue::Calculation { text, .. } => text.len(),
        };
        if self.cells.len() == MAX_GENERATED_CELLS || self.text_bytes > MAX_GENERATED_TEXT {
            return Err(Error::Unsupported(
                "An Excel structural edit would generate too many table cells.",
            ));
        }
        self.cells.push(cell);
        Ok(())
    }
}

struct TableRelationships {
    part: String,
    targets: BTreeSet<String>,
}

fn table_relationships<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    part: &str,
    root: Node<'_, '_>,
    tables_only: bool,
    budget: &mut usize,
) -> Result<Option<TableRelationships>, Error> {
    let Some(container) = optional_child(root, "tableParts")? else {
        return Ok(None);
    };
    if container
        .attributes()
        .any(|attribute| attribute.namespace().is_some() || attribute.name() != "count")
    {
        return Err(unsupported());
    }
    let mut referenced = BTreeSet::new();
    for node in container.children().filter(Node::is_element) {
        let ids: Vec<_> = OFFICE_REL
            .iter()
            .filter_map(|namespace| node.attribute((namespace.trim_end_matches('/'), "id")))
            .collect();
        let [id] = ids.as_slice() else {
            return Err(unsupported());
        };
        if !same_ns(container, node, &["tablePart"])
            || node.attributes().len() != 1
            || id.is_empty()
            || node.children().any(|child| child.is_element())
            || !referenced.insert(*id)
            || referenced.len() > MAX_TABLES
        {
            return Err(unsupported());
        }
    }
    if referenced.is_empty()
        || container
            .attribute("count")
            .is_some_and(|count| count.parse::<usize>().ok() != Some(referenced.len()))
    {
        return Err(unsupported());
    }
    let filename = part
        .strip_prefix("xl/worksheets/")
        .filter(|path| !path.contains('/'))
        .ok_or_else(unsupported)?;
    let relation_path = format!("xl/worksheets/_rels/{filename}.rels");
    let relationships = read_xml(archive, &relation_path)?;
    *budget = budget
        .checked_sub(relationships.len())
        .ok_or_else(unsupported)?;
    let document = parse_xml(&relationships)?;
    let rels = document.root_element();
    if !rels.has_tag_name((PACKAGE_REL, "Relationships")) {
        return Err(unsupported());
    }
    let mut targets = BTreeSet::new();
    let mut relation_ids = BTreeSet::new();
    for rel in rels.children().filter(Node::is_element) {
        cancellation::checkpoint()?;
        let id = rel.attribute("Id").ok_or_else(unsupported)?;
        if !rel.has_tag_name((PACKAGE_REL, "Relationship")) || !relation_ids.insert(id) {
            return Err(unsupported());
        }
        if !referenced.remove(id) {
            if tables_only {
                return Err(unsupported());
            }
            continue;
        }
        if !matches!(rel.attribute("TargetMode"), None | Some("Internal"))
            || !OFFICE_REL.iter().any(|prefix| {
                rel.attribute("Type")
                    .and_then(|kind| kind.strip_prefix(prefix))
                    == Some("table")
            })
        {
            return Err(unsupported());
        }
        let target = rel.attribute("Target").ok_or_else(unsupported)?;
        let leaf = target
            .strip_prefix("../tables/")
            .or_else(|| target.strip_prefix("/xl/tables/"))
            .filter(|value| {
                value.ends_with(".xml")
                    && !value.starts_with('.')
                    && !value.is_empty()
                    && value.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
                    })
            })
            .ok_or_else(unsupported)?;
        let path = format!("xl/tables/{leaf}");
        if !targets.insert(path) {
            return Err(unsupported());
        }
    }
    if !referenced.is_empty() {
        return Err(unsupported());
    }
    Ok(Some(TableRelationships {
        part: relation_path,
        targets,
    }))
}

pub(in crate::restore::worksheet) fn guard_table_values<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    part: &str,
    xml: &str,
    addresses: impl Iterator<Item = Result<(usize, usize), Error>>,
) -> Result<(), Error> {
    if !xml.contains("tableParts") {
        return Ok(());
    }
    let document = parse_xml(xml)?;
    let mut budget = BOOK_SCAN_BUDGET;
    let Some(tables) =
        table_relationships(archive, part, document.root_element(), false, &mut budget)?
    else {
        return Ok(());
    };
    let addresses = addresses.collect::<Result<BTreeSet<_>, _>>()?;
    for target in tables.targets {
        let xml = read_xml(archive, &target)?;
        budget = budget.checked_sub(xml.len()).ok_or_else(unsupported)?;
        let document = parse_xml(&xml)?;
        let table = document.root_element();
        if !ss(table, "table") {
            return Err(unsupported());
        }
        let header = match table.attribute("headerRowCount") {
            Some("0") => false,
            None | Some("1") => true,
            _ => return Err(unsupported()),
        };
        let bounds = Rectangle::parse(table.attribute("ref").ok_or_else(unsupported)?)?;
        if header
            && addresses
                .range((bounds.top, bounds.left)..=(bounds.top, bounds.right))
                .next()
                .is_some()
        {
            return Err(Error::Unsupported(
                "An Excel F1 value edit cannot rename a table column.",
            ));
        }
    }
    Ok(())
}

impl Tables {
    pub fn read_sheet<R: Read + Seek>(
        &mut self,
        archive: &mut zip::ZipArchive<R>,
        part: &str,
        name: &str,
        root: Node<'_, '_>,
        data: Node<'_, '_>,
        budget: &mut usize,
    ) -> Result<(), Error> {
        let Some(relationships) = table_relationships(archive, part, root, true, budget)? else {
            return Ok(());
        };
        self.relationship_parts.insert(relationships.part);
        let merges = ranges::merged_areas(root, data)?;
        let mut tables: Vec<Table> = Vec::new();
        for path in relationships.targets {
            if self.parts.len() == MAX_TABLES || !self.parts.insert(path.clone()) {
                return Err(unsupported());
            }
            let xml = read_xml(archive, &path)?;
            *budget = budget.checked_sub(xml.len()).ok_or_else(unsupported)?;
            let table = Table::read(path, xml, &mut self.ids)?;
            if self
                .columns_by_name
                .insert(
                    table.name.clone(),
                    table
                        .columns
                        .iter()
                        .enumerate()
                        .map(|(index, column)| (column.name.to_uppercase(), index))
                        .collect(),
                )
                .is_some()
            {
                return Err(unsupported());
            }
            if tables
                .iter()
                .any(|other| table.bounds.overlaps(other.bounds))
                || merges.as_ref().is_some_and(|(_, areas)| {
                    areas.iter().any(|(_, area)| table.bounds.overlaps(*area))
                })
            {
                return Err(unsupported());
            }
            let header = data
                .children()
                .find(|&row| {
                    ss(row, "row")
                        && row.attribute("r").and_then(|number| unsigned(number, ROWS))
                            == Some(table.bounds.top)
                })
                .ok_or_else(unsupported)?;
            let mut header_cells = header
                .children()
                .filter(|&node| ss(node, "c"))
                .filter_map(|node| {
                    node.attribute("r")
                        .and_then(|address| parse_coord(address).ok())
                        .map(|(_, column)| (column, node))
                })
                .filter(|&(column, _)| (table.bounds.left..=table.bounds.right).contains(&column));
            for column in &table.columns {
                let (_, cell) = header_cells.next().ok_or_else(unsupported)?;
                let value = match cell.attribute("t") {
                    Some("inlineStr") => {
                        let text = super::super::only_element(cell, "is")?;
                        if let Some(text) = optional_child(text, "t")? {
                            Cow::Borrowed(text.text().ok_or_else(unsupported)?)
                        } else {
                            let mut content = String::new();
                            for run in text.children().filter(Node::is_element) {
                                if !ss(run, "r") {
                                    return Err(unsupported());
                                }
                                let value = super::super::only_element(run, "t")?;
                                content.push_str(value.text().ok_or_else(unsupported)?);
                            }
                            Cow::Owned(content)
                        }
                    }
                    Some("s") => {
                        let value = super::super::only_element(cell, "v")?;
                        let index = value
                            .text()
                            .and_then(|value| value.parse::<usize>().ok())
                            .ok_or_else(unsupported)?;
                        if self.shared_strings.is_none() {
                            self.shared_strings = shared::load(archive)?;
                        }
                        let entry = self
                            .shared_strings
                            .as_ref()
                            .and_then(|table| table.entries.get(index))
                            .and_then(Option::as_ref)
                            .ok_or_else(unsupported)?;
                        Cow::Borrowed(entry.text.as_str())
                    }
                    _ => return Err(unsupported()),
                };
                if value.as_ref() != column.name {
                    return Err(unsupported());
                }
            }
            tables.push(table);
        }
        self.by_sheet.insert(name.to_owned(), tables);
        Ok(())
    }

    pub fn owns_part(&self, part: &str) -> bool {
        self.parts.contains(part) || self.relationship_parts.contains(part)
    }

    pub fn is_header(&self, sheet: &str, address: &str) -> Result<bool, Error> {
        let (row, column) = parse_coord(address)?;
        Ok(self
            .by_sheet
            .get(&sheet.to_uppercase())
            .is_some_and(|tables| {
                tables.iter().any(|table| {
                    row == table.bounds.top
                        && (table.bounds.left..=table.bounds.right).contains(&column)
                })
            }))
    }

    pub fn context(&self, sheet: &str, row: usize, column: usize) -> Option<&str> {
        self.by_sheet
            .get(sheet)?
            .iter()
            .find(|table| {
                (table.bounds.top + 1..=table.bounds.bottom).contains(&row)
                    && (table.bounds.left..=table.bounds.right).contains(&column)
            })
            .map(|table| table.name.as_str())
    }

    pub fn is_calculated(&self, sheet: &str, row: usize, column: usize) -> bool {
        self.by_sheet.get(sheet).is_some_and(|tables| {
            tables.iter().any(|table| {
                (table.bounds.top + 1..=table.bounds.bottom).contains(&row)
                    && column.checked_sub(table.bounds.left).is_some_and(|index| {
                        table
                            .columns
                            .get(index)
                            .is_some_and(|column| column.calculated.is_some())
                    })
            })
        })
    }

    pub fn verify_calculated_cells(
        &mut self,
        current: &str,
        data: Node<'_, '_>,
        definitions: &names::DefinedNames,
        sheet_names: &BTreeSet<String>,
        formula_columns: &mut FormulaDependencies,
    ) -> Result<(), Error> {
        let Some(tables) = self.by_sheet.get(current) else {
            return Ok(());
        };
        let mut expected = BTreeMap::new();
        let mut templates = Vec::new();
        let no_operations = BTreeMap::new();
        for (table_index, table) in tables.iter().enumerate() {
            let first_row = table.bounds.top + 1;
            for (index, column) in table.columns.iter().enumerate() {
                let Some(calculation) = &column.calculated else {
                    continue;
                };
                if expected.len() + table.bounds.bottom - table.bounds.top > MAX_CALCULATED_CELLS {
                    return Err(unsupported());
                }
                let references = expression::references(
                    &calculation.text,
                    Some(&table.name),
                    |name| sheet_names.contains(&name.to_uppercase()),
                    |scope, name, selector| {
                        (selector.is_none() && definitions.exists(current, scope, name))
                            || (scope.is_none()
                                && note_table_references(self, name, selector, formula_columns))
                    },
                )
                .ok_or_else(unsupported)?;
                if references
                    .iter()
                    .any(|reference| reference.reads_reference_text)
                {
                    return Err(unsupported());
                }
                shift_references(
                    &calculation.text,
                    &references,
                    Some(current),
                    &no_operations,
                    Some((first_row, first_row)),
                )?;
                let template = templates.len();
                templates.push((first_row, calculation.text.as_str(), references));
                for row in first_row..=table.bounds.bottom {
                    expected.insert(
                        (row, table.bounds.left + index),
                        (template, table_index, index),
                    );
                }
            }
        }
        if expected.is_empty() {
            return Ok(());
        }
        let mut styles = BTreeMap::new();
        for cell in data
            .children()
            .filter(|&row| ss(row, "row"))
            .flat_map(|row| row.children().filter(|&cell| ss(cell, "c")))
        {
            let address = cell.attribute("r").ok_or_else(unsupported)?;
            let position = parse_coord(address)?;
            let Some((template, table, index)) = expected.remove(&position) else {
                continue;
            };
            cancellation::checkpoint()?;
            let Some(actual) = formula_element(cell)?.and_then(|formula| formula.text()) else {
                continue;
            };
            let (first_row, formula, references) = &templates[template];
            let expected_formula = shift_references(
                formula,
                references,
                Some(current),
                &no_operations,
                Some((*first_row, position.0)),
            )?;
            if actual == expected_formula && !styles.contains_key(&(table, index)) {
                let style = cell
                    .attribute("s")
                    .map(|value| value.parse::<u32>().map_err(|_| unsupported()))
                    .transpose()?;
                styles.insert((table, index), style);
            }
        }
        for (table_index, table) in self
            .by_sheet
            .get_mut(current)
            .ok_or_else(unsupported)?
            .iter_mut()
            .enumerate()
        {
            for (index, column) in table.columns.iter_mut().enumerate() {
                if let Some(calculation) = &mut column.calculated {
                    calculation.style = styles.get(&(table_index, index)).copied().flatten();
                }
            }
        }
        Ok(())
    }

    pub fn referenced_columns(
        &self,
        name: &str,
        selector: Option<Selector<'_>>,
    ) -> Option<Range<usize>> {
        let columns = self.columns_by_name.get(&name.to_uppercase())?;
        let index = |column: &str| columns.get(&column.to_uppercase()).copied();
        match selector {
            Some(Selector::Column(column) | Selector::RowColumn(column)) => {
                let column = index(column)?;
                Some(column..column + 1)
            }
            Some(Selector::Columns(first, last) | Selector::RowColumns(first, last)) => {
                let (first, last) = (index(first)?, index(last)?);
                Some(first.min(last)..first.max(last) + 1)
            }
            Some(Selector::Item(_)) | None => Some(0..0),
        }
    }

    pub fn include_formula_columns(&mut self, collected: FormulaDependencies) {
        for (table, mut ranges) in collected {
            let target = self.formula_columns.entry(table).or_default();
            ranges.extend(target.drain(..));
            for (start, end) in ranges {
                if let Some((_, last_end)) = target.last_mut() {
                    if start <= *last_end {
                        *last_end = end.max(*last_end);
                        continue;
                    }
                }
                target.push((start, end));
            }
        }
    }

    pub fn finish_reading(&mut self) {
        self.shared_strings = None;
    }

    pub fn verify_types<R: Read + Seek>(
        &self,
        archive: &mut zip::ZipArchive<R>,
    ) -> Result<(), Error> {
        if self.parts.is_empty() {
            return Ok(());
        }
        let xml = read_xml(archive, CONTENT_TYPES)?;
        let document = parse_xml(&xml)?;
        let root = document.root_element();
        if !root.has_tag_name((CONTENT_NS, "Types")) {
            return Err(unsupported());
        }
        let mut matched = BTreeSet::new();
        for node in root.children().filter(Node::is_element) {
            if node.has_tag_name((CONTENT_NS, "Default")) {
                continue;
            }
            if !node.has_tag_name((CONTENT_NS, "Override")) {
                return Err(unsupported());
            }
            let path = node
                .attribute("PartName")
                .and_then(|path| path.strip_prefix('/'))
                .ok_or_else(unsupported)?;
            let is_table = node.attribute("ContentType") == Some(TABLE_TYPE);
            if self.parts.contains(path) {
                if !is_table || !matched.insert(path) {
                    return Err(unsupported());
                }
            } else if is_table
                || self
                    .parts
                    .iter()
                    .any(|item| item.eq_ignore_ascii_case(path))
            {
                return Err(unsupported());
            }
        }
        if matched.len() != self.parts.len() {
            return Err(unsupported());
        }
        Ok(())
    }

    pub fn patch(
        &self,
        sheet: &str,
        verified: &VerifiedBook,
        operations: &BTreeMap<String, &[Operation]>,
        changed: &mut BTreeMap<String, String>,
    ) -> Result<Vec<GeneratedCell>, Error> {
        let mut generated = Generated::default();
        if let Some(tables) = self.by_sheet.get(sheet) {
            for table in tables {
                cancellation::checkpoint()?;
                table.patch(
                    sheet,
                    verified,
                    operations,
                    self.formula_columns.get(&table.name).map(Vec::as_slice),
                    changed,
                    &mut generated,
                )?;
            }
        }
        Ok(generated.cells)
    }
}

impl Table {
    fn read(path: String, xml: String, ids: &mut BTreeSet<u32>) -> Result<Self, Error> {
        let document = parse_xml(&xml)?;
        let root = document.root_element();
        if !ss(root, "table")
            || root.attributes().any(|attribute| {
                attribute.namespace().is_some()
                    || !matches!(
                        attribute.name(),
                        "id" | "name"
                            | "displayName"
                            | "comment"
                            | "ref"
                            | "tableType"
                            | "headerRowCount"
                            | "totalsRowCount"
                            | "totalsRowShown"
                            | "headerRowDxfId"
                            | "dataDxfId"
                            | "totalsRowDxfId"
                            | "headerRowBorderDxfId"
                            | "tableBorderDxfId"
                            | "totalsRowBorderDxfId"
                            | "headerRowCellStyle"
                            | "dataCellStyle"
                            | "totalsRowCellStyle"
                            | "insertRow"
                            | "insertRowShift"
                    )
            })
            || !matches!(root.attribute("tableType"), None | Some("worksheet"))
            || !matches!(root.attribute("headerRowCount"), None | Some("1"))
            || !matches!(root.attribute("totalsRowCount"), None | Some("0"))
            || xml_flag(root.attribute("insertRow"))?.unwrap_or(false)
            || xml_flag(root.attribute("insertRowShift"))?.unwrap_or(false)
            || root.children().filter(Node::is_element).any(|node| {
                !same_ns(
                    root,
                    node,
                    &["autoFilter", "tableColumns", "tableStyleInfo"],
                )
            })
        {
            return Err(unsupported());
        }
        let id = root
            .attribute("id")
            .and_then(|id| id.parse::<u32>().ok())
            .filter(|id| *id != 0)
            .ok_or_else(unsupported)?;
        let display = root
            .attribute("displayName")
            .filter(|name| expression::valid_defined_name(name))
            .ok_or_else(unsupported)?;
        if root
            .attribute("name")
            .is_some_and(|name| !name.eq_ignore_ascii_case(display))
            || !ids.insert(id)
        {
            return Err(unsupported());
        }
        let reference = root.attribute_node("ref").ok_or_else(unsupported)?;
        let bounds = Rectangle::parse(reference.value())?;
        if bounds.top == bounds.bottom {
            return Err(unsupported());
        }
        let filter = optional_child(root, "autoFilter")?
            .map(|filter| {
                if filter.children().any(|child| child.is_element())
                    || filter.attributes().len() != 1
                {
                    return Err(unsupported());
                }
                let reference = filter.attribute_node("ref").ok_or_else(unsupported)?;
                if Rectangle::parse(reference.value())? != bounds {
                    return Err(unsupported());
                }
                Ok(reference.range_value())
            })
            .transpose()?;
        if let Some(style) = optional_child(root, "tableStyleInfo")? {
            if style.children().any(|child| child.is_element()) {
                return Err(unsupported());
            }
        }
        let container = optional_child(root, "tableColumns")?.ok_or_else(unsupported)?;
        if container
            .attributes()
            .any(|attribute| attribute.namespace().is_some() || attribute.name() != "count")
        {
            return Err(unsupported());
        }
        let width = bounds.right - bounds.left + 1;
        let count = container
            .attribute_node("count")
            .map(|count| {
                (count.value().parse::<usize>().ok() == Some(width))
                    .then(|| count.range_value())
                    .ok_or_else(unsupported)
            })
            .transpose()?;
        let mut columns = Vec::with_capacity(width);
        let mut column_ids = BTreeSet::new();
        let mut column_names = BTreeSet::new();
        for node in container.children().filter(Node::is_element) {
            if !same_ns(container, node, &["tableColumn"])
                || columns.len() == width
                || node
                    .children()
                    .filter(Node::is_element)
                    .any(|child| !same_ns(node, child, &["calculatedColumnFormula"]))
                || node.attributes().any(|attribute| {
                    attribute.namespace().is_some()
                        || !matches!(
                            attribute.name(),
                            "id" | "name"
                                | "uniqueName"
                                | "headerRowDxfId"
                                | "dataDxfId"
                                | "totalsRowDxfId"
                                | "headerRowCellStyle"
                                | "dataCellStyle"
                                | "totalsRowCellStyle"
                        )
                })
            {
                return Err(unsupported());
            }
            let id = node
                .attribute("id")
                .and_then(|id| id.parse::<u32>().ok())
                .filter(|id| *id != 0)
                .ok_or_else(unsupported)?;
            let name = node
                .attribute("name")
                .filter(|name| !name.is_empty() && name.len() <= 1024)
                .ok_or_else(unsupported)?;
            let calculated = optional_child(node, "calculatedColumnFormula")?
                .map(|formula| {
                    let body = formula
                        .first_child()
                        .filter(Node::is_text)
                        .ok_or_else(unsupported)?;
                    let text = body
                        .text()
                        .filter(|value| !value.is_empty() && value.len() <= 8192)
                        .ok_or_else(unsupported)?;
                    if formula.children().count() != 1
                        || xml[body.range()].starts_with('<')
                        || formula.attributes().any(|attribute| {
                            (attribute.namespace().is_some() || attribute.name() != "array")
                                && !(attribute.namespace()
                                    == Some("http://www.w3.org/XML/1998/namespace")
                                    && attribute.name() == "space"
                                    && attribute.value() == "preserve")
                        })
                        || xml_flag(formula.attribute("array"))?.unwrap_or(false)
                    {
                        return Err(unsupported());
                    }
                    Ok(Calculation {
                        text: text.to_owned(),
                        span: body.range(),
                        style: None,
                    })
                })
                .transpose()?;
            if !column_ids.insert(id) || !column_names.insert(name.to_uppercase()) {
                return Err(unsupported());
            }
            columns.push(Column {
                id,
                name: name.to_owned(),
                span: node.range(),
                calculated,
            });
        }
        if columns.len() != width {
            return Err(unsupported());
        }
        let namespace = root
            .tag_name()
            .namespace()
            .ok_or_else(unsupported)?
            .to_owned();
        let reference = reference.range_value();
        let name = display.to_uppercase();
        Ok(Self {
            path,
            name,
            xml,
            bounds,
            namespace,
            reference,
            filter,
            count,
            columns,
        })
    }

    fn patch(
        &self,
        sheet: &str,
        verified: &VerifiedBook,
        book_operations: &BTreeMap<String, &[Operation]>,
        formula_columns: Option<&[(usize, usize)]>,
        changed: &mut BTreeMap<String, String>,
        generated: &mut Generated,
    ) -> Result<(), Error> {
        let operations = book_operations.get(sheet).copied().unwrap_or(&[]);
        let mut current = self.bounds;
        let mut slots: Vec<_> = (0..self.columns.len()).map(Slot::Original).collect();
        let mut added = Vec::new();
        let mut next_id = self
            .columns
            .iter()
            .map(|column| column.id)
            .max()
            .ok_or_else(unsupported)?;
        let mut used_names: BTreeSet<_> = self
            .columns
            .iter()
            .map(|column| column.name.to_uppercase())
            .collect();
        let mut next_label = 1;
        let has_calculated = self
            .columns
            .iter()
            .any(|column| column.calculated.is_some());
        let mut inserted_rows = BTreeSet::new();
        for operation in operations.iter().copied() {
            let last = operation.at + operation.count - 1;
            if operation.axis == Axis::Row {
                if !operation.insert && (operation.at..=last).contains(&current.top) {
                    return Err(Error::Unsupported(
                        "An Excel structural edit would remove a table header.",
                    ));
                }
                if has_calculated {
                    inserted_rows = inserted_rows
                        .into_iter()
                        .filter_map(|row| operation.interval(row, row).map(|(row, _)| row))
                        .collect();
                    if operation.insert
                        && (current.top + 1..=current.bottom).contains(&operation.at)
                    {
                        inserted_rows.extend(operation.at..=last);
                    }
                }
            } else if operation.insert && (current.left + 1..=current.right).contains(&operation.at)
            {
                let slot = operation.at - current.left;
                let start = added.len();
                for _ in 0..operation.count {
                    next_id = next_id.checked_add(1).ok_or_else(unsupported)?;
                    let label = loop {
                        let label = format!("Column{next_label}");
                        next_label += 1;
                        if used_names.insert(label.to_ascii_uppercase()) {
                            break label;
                        }
                    };
                    added.push((next_id, label));
                }
                slots.splice(slot..slot, (start..added.len()).map(Slot::Added));
            } else if !operation.insert && operation.at <= current.right && last >= current.left {
                let from = operation.at.max(current.left) - current.left;
                let to = last.min(current.right) - current.left + 1;
                if formula_columns.is_some_and(|columns| {
                    slots[from..to].iter().any(|slot| {
                    matches!(*slot, Slot::Original(index) if references_column(columns, index))
                })
                }) {
                    return Err(Error::Unsupported(
                        "An Excel structural edit would remove a table column referenced by a formula.",
                    ));
                }
                slots.drain(from..to);
            }
            current = current.shift(&[operation])?.ok_or_else(unsupported)?;
            if current.top == current.bottom || slots.len() != current.right - current.left + 1 {
                return Err(unsupported());
            }
        }
        let area = current.format();
        let mut edits = Vec::new();
        for span in std::iter::once(&self.reference).chain(self.filter.iter()) {
            if self.xml[span.clone()] != area {
                edits.push((span.clone(), area.clone()));
            }
        }
        let columns_changed = slots.len() != self.columns.len()
            || slots
                .iter()
                .enumerate()
                .any(|(index, slot)| !matches!(slot, Slot::Original(i) if *i == index));
        let mut elements = String::new();
        for (offset, slot) in slots.iter().enumerate() {
            let column = current.left + offset;
            match *slot {
                Slot::Original(index) => {
                    let original = &self.columns[index];
                    let mut patch = None;
                    if let Some(calculation) = &original.calculated {
                        let refs = formula_references(
                            &calculation.text,
                            sheet,
                            Some(&self.name),
                            verified,
                        )?;
                        let formula_at = |row| {
                            shift_references(
                                &calculation.text,
                                &refs,
                                Some(sheet),
                                book_operations,
                                Some((self.bounds.top + 1, row)),
                            )
                        };
                        let formula = formula_at(current.top + 1)?;
                        if formula != calculation.text {
                            patch = Some((
                                calculation.span.clone(),
                                shared::escape_xml(&formula).into_owned(),
                            ));
                        }
                        for &row in &inserted_rows {
                            cancellation::checkpoint()?;
                            generated.push(GeneratedCell {
                                row,
                                column,
                                value: GeneratedValue::Calculation {
                                    text: formula_at(row)?,
                                    style: calculation.style,
                                },
                            })?;
                        }
                    }
                    if columns_changed {
                        let source = &self.xml[original.span.clone()];
                        if let Some((span, replacement)) = patch {
                            let start = original.span.start;
                            elements.push_str(&apply_replacements(
                                source,
                                vec![((span.start - start)..(span.end - start), replacement)],
                            )?);
                        } else {
                            elements.push_str(source);
                        }
                    } else if let Some(patch) = patch {
                        edits.push(patch);
                    }
                }
                Slot::Added(index) => {
                    let (id, title) = &added[index];
                    use std::fmt::Write as _;
                    write!(
                        elements,
                        r#"<tableColumn xmlns="{}" id="{id}" name="{title}"/>"#,
                        self.namespace
                    )
                    .map_err(|_| unsupported())?;
                    generated.push(GeneratedCell {
                        row: current.top,
                        column,
                        value: GeneratedValue::Header(title.clone()),
                    })?;
                }
            }
        }
        if columns_changed {
            let first = self.columns.first().ok_or_else(unsupported)?.span.start;
            let last = self.columns.last().ok_or_else(unsupported)?.span.end;
            edits.push((first..last, elements));
            if let Some(count) = &self.count {
                edits.push((count.clone(), slots.len().to_string()));
            }
        }
        if !edits.is_empty() {
            changed.insert(self.path.clone(), apply_replacements(&self.xml, edits)?);
        }
        Ok(())
    }
}

fn references_column(columns: &[(usize, usize)], index: usize) -> bool {
    columns
        .partition_point(|&(start, _)| start <= index)
        .checked_sub(1)
        .is_some_and(|position| index < columns[position].1)
}

pub(super) fn add_generated(xml: &str, generated: Vec<GeneratedCell>) -> Result<String, Error> {
    let document = parse_xml(xml)?;
    let root = document.root_element();
    let namespace = root.tag_name().namespace().ok_or_else(unsupported)?;
    let data = super::super::only_sheet_data(root)?;
    let mut rows = BTreeMap::<usize, BTreeMap<usize, GeneratedValue>>::new();
    for cell in generated {
        if rows
            .entry(cell.row)
            .or_default()
            .insert(cell.column, cell.value)
            .is_some()
        {
            return Err(unsupported());
        }
    }
    let mut inserts: BTreeMap<usize, String> = BTreeMap::new();
    let closing = |node: Node<'_, '_>| {
        let span = node.range();
        xml[span.clone()]
            .rfind("</")
            .map(|offset| span.start + offset)
            .ok_or_else(unsupported)
    };
    let row_id = |row: Node<'_, '_>| {
        row.attribute("r")
            .and_then(|value| unsigned(value, ROWS))
            .ok_or_else(unsupported)
    };
    let data_close = closing(data)?;
    let mut source_rows = data.children().filter(|&node| ss(node, "row")).peekable();
    for (row_number, values) in rows {
        while let Some(&row) = source_rows.peek() {
            if row_id(row)? >= row_number {
                break;
            }
            source_rows.next();
        }
        let current = source_rows.peek().copied();
        let Some(row) = current.filter(|&row| row_id(row).ok() == Some(row_number)) else {
            let position = current.map_or(data_close, |row| row.range().start);
            let output = inserts.entry(position).or_default();
            use std::fmt::Write as _;
            write!(output, r#"<row xmlns="{namespace}" r="{row_number}">"#)
                .map_err(|_| unsupported())?;
            for (column, value) in values {
                value.write_xml(output, namespace, row_number, column)?;
            }
            output.push_str("</row>");
            continue;
        };
        let close = closing(row)?;
        let mut cells = row.children().filter(|&node| ss(node, "c")).peekable();
        for (column, value) in values {
            while let Some(cell) = cells.peek() {
                let (_, occupied) = parse_coord(cell.attribute("r").ok_or_else(unsupported)?)?;
                if occupied == column {
                    return Err(unsupported());
                }
                if occupied > column {
                    break;
                }
                cells.next();
            }
            let position = cells.peek().map_or(close, |cell| cell.range().start);
            value.write_xml(
                inserts.entry(position).or_default(),
                namespace,
                row_number,
                column,
            )?;
        }
    }
    let output = apply_replacements(
        xml,
        inserts
            .into_iter()
            .map(|(position, xml)| (position..position, xml))
            .collect(),
    )?;
    if output.len() as u64 > super::super::MAX_METADATA_BYTES {
        return Err(unsupported());
    }
    Ok(output)
}

impl GeneratedValue {
    fn write_xml(
        &self,
        output: &mut String,
        namespace: &str,
        row: usize,
        column: usize,
    ) -> Result<(), Error> {
        use std::fmt::Write as _;
        let address = cell_address(row - 1, column - 1);
        write!(output, r#"<c xmlns="{namespace}" r="{address}""#).map_err(|_| unsupported())?;
        match self {
            Self::Header(title) => {
                let title = shared::escape_xml(title);
                write!(output, r#" t="inlineStr"><is><t>{title}</t></is></c>"#)
                    .map_err(|_| unsupported())?;
            }
            Self::Calculation { text, style } => {
                if let Some(style) = style {
                    write!(output, r#" s="{style}""#).map_err(|_| unsupported())?;
                }
                let text = shared::escape_xml(text);
                write!(output, "><f>{text}</f></c>").map_err(|_| unsupported())?;
            }
        }
        Ok(())
    }
}
