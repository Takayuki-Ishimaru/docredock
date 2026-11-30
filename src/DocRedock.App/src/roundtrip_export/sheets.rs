use serde_json::{json, Value};

use crate::{
    render,
    restore::{worksheet, xlsx_cell_projection},
    Error, Section,
};

use super::source_index::{options, SheetSource};

const NS: [&str; 2] = [
    "http://schemas.openxmlformats.org/spreadsheetml/2006/main",
    "http://purl.oclc.org/ooxml/spreadsheetml/main",
];
const SHEET_COLS: usize = 16_384;
const SHEET_ROWS: usize = 1_048_576;
pub(super) const VACANCY_LIMIT: usize = 10_000;

pub(super) struct Cell {
    row: usize,
    col: usize,
    pub address: String,
    pub original: String,
    pub extensions: Value,
    projected: String,
}

pub(super) struct Grid<'a> {
    pub part: &'a str,
    pub name: &'a str,
    pub range: String,
    pub columns: String,
    pub row_ids: String,
    pub cells: Vec<Cell>,
    pub insert_cells: bool,
    pub structural: bool,
    pub indirect_workbook: bool,
    rows: &'a [Vec<String>],
}

pub(super) fn grid<'a>(
    section: &'a Section,
    source: &'a SheetSource,
    budget: &mut usize,
) -> Option<Grid<'a>> {
    let [crate::Block::Table(rows)] = section.blocks.as_slice() else {
        return None;
    };
    let width = rows.first()?.len();
    if !(1..=SHEET_COLS).contains(&width)
        || rows.iter().any(|row| row.len() != width)
        || !source.part.starts_with("xl/worksheets/")
        || !source.part.ends_with(".xml")
    {
        return None;
    }
    let document = roxmltree::Document::parse_with_options(&source.xml, options()).ok()?;
    let root = document.root_element();
    if !sheet(root, "worksheet")
        || root.children().any(|node| {
            (sheet(node, "mergeCells") && source.structure.is_none())
                || sheet(node, "sheetProtection")
                || (sheet(node, "sheetFormatPr")
                    && flag(node.attribute("zeroHeight")) != Some(false))
        })
        || root
            .children()
            .filter(|node| sheet(*node, "cols"))
            .flat_map(|cols| cols.children())
            .any(|node| sheet(node, "col") && flag(node.attribute("hidden")) != Some(false))
        || root.descendants().any(|node| {
            (sheet(node, "f")
                && (node.attribute("ref").is_some()
                    || node.attribute("t").is_some_and(|typ| typ != "normal")))
                || (matches!(node.tag_name().name(), "dataBar" | "iconSet")
                    && matches!(node.attribute("showValue"), Some("0" | "false")))
        })
    {
        return None;
    }
    let mut data_parts = root.children().filter(|node| sheet(*node, "sheetData"));
    let data = data_parts.next()?;
    if data_parts.next().is_some() {
        return None;
    }
    let structural =
        source.structure.is_some() && worksheet::structure::inspect_sheet(root, data, true).is_ok();
    let table_book = source
        .structure
        .as_deref()
        .filter(|_| structural && root.children().any(|node| sheet(node, "tableParts")));
    let mut row_ids = Vec::new();
    let mut editable = Vec::new();
    let allow_insert = source.formulas && worksheet::additions::verify_sheet(root, data).is_ok();
    let mut vacancies_left = *budget;
    let mut previous_row = 0;
    for row in data.children().filter(|node| sheet(*node, "row")) {
        let row_id = row.attribute("r")?.parse::<usize>().ok()?;
        if row_id <= previous_row || row_id > SHEET_ROWS {
            return None;
        }
        previous_row = row_id;
        if flag(row.attribute("hidden"))? {
            continue;
        }
        let mut cells = row.children().filter(|node| sheet(*node, "c")).peekable();
        if cells.peek().is_none() {
            continue;
        }
        let row_no = row_ids.len();
        let visible = rows.get(row_no)?;
        row_ids.push(row_id);
        let mut previous_col = 0;
        for cell in cells {
            let address = cell.attribute("r")?;
            let (col, cell_row) = coordinates(address)?;
            if col <= previous_col || col > width || row_id != cell_row {
                return None;
            }
            if allow_insert {
                collect_vacancies(
                    &mut editable,
                    &mut vacancies_left,
                    row_id,
                    row_no,
                    previous_col..col - 1,
                    visible,
                    source,
                );
            }
            previous_col = col;
            let calculated = table_book.is_some_and(|book| {
                matches!(book.is_calculated_cell(&source.name, address), Ok(true))
            });
            if let Some(mut parsed) =
                candidate(&source.xml, cell, visible[col - 1].as_str(), source)
            {
                parsed.row = row_no;
                parsed.col = col - 1;
                parsed.address = address.to_owned();
                if calculated {
                    parsed.extensions["verified_calculated_column"] = json!(true);
                }
                if source
                    .structure
                    .as_ref()
                    .is_some_and(|book| book.is_indirect_input(&source.name, address))
                {
                    parsed.extensions["verified_indirect_input"] = json!(true);
                }
                editable.push(parsed);
            } else if (allow_insert || calculated)
                && vacancies_left != 0
                && visible[col - 1].is_empty()
                && worksheet::additions::is_blank(cell)
            {
                let mut blank = empty_cell(row_no, col - 1, address.to_owned(), source, false);
                if calculated {
                    blank.extensions["verified_calculated_column"] = json!(true);
                }
                editable.push(blank);
                vacancies_left -= 1;
            }
        }
        if allow_insert {
            collect_vacancies(
                &mut editable,
                &mut vacancies_left,
                row_id,
                row_no,
                previous_col..width,
                visible,
                source,
            );
        }
    }
    if row_ids.len() != rows.len() || (editable.is_empty() && !structural) {
        return None;
    }
    let columns: Vec<_> = (1..=width).map(name).collect();
    let range = format!(
        "A{}:{}{}",
        row_ids.first()?,
        columns.last()?,
        row_ids.last()?
    );
    let insert_cells = vacancies_left < *budget;
    *budget = vacancies_left;
    Some(Grid {
        part: &source.part,
        name: &source.name,
        range,
        columns: columns.join(","),
        row_ids: row_ids
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(","),
        cells: editable,
        insert_cells,
        structural,
        indirect_workbook: source
            .structure
            .as_deref()
            .is_some_and(worksheet::structure::VerifiedBook::has_indirect_inputs),
        rows,
    })
}

fn collect_vacancies(
    editable: &mut Vec<Cell>,
    remaining: &mut usize,
    row_id: usize,
    row: usize,
    columns: std::ops::Range<usize>,
    visible: &[String],
    source: &SheetSource,
) {
    for col in columns.take(*remaining) {
        if !visible[col].is_empty() {
            continue;
        }
        editable.push(empty_cell(
            row,
            col,
            format!("{}{row_id}", name(col + 1)),
            source,
            true,
        ));
        *remaining -= 1;
    }
}

fn empty_cell(row: usize, col: usize, address: String, source: &SheetSource, absent: bool) -> Cell {
    Cell {
        row,
        col,
        address,
        original: String::new(),
        extensions: json!({
            "sheet_name": source.name, "sheet_state": "visible", "hidden_row": false,
            "hidden_column": false, "cell_type": if absent { "vacant" } else { "blank" },
            "is_formula": false, "is_numeric": false, "absent_cell": absent,
        }),
        projected: String::new(),
    }
}

impl Grid<'_> {
    pub fn render(&self, output: &mut String) -> Result<(), Error> {
        let mut cells = self.cells.iter().peekable();
        for (row, values) in self.rows.iter().enumerate() {
            output.push('|');
            for (col, value) in values.iter().enumerate() {
                output.push(' ');
                if cells
                    .peek()
                    .is_some_and(|cell| (cell.row, cell.col) == (row, col))
                {
                    if let Some(cell) = cells.next() {
                        output.push_str(&cell.projected);
                    }
                } else {
                    render::write_cell(output, value);
                }
                output.push_str(" |");
            }
            output.push('\n');
            if row == 0 {
                output.push('|');
                for _ in values {
                    output.push_str(" --- |");
                }
                output.push('\n');
            }
            render::check_size(output)?;
        }
        Ok(())
    }
}

fn candidate(
    xml: &str,
    cell: roxmltree::Node<'_, '_>,
    visible: &str,
    source: &SheetSource,
) -> Option<Cell> {
    let typ = cell.attribute("t").unwrap_or("n");
    let mut nodes = cell.children().filter(roxmltree::Node::is_element);
    let first = nodes.next()?;
    let mut extensions = json!({
        "sheet_name": source.name, "sheet_state": "visible", "hidden_row": false, "hidden_column": false,
        "cell_type": typ, "is_formula": false, "is_numeric": typ == "n",
    });
    let original = if sheet(first, "f") && typ == "n" && source.formulas {
        if first.attributes().any(|attribute| {
            attribute.namespace().is_some()
                || attribute.name() != "t"
                || attribute.value() != "normal"
        }) || first.children().count() != 1
        {
            return None;
        }
        let child = first.first_child().filter(roxmltree::Node::is_text)?;
        if xml.get(child.range())?.starts_with('<') {
            return None;
        }
        let formula = child.text()?;
        let cached = match nodes.next() {
            Some(value) if sheet(value, "v") && value.attributes().len() == 0 => {
                if value.children().next().is_some() {
                    Some(text_leaf(xml, value)?)
                } else {
                    None
                }
            }
            None => None,
            _ => return None,
        };
        let original = cached.unwrap_or("");
        extensions["is_formula"] = json!(true);
        extensions["has_cached_value"] = json!(cached.is_some());
        extensions["is_numeric"] = json!(cached.is_some());
        extensions["formula"] = json!(formula);
        extensions["display_value"] = json!(original);
        extensions["verified_structure_formula"] = json!(source.structure.is_some());
        original
    } else if typ == "n" && sheet(first, "v") {
        text_leaf(xml, first)?
    } else if typ == "inlineStr" && sheet(first, "is") {
        if let Some(rich) = worksheet::shared::rich(xml, first) {
            extensions["rich_text_runs"] = json!(rich.values);
            visible
        } else {
            let mut children = first.children().filter(roxmltree::Node::is_element);
            let first = children.next().filter(|node| sheet(*node, "t"))?;
            if children.next().is_some() {
                return None;
            }
            text_leaf(xml, first)?
        }
    } else if typ == "s" && sheet(first, "v") && first.attributes().len() == 0 {
        let index = text_leaf(xml, first)?;
        if !index.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let index = index.parse::<usize>().ok()?;
        let value = source
            .shared_strings
            .as_ref()?
            .entries
            .get(index)?
            .as_ref()?;
        extensions["shared_string_index"] = json!(index);
        if let Some(rich) = &value.rich {
            extensions["rich_text_runs"] = json!(rich.values);
        }
        &value.text
    } else {
        return None;
    };
    if original != visible || nodes.next().is_some() {
        return None;
    }
    let projected = xlsx_cell_projection(&extensions, original)?;
    Some(Cell {
        row: 0,
        col: 0,
        address: String::new(),
        original: original.to_owned(),
        extensions,
        projected,
    })
}

fn text_leaf<'a>(xml: &'a str, node: roxmltree::Node<'_, '_>) -> Option<&'a str> {
    let mut children = node.children();
    let child = children.next().filter(roxmltree::Node::is_text)?;
    let raw = xml.get(child.range())?;
    (children.next().is_none() && child.text() == Some(raw)).then_some(raw)
}

fn name(mut col: usize) -> String {
    let mut bytes = Vec::new();
    while col > 0 {
        col -= 1;
        bytes.push(b'A' + (col % 26) as u8);
        col /= 26;
    }
    bytes.into_iter().rev().map(char::from).collect()
}

fn coordinates(reference: &str) -> Option<(usize, usize)> {
    let letters = reference.bytes().take_while(u8::is_ascii_uppercase).count();
    if !(1..=3).contains(&letters) {
        return None;
    }
    let (col, row) = reference.split_at(letters);
    let col = col.bytes().fold(0usize, |parsed, letter| {
        parsed * 26 + usize::from(letter - b'A' + 1)
    });
    let number: usize = row.parse().ok()?;
    (number.to_string() == row).then_some((col, number))
}

fn flag(value: Option<&str>) -> Option<bool> {
    match value {
        None | Some("0" | "false") => Some(false),
        Some("1" | "true") => Some(true),
        _ => None,
    }
}

fn sheet(node: roxmltree::Node<'_, '_>, name: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == name
        && node
            .tag_name()
            .namespace()
            .is_some_and(|ns| NS.contains(&ns))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_hidden_column_definition_cannot_publish_uncached_formula() {
        let mut source = SheetSource {
            part: "xl/worksheets/sheet1.xml".into(),
            name: "Data".into(),
            xml: format!(
                r#"<worksheet xmlns="{}"><cols/><cols><col min="2" max="2" hidden="1"/></cols>
                <sheetData><row r="1"><c r="A1"><v>1</v></c><c r="B1"><f>A1+1</f></c><c r="C1"><v>2</v></c></row></sheetData></worksheet>"#,
                NS[0]
            ),
            formulas: true,
            structure: None,
            shared_strings: None,
        };
        let section = Section {
            title: Some("Data".into()),
            blocks: vec![crate::Block::Table(vec![vec![
                "1".into(),
                "".into(),
                "2".into(),
            ]])],
        };
        let mut budget = VACANCY_LIMIT;
        assert!(grid(&section, &source, &mut budget).is_none());
        source.xml = source.xml.replace("hidden=\"1\"", "hidden=\"0\"");
        let grid = grid(&section, &source, &mut budget).unwrap();
        assert!(grid.cells.iter().any(|cell| cell.address == "B1"));
    }
}
