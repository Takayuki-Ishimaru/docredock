use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    io::{Read, Seek},
    ops::Range,
};

use roxmltree::Node;
use serde_json::Value;

use super::{
    address_parts, column_number, eligible_value, expression, parse_xml, read_xml, shared, ss,
    structure::VerifiedBook, unsupported, xml_flag, CellEdit, CellKind, Error,
};
use crate::restore::{
    editable::{package_relationship, relationship_kind, OFFICE_REL_NS, PACKAGE_REL_NS},
    editable_inline::escape,
};

const CONTENT_TYPE_NS: &str = "http://schemas.openxmlformats.org/package/2006/content-types";
const WORKBOOK_RELS: &str = "xl/_rels/workbook.xml.rels";
const CONTENT_TYPES: &str = "[Content_Types].xml";
pub(super) const CALC_CHAIN: &str = "xl/calcChain.xml";
const CALC_CHAIN_TYPE: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.calcChain+xml";

#[derive(Clone, Copy)]
pub(super) struct Baseline<'a> {
    pub(super) sheet: &'a str,
    pub(super) expression: &'a str,
    pub(super) structural: bool,
    cached: Option<&'a str>,
    display: &'a str,
}

pub(super) fn baseline<'a>(info: &'a Value, cached: &'a str) -> Option<Baseline<'a>> {
    let expression = info["formula"].as_str()?;
    let sheet = info["sheet_name"]
        .as_str()
        .filter(|name| !name.is_empty())?;
    let display = info["display_value"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(cached);
    let cached = match (
        info["has_cached_value"].as_bool(),
        info["is_numeric"].as_bool(),
    ) {
        (Some(true), Some(true)) if eligible_value(cached, CellKind::Number) => Some(cached),
        (Some(false), Some(false)) if cached.is_empty() && display.is_empty() => None,
        _ => return None,
    };
    let structural = info["verified_structure_formula"] == true;
    if !(safe_expression(expression) || structural && structure_syntax(expression))
        || display.contains('|')
        || display.chars().any(char::is_control)
        || !info["excel_table"].is_null()
    {
        return None;
    }
    Some(Baseline {
        sheet,
        expression,
        structural,
        cached,
        display,
    })
}

pub(super) fn project(formula: Baseline<'_>) -> String {
    format!(
        "`={}`{}",
        escape(formula.expression),
        cache_suffix(formula.display)
    )
}

fn cache_suffix(display: &str) -> String {
    if display.is_empty() {
        String::new()
    } else {
        format!(" → {}", escape(display))
    }
}

pub(super) fn decode_edit<'a>(
    formula: Baseline<'_>,
    text: &'a str,
) -> Option<(Cow<'a, str>, bool)> {
    if formula.structural && override_kind(text).is_some() {
        // This is an individual value exception. The package verifier checks
        // that the address actually belongs to a calculated table column.
        return Some((Cow::Borrowed(text), true));
    }
    let (expression, wrapped) = if let Some(wrapped) = text.strip_prefix("`=") {
        let (expression, suffix) = wrapped.split_once('`')?;
        if !suffix.is_empty() && suffix != cache_suffix(formula.display) {
            return None;
        }
        (expression, true)
    } else {
        (text.strip_prefix('=')?, false)
    };
    let expression = if wrapped && expression.contains(['&', '\\']) {
        Cow::Owned(decode_code_span(expression))
    } else if expression.contains("\\*") || expression.contains("\\_") {
        Cow::Owned(expression.replace("\\*", "*").replace("\\_", "_"))
    } else {
        Cow::Borrowed(expression)
    };
    (expression != formula.expression
        && (safe_expression(&expression) || formula.structural && structure_syntax(&expression)))
    .then_some((expression, false))
}

fn override_kind(text: &str) -> Option<CellKind> {
    if text.is_empty() {
        Some(CellKind::Blank)
    } else if eligible_value(text, CellKind::Number) {
        Some(CellKind::Number)
    } else if eligible_value(text, CellKind::Inline) {
        Some(CellKind::Inline)
    } else {
        None
    }
}

fn decode_code_span(mut text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    while let Some(character) = text.chars().next() {
        if let Some((entity, decoded)) = [("&amp;", '&'), ("&lt;", '<'), ("&gt;", '>')]
            .into_iter()
            .find(|(entity, _)| text.starts_with(entity))
        {
            out.push(decoded);
            text = &text[entity.len()..];
            continue;
        }
        text = &text[character.len_utf8()..];
        if character == '\\' {
            if let Some(next @ ('\\' | '*' | '_' | '~' | '[' | ']')) = text.chars().next() {
                out.push(next);
                text = &text[next.len_utf8()..];
                continue;
            }
        }
        out.push(character);
    }
    out
}

fn safe_expression(text: &str) -> bool {
    expression::validate(text)
}

fn structure_syntax(text: &str) -> bool {
    if text.contains(['|', '`']) || text.chars().any(char::is_control) {
        return false;
    }
    expression::references(text, Some("VerifiedTable"), |_| true, |_, _, _| true).is_some()
}

pub(super) fn decode_override(text: &str) -> Option<Cow<'_, str>> {
    let expression = if let Some(wrapped) = text.strip_prefix("`=") {
        Cow::Owned(decode_code_span(wrapped.strip_suffix('`')?))
    } else {
        Cow::Borrowed(text.strip_prefix('=')?)
    };
    structure_syntax(&expression).then_some(expression)
}

pub(super) fn needs_verified_book(edit: &CellEdit<'_>) -> bool {
    edit.cell.indirect_input
        || edit.new_formula
        || edit.cell.formula.is_some_and(|baseline| {
            baseline.structural
                && (edit.value_override
                    || !safe_expression(baseline.expression)
                    || !safe_expression(&edit.replacement))
        })
}

pub(super) fn verify_sheet<'a>(
    root: Node,
    targets: impl Iterator<Item = &'a str>,
) -> Result<(), Error> {
    let columns = targets
        .map(|address| {
            address_parts(address)
                .and_then(|(column, _)| column_number(column))
                .ok_or_else(unsupported)
        })
        .collect::<Result<BTreeSet<_>, _>>()?;
    if columns.is_empty() {
        return Ok(());
    }
    for node in root.children().filter(Node::is_element) {
        if ss(node, "sheetProtection") {
            return Err(unsupported());
        }
        if ss(node, "cols") {
            for col in node.children().filter(|&col| ss(col, "col")) {
                if xml_flag(col.attribute("hidden"))? != Some(true) {
                    continue;
                }
                let start = col
                    .attribute("min")
                    .and_then(|v| v.parse::<usize>().ok())
                    .ok_or_else(unsupported)?;
                let end = col
                    .attribute("max")
                    .and_then(|v| v.parse::<usize>().ok())
                    .ok_or_else(unsupported)?;
                if start == 0
                    || start > end
                    || end > 16_384
                    || columns.range(start..=end).next().is_some()
                {
                    return Err(unsupported());
                }
            }
        }
    }
    Ok(())
}

pub(super) fn patch_cell(
    xml: &str,
    row: Node,
    cell: Node,
    edit: &CellEdit<'_>,
    baseline: Baseline<'_>,
    replacements: &mut Vec<(Range<usize>, String)>,
) -> Result<(), Error> {
    let (_, position) = address_parts(edit.cell.address).ok_or_else(unsupported)?;
    if !matches!(cell.attribute("t"), None | Some("n"))
        || row.attribute("r").and_then(|v| v.parse().ok()) != Some(position)
        || cell
            .attributes()
            .any(|attr| attr.namespace().is_some() || !matches!(attr.name(), "r" | "s" | "t"))
    {
        return Err(unsupported());
    }
    let mut children = cell.children().filter(Node::is_element);
    let formula = children
        .next()
        .filter(|&node| ss(node, "f"))
        .ok_or_else(unsupported)?;
    let cache = children.next();
    if children.next().is_some()
        || formula.attributes().any(|attr| {
            attr.namespace().is_some() || attr.name() != "t" || attr.value() != "normal"
        })
    {
        return Err(unsupported());
    }
    let original = formula
        .first_child()
        .filter(Node::is_text)
        .ok_or_else(unsupported)?;
    if formula.children().count() != 1
        || original.text() != Some(baseline.expression)
        || xml[original.range()].starts_with('<')
    {
        return Err(unsupported());
    }
    if edit.value_override {
        let namespace = cell.tag_name().namespace().ok_or_else(unsupported)?;
        let value = &edit.replacement;
        let content = match override_kind(value) {
            Some(CellKind::Blank) => String::new(),
            Some(CellKind::Number) => format!(r#"<v xmlns="{namespace}">{value}</v>"#),
            Some(CellKind::Inline) => {
                if let Some(typ) = cell.attribute_node("t") {
                    replacements.push((typ.range_value(), "inlineStr".to_owned()));
                } else {
                    let position = cell
                        .attribute_node("r")
                        .ok_or_else(unsupported)?
                        .range()
                        .end;
                    replacements.push((position..position, r#" t="inlineStr""#.to_owned()));
                }
                let value = shared::escape_xml(value);
                format!(r#"<is xmlns="{namespace}"><t xml:space="preserve">{value}</t></is>"#)
            }
            _ => return Err(unsupported()),
        };
        replacements.push((formula.range(), content));
    } else {
        replacements.push((
            original.range(),
            shared::escape_xml(&edit.replacement).into_owned(),
        ));
    }
    match (cache, baseline.cached) {
        (None, None) => (),
        (Some(cache), value) if ss(cache, "v") && cache.attributes().len() == 0 => {
            if let Some(value) = value {
                original_leaf(xml, cache, value)?;
            } else if cache.children().next().is_some() {
                return Err(unsupported());
            }
            replacements.push((cache.range(), String::new()));
        }
        _ => return Err(unsupported()),
    }
    Ok(())
}

pub(super) fn replacement_element(cell: Node<'_, '_>, formula: &str) -> Result<String, Error> {
    let namespace = cell.tag_name().namespace().ok_or_else(unsupported)?;
    let formula = shared::escape_xml(formula);
    Ok(format!(r#"<f xmlns="{namespace}">{formula}</f>"#))
}

pub(super) fn patch_scalar(
    cell: Node<'_, '_>,
    content: Node<'_, '_>,
    formula: &str,
    replacements: &mut Vec<(Range<usize>, String)>,
) -> Result<(), Error> {
    if let Some(typ) = cell.attribute_node("t").filter(|typ| typ.value() != "n") {
        replacements.push((typ.range_value(), "n".to_owned()));
    }
    replacements.push((content.range(), replacement_element(cell, formula)?));
    Ok(())
}

fn original_leaf(xml: &str, element: Node, expected: &str) -> Result<Range<usize>, Error> {
    let mut children = element.children();
    let child = children
        .next()
        .filter(Node::is_text)
        .ok_or_else(unsupported)?;
    if children.next().is_some()
        || child.text() != Some(expected)
        || &xml[child.range()] != expected
    {
        return Err(unsupported());
    }
    Ok(child.range())
}

pub(super) fn verify_workbook<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    workbook: &str,
    edits: &[&CellEdit<'_>],
    updated: &mut BTreeMap<String, String>,
    mut structure: Option<&mut VerifiedBook>,
) -> Result<Option<String>, Error> {
    let office_doc = package_relationship(archive, "_rels/.rels", "officeDocument")?;
    if !matches!(
        office_doc.as_deref(),
        Some("xl/workbook.xml" | "/xl/workbook.xml")
    ) {
        return Err(unsupported());
    }
    let doc = parse_xml(workbook)?;
    let root = doc.root_element();
    if !ss(root, "workbook") {
        return Err(unsupported());
    }
    let mut sheet_lists = root.children().filter(|&node| ss(node, "sheets"));
    let sheets = sheet_lists.next().ok_or_else(unsupported)?;
    if sheet_lists.next().is_some() {
        return Err(unsupported());
    }
    let relationships_xml = read_xml(archive, WORKBOOK_RELS)?;
    let relationships = parse_xml(&relationships_xml)?;
    let root = relationships.root_element();
    if !package_element(root, "Relationships") {
        return Err(unsupported());
    }
    let mut ids = BTreeMap::new();
    let mut chain = None;
    for rel in root.children().filter(Node::is_element) {
        if !package_element(rel, "Relationship") {
            return Err(unsupported());
        }
        let id = rel.attribute("Id").ok_or_else(unsupported)?;
        let kind = rel.attribute("Type").ok_or_else(unsupported)?;
        let target = rel.attribute("Target").ok_or_else(unsupported)?;
        let internal = matches!(rel.attribute("TargetMode"), None | Some("Internal"));
        let part = target_part(target);
        if relationship_kind(kind, "calcChain") {
            if !internal
                || part.as_deref() != Some(CALC_CHAIN)
                || chain.replace(rel.range()).is_some()
            {
                return Err(unsupported());
            }
        } else if part
            .as_deref()
            .is_some_and(|part| part.eq_ignore_ascii_case(CALC_CHAIN))
        {
            return Err(unsupported());
        }
        if ids.insert(id, (kind, part, internal)).is_some() {
            return Err(unsupported());
        }
    }
    let mut verified = BTreeSet::new();
    let mut sheet_names = BTreeSet::new();
    let mut sheet_parts = BTreeSet::new();
    let mut referenced_sheets = BTreeSet::new();
    for sheet in sheets.children().filter(|&sheet| ss(sheet, "sheet")) {
        let name = sheet.attribute("name").ok_or_else(unsupported)?;
        if !sheet_names.insert(name.to_uppercase()) {
            return Err(unsupported());
        }
        let id = OFFICE_REL_NS
            .iter()
            .filter_map(|ns| sheet.attribute((*ns, "id")))
            .collect::<Vec<_>>();
        let [id] = id.as_slice() else {
            return Err(unsupported());
        };
        let (kind, part, internal) = ids.get(id).ok_or_else(unsupported)?;
        if !relationship_kind(kind, "worksheet") {
            continue;
        }
        let part = part
            .as_deref()
            .filter(|_| *internal)
            .ok_or_else(unsupported)?;
        if !sheet_parts.insert(part.to_ascii_lowercase()) {
            return Err(unsupported());
        }
        if matches!(sheet.attribute("state"), None | Some("visible"))
            && part.starts_with("xl/worksheets/")
            && part.ends_with(".xml")
            && archive.index_for_name(part).is_some()
        {
            verified.insert((part, name));
            referenced_sheets.insert(name.to_uppercase());
        }
    }
    for edit in edits {
        let available = |name: &str| referenced_sheets.contains(&name.to_uppercase());
        if !verified.contains(&(edit.cell.part, edit.cell.sheet)) {
            return Err(unsupported());
        }
        if edit.new_formula {
            let book = structure.as_deref_mut().ok_or_else(unsupported)?;
            if !book.is_calculated_cell(edit.cell.sheet, edit.cell.address)? {
                return Err(Error::Unsupported(
                    "An Excel value-to-formula override requires a verified calculated table column.",
                ));
            }
            book.verify_formula_edit(
                edit.cell.sheet,
                edit.cell.address,
                &edit.replacement,
                available,
            )?;
            continue;
        }
        let baseline = edit.cell.formula.ok_or_else(unsupported)?;
        if needs_verified_book(edit) {
            let book = structure.as_deref_mut().ok_or_else(unsupported)?;
            if edit.value_override {
                if !book.is_calculated_cell(baseline.sheet, edit.cell.address)?
                    || override_kind(&edit.replacement).is_none()
                {
                    return Err(Error::Unsupported(
                        "An Excel formula-to-value override requires a verified calculated table column.",
                    ));
                }
            } else {
                book.verify_formula_edit(
                    baseline.sheet,
                    edit.cell.address,
                    &edit.replacement,
                    available,
                )?;
            }
        } else if !expression::validate_sheets(baseline.expression, available)
            || !expression::validate_sheets(edit.replacement.as_ref(), available)
            || edit.value_override
        {
            return Err(unsupported());
        }
    }
    let Some(span) = chain else {
        if archive
            .file_names()
            .flatten()
            .any(|name| name.eq_ignore_ascii_case(CALC_CHAIN))
        {
            return Err(unsupported());
        }
        return Ok(None);
    };
    if archive
        .file_names()
        .flatten()
        .any(|name| name.eq_ignore_ascii_case("xl/_rels/calcChain.xml.rels"))
    {
        return Err(unsupported());
    }
    let content = read_xml(archive, CALC_CHAIN)?;
    let calc_chain = parse_xml(&content)?;
    if !ss(calc_chain.root_element(), "calcChain") {
        return Err(unsupported());
    }
    let mut content_types = read_xml(archive, CONTENT_TYPES)?;
    let xml = parse_xml(&content_types)?;
    let root = xml.root_element();
    if !root.has_tag_name((CONTENT_TYPE_NS, "Types")) {
        return Err(unsupported());
    }
    let mut matching = root.children().filter(|child| {
        child.has_tag_name((CONTENT_TYPE_NS, "Override"))
            && (child
                .attribute("PartName")
                .is_some_and(|part| part.eq_ignore_ascii_case("/xl/calcChain.xml"))
                || child.attribute("ContentType") == Some(CALC_CHAIN_TYPE))
    });
    let node = matching.next().ok_or_else(unsupported)?;
    if matching.next().is_some()
        || node.attribute("PartName") != Some("/xl/calcChain.xml")
        || node.attribute("ContentType") != Some(CALC_CHAIN_TYPE)
    {
        return Err(unsupported());
    }
    let override_span = node.range();
    let mut relationships_xml = relationships_xml;
    relationships_xml.replace_range(span, "");
    content_types.replace_range(override_span, "");
    updated.insert(WORKBOOK_RELS.to_owned(), relationships_xml);
    updated.insert(CONTENT_TYPES.to_owned(), content_types);
    Ok(Some(CALC_CHAIN.to_owned()))
}

fn package_element(node: Node, name: &str) -> bool {
    node.has_tag_name((PACKAGE_REL_NS, name))
}

fn target_part(target: &str) -> Option<String> {
    let relative = target.strip_prefix('/').unwrap_or(target);
    if relative.split('/').any(|segment| {
        segment.is_empty()
            || segment == "."
            || segment == ".."
            || !segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    }) {
        return None;
    }
    Some(if target.starts_with('/') {
        relative.to_owned()
    } else {
        format!("xl/{relative}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formula_without_a_cached_value_projects_as_a_single_code_span() {
        let info = serde_json::json!({
            "formula": "A1*2", "sheet_name": "Data",
            "has_cached_value": false, "is_numeric": false,
        });
        let formula = baseline(&info, "").unwrap();
        assert_eq!(project(formula), "`=A1\\*2`");
        assert_eq!(
            decode_edit(formula, "=A1*3"),
            Some((Cow::Borrowed("A1*3"), false))
        );
        assert_eq!(
            decode_edit(formula, "`=\\_Data!A1\\*3`"),
            Some((Cow::Borrowed("_Data!A1*3"), false))
        );
        assert_eq!(
            decode_edit(formula, r#"`=INDIRECT("B"&amp;2)`"#),
            Some((Cow::Borrowed(r#"INDIRECT("B"&2)"#), false))
        );
        assert!(decode_edit(formula, "`=A1*3` → 99").is_none());
    }

    #[test]
    fn permits_local_numeric_aggregates_and_rejects_active_or_unsupported_formulas() {
        for value in [
            "B3+$B$4*2",
            "($a1 - XFD1048576) / -.1e-5",
            "2^3 + 18%",
            "SUM(A1:B9, $D$2, ROUND(AVERAGE(A1:A9), 2))",
            "MAX(A1, ABS(A2))",
            r#"SUM(INDIRECT("A2:A4"))"#,
            r#"INDIRECT("B"&3)+INDIRECT("R[-1]C[2]",FALSE)"#,
            r#"INDIRECT("C1",1)"#,
            r#"INDIRECT("C1",FALSE)"#,
            r#"INDIRECT("R[-2]",FALSE)"#,
            r#"INDIRECT("C1:C3",TRUE)"#,
        ] {
            assert!(safe_expression(value), "{value}");
        }
        for value in [
            "WEBSERVICE(A1)",
            "call(A1)",
            "A1|B1",
            "[x.xlsx]Sheet1!A1",
            "DDE(A1)",
            "HYPERLINK(A1)",
            "SUM([other.xlsx]Sheet1!A1:A2)",
            "SUM(A1:XFD1048576)",
            "SUM(A1:A2+3)",
            "SUM(A1,)",
            "SUM()",
            "ABS(A1:A2)",
            "ROUND(A1)",
            "A1:B2",
            "Name",
            "A1#",
            "A0",
            "XFE5",
            "A1048577",
            "A01",
            "A1 B2",
            "A1+",
            "A1%%",
            "A1()",
            "(A1",
            "(A1))",
            "1.2.3",
            "1e309",
            "{A1}",
            "@A1",
            "R1C1",
            r#"INDIRECT("A2",FALSE)"#,
            r#"INDIRECT("R2C0",FALSE)"#,
            r#"INDIRECT("R1048577C1",FALSE)"#,
            r#"INDIRECT("C",FALSE)"#,
            r#"INDIRECT("R[+2]C",FALSE)"#,
            r#"INDIRECT("C1",B1)"#,
            r#"INDIRECT("A"&B3)"#,
            r#"INDIRECT("A"&WEBSERVICE(A1))"#,
            r#"INDIRECT("'[Book.xlsx]Sheet'!A1")"#,
        ] {
            assert!(!safe_expression(value), "{value}");
        }
    }

    #[test]
    fn indirect_numeric_suffix_proves_an_in_grid_reference() {
        for value in [
            r#"INDIRECT("A"&ROW())"#,
            r#"INDIRECT("Data!$A$"&ROWS(Data!A1:A3))"#,
            r#"INDIRECT("A"&COLUMN(Data!$B$2))"#,
        ] {
            assert!(structure_syntax(value), "{value}");
        }
        for value in [
            r#"INDIRECT("A1"&ROW(B2))"#,
            r#"INDIRECT("A"&ROW(B2)&"2")"#,
            r#"INDIRECT("XFE"&ROW(B2))"#,
            r#"INDIRECT("A"&B2)"#,
        ] {
            assert!(!structure_syntax(value), "{value}");
        }
    }

    #[test]
    fn checks_named_worksheets_and_excludes_3d_external_and_mixed_ranges() {
        let available =
            |name: &str| ["Sheet2", "Annual 2026", "国内 売上", "O'Brien", "_Data"].contains(&name);
        for value in [
            "Sheet2!A1",
            "'Annual 2026'!$A$3 * 2",
            "SUM('Annual 2026'!A1:A5, '国内 売上'!$C$1, 'O''Brien'!D4)",
            "_Data!A1",
        ] {
            assert!(expression::validate_sheets(value, available), "{value}");
        }
        for value in [
            "Ghost!A1",
            "'annual 2026'!A1",
            "'[Book.xlsx]Annual 2026'!A1",
            "Sheet2:Other!A1",
            "'Sheet2:Other'!A1",
            "Sheet2! A1",
            "SUM(Sheet2!A1:'Annual 2026'!A2)",
            "SUM(A1:Sheet2!A2)",
            "'Annual 2026'!HYPERLINK(A1)",
            "'Annual 2026'!A1#",
            "''!A1",
        ] {
            assert!(!expression::validate_sheets(value, available), "{value}");
        }
    }
}
