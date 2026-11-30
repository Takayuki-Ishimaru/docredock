use super::{ranges::Rectangle, *};

const MAX_NAMES: usize = 1024;
const MAX_AREAS: usize = 64;

pub(super) struct DefinedNames {
    global: BTreeSet<String>,
    local: BTreeMap<String, BTreeSet<String>>,
    definitions: Vec<Definition>,
}

struct Definition {
    name: String,
    scope: Option<String>,
    body: Range<usize>,
    value: String,
    areas: Vec<NamedArea>,
    expression: Option<Vec<Reference>>,
}

struct NamedArea {
    coordinate: Range<usize>,
    sheet: String,
    bounds: NamedBounds,
}

enum NamedBounds {
    Cells(Rectangle),
    Rows(usize, usize),
    Columns(usize, usize),
}

impl DefinedNames {
    pub fn read(root: Node<'_, '_>, xml: &str, sheets: &[String]) -> Result<Self, Error> {
        let mut names = Self {
            global: BTreeSet::new(),
            local: BTreeMap::new(),
            definitions: Vec::new(),
        };
        let Some(container) = optional_child(root, "definedNames")? else {
            return Ok(names);
        };
        if container.attributes().len() != 0 {
            return Err(unsupported());
        }
        for node in container.children().filter(Node::is_element) {
            if names.definitions.len() == MAX_NAMES
                || !same_ns(container, node, &["definedName"])
                || node.attributes().any(|attr| {
                    attr.namespace().is_some()
                        || !matches!(
                            attr.name(),
                            "name"
                                | "localSheetId"
                                | "hidden"
                                | "comment"
                                | "customMenu"
                                | "description"
                                | "help"
                                | "statusBar"
                        )
                })
            {
                return Err(unsupported());
            }
            let name = node
                .attribute("name")
                .filter(|name| expression::valid_defined_name(name))
                .ok_or_else(unsupported)?
                .to_uppercase();
            let scope = node
                .attribute("localSheetId")
                .map(|scope| {
                    scope
                        .parse::<usize>()
                        .ok()
                        .and_then(|index| sheets.get(index))
                        .ok_or_else(unsupported)
                })
                .transpose()?;
            if name.starts_with("_XLNM.")
                && (!matches!(
                    &*name,
                    "_XLNM.PRINT_AREA" | "_XLNM.PRINT_TITLES" | "_XLNM._FILTERDATABASE"
                ) || scope.is_none())
            {
                return Err(unsupported());
            }
            xml_flag(node.attribute("hidden"))?;
            let body = node
                .first_child()
                .filter(Node::is_text)
                .ok_or_else(unsupported)?;
            let value = body
                .text()
                .filter(|text| text.len() <= 8192)
                .ok_or_else(unsupported)?;
            if node.children().count() != 1 || xml[body.range()].starts_with('<') {
                return Err(unsupported());
            }
            let (areas, expression) = match named_areas(value, sheets) {
                Ok(areas) => (areas, None),
                Err(_) if !name.starts_with("_XLNM.") => (Vec::new(), Some(Vec::new())),
                Err(error) => return Err(error),
            };
            if name.starts_with("_XLNM.")
                && (areas.is_empty()
                    || areas.iter().any(|area| {
                        Some(&area.sheet) != scope
                            || match name.as_str() {
                                "_XLNM.PRINT_TITLES" => {
                                    matches!(area.bounds, NamedBounds::Cells(_))
                                }
                                _ => !matches!(area.bounds, NamedBounds::Cells(_)),
                            }
                    }))
                && value.trim_start_matches('=').trim() != "#REF!"
            {
                return Err(unsupported());
            }
            let set = match scope {
                Some(scope) => names.local.entry(scope.to_owned()).or_default(),
                None => &mut names.global,
            };
            if !set.insert(name.clone()) {
                return Err(unsupported());
            }
            names.definitions.push(Definition {
                name,
                scope: scope.cloned(),
                body: body.range(),
                value: value.to_owned(),
                areas,
                expression,
            });
        }
        Ok(names)
    }

    pub fn exists(&self, current: &str, qualified: Option<&str>, name: &str) -> bool {
        let name = name.to_uppercase();
        let sheet = qualified.map(str::to_uppercase);
        self.local
            .get(sheet.as_deref().unwrap_or(current))
            .is_some_and(|names| names.contains(&name))
            || (qualified.is_none() && self.global.contains(&name))
    }

    pub fn verify_expressions(
        &mut self,
        sheets: &BTreeSet<String>,
        tables: &tables::Tables,
        columns: &mut FormulaDependencies,
    ) -> Result<(), Error> {
        let keys = self
            .definitions
            .iter()
            .enumerate()
            .map(|(index, definition)| ((definition.scope.clone(), definition.name.clone()), index))
            .collect::<BTreeMap<_, _>>();
        let mut dependencies = vec![0; self.definitions.len()];
        let mut dependents = vec![Vec::new(); self.definitions.len()];
        for (index, definition) in self.definitions.iter_mut().enumerate() {
            if definition.expression.is_none() {
                continue;
            }
            cancellation::checkpoint()?;
            let text = definition
                .value
                .strip_prefix('=')
                .unwrap_or(&definition.value);
            let mut edges = BTreeSet::new();
            let references = expression::references(
                text,
                None,
                |name| sheets.contains(&name.to_uppercase()),
                |qualified, name, selector| {
                    if selector.is_none() {
                        let normalized = name.to_uppercase();
                        let preferred = qualified
                            .map(str::to_uppercase)
                            .or_else(|| definition.scope.clone());
                        let target = keys.get(&(preferred.clone(), normalized.clone()));
                        let global = (qualified.is_none() && preferred.is_some())
                            .then(|| keys.get(&(None, normalized.clone())))
                            .flatten();
                        let ambiguous_global = preferred.is_none()
                            && self.local.values().any(|names| names.contains(&normalized));
                        if ambiguous_global || (target.is_none() && qualified.is_some()) {
                            return false;
                        }
                        if let Some(&target) = target.or(global) {
                            edges.insert(target);
                            return true;
                        }
                    }
                    qualified.is_none()
                        && !selector.is_some_and(Selector::uses_current_row)
                        && note_table_references(tables, name, selector, columns)
                },
            )
            .ok_or_else(unsupported)?;
            if references.iter().any(|reference| {
                reference.reads_reference_text
                    || reference.name.is_none()
                    || !absolute(&text[reference.first.clone()], reference.kind)
                    || reference
                        .last
                        .as_ref()
                        .is_some_and(|last| !absolute(&text[last.clone()], reference.kind))
            }) {
                return Err(Error::Unsupported(
                    "An Excel dynamic defined name requires absolute, sheet-qualified cell references.",
                ));
            }
            dependencies[index] = edges.len();
            for edge in edges {
                dependents[edge].push(index);
            }
            definition.expression = Some(references);
        }
        let mut ready: Vec<_> = dependencies
            .iter()
            .enumerate()
            .filter_map(|(index, &count)| (count == 0).then_some(index))
            .collect();
        let mut visited = 0;
        while let Some(index) = ready.pop() {
            visited += 1;
            for &dependent in &dependents[index] {
                dependencies[dependent] -= 1;
                if dependencies[dependent] == 0 {
                    ready.push(dependent);
                }
            }
        }
        if visited != self.definitions.len() {
            return Err(Error::Unsupported(
                "An Excel dynamic defined name has a cyclic dependency.",
            ));
        }
        Ok(())
    }

    pub fn has_expressions(&self) -> bool {
        self.definitions
            .iter()
            .any(|definition| definition.expression.is_some())
    }

    pub fn patch(
        &self,
        xml: &str,
        operations: &BTreeMap<String, &[Operation]>,
    ) -> Result<String, Error> {
        let mut replacements = Vec::new();
        for definition in &self.definitions {
            if let Some(references) = &definition.expression {
                let text = definition
                    .value
                    .strip_prefix('=')
                    .unwrap_or(&definition.value);
                let updated = shift_references(text, references, None, operations, None)?;
                if updated != text {
                    if updated.matches("#REF!").count() > text.matches("#REF!").count() {
                        return Err(Error::Unsupported(
                            "An Excel structural edit would remove a dynamic range endpoint.",
                        ));
                    }
                    let prefix = &definition.value[..definition.value.len() - text.len()];
                    replacements.push((
                        definition.body.clone(),
                        shared::escape_xml(&format!("{prefix}{updated}")).into_owned(),
                    ));
                }
                continue;
            }
            let mut changes = Vec::new();
            let mut deleted = 0;
            for area in &definition.areas {
                let Some(operations) = operations.get(&area.sheet) else {
                    continue;
                };
                let original = &definition.value[area.coordinate.clone()];
                let Some(updated) = area.bounds.shift(original, operations)? else {
                    deleted += 1;
                    continue;
                };
                if updated != original {
                    changes.push((area.coordinate.clone(), updated));
                }
            }
            if deleted != 0 || !changes.is_empty() {
                let value = if deleted != 0 {
                    if deleted != definition.areas.len() {
                        return Err(Error::Unsupported(
                            "An Excel structural edit would remove part of a multi-area defined name.",
                        ));
                    }
                    if definition.value.starts_with('=') {
                        "=#REF!".to_string()
                    } else {
                        "#REF!".to_string()
                    }
                } else {
                    apply_replacements(&definition.value, changes)?
                };
                replacements.push((
                    definition.body.clone(),
                    shared::escape_xml(&value).into_owned(),
                ));
            }
        }
        apply_replacements(xml, replacements)
    }
}

fn absolute(value: &str, kind: ReferenceKind) -> bool {
    value
        .strip_prefix('$')
        .is_some_and(|tail| kind != ReferenceKind::Cells || tail.contains('$'))
}

fn named_areas(value: &str, sheets: &[String]) -> Result<Vec<NamedArea>, Error> {
    let expression = value.strip_prefix('=').unwrap_or(value);
    if expression == "#REF!"
        || matches!(expression, "TRUE" | "FALSE")
        || expression.parse::<f64>().is_ok_and(f64::is_finite)
        || expression
            .strip_prefix('"')
            .and_then(|text| text.strip_suffix('"'))
            .is_some_and(|literal| !literal.replace("\"\"", "").contains('"'))
    {
        return Ok(Vec::new());
    }
    let mut starts = vec![value.len() - expression.len()];
    let mut quoted = false;
    for (position, byte) in value.bytes().enumerate() {
        if byte == b'\'' {
            // Escaped worksheet apostrophes form a pair.
            quoted = !quoted;
        } else if byte == b',' && !quoted {
            if starts.len() == MAX_AREAS {
                return Err(unsupported());
            }
            starts.push(position + 1);
        }
    }
    if quoted {
        return Err(unsupported());
    }
    let mut areas = Vec::with_capacity(starts.len());
    for (index, &start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).map_or(value.len(), |next| next - 1);
        let area = &value[start..end];
        let (sheet, address) = area.trim().rsplit_once('!').ok_or_else(unsupported)?;
        let sheet = if let Some(quoted) = sheet
            .strip_prefix('\'')
            .and_then(|text| text.strip_suffix('\''))
        {
            let decoded = quoted.replace("''", "'");
            if decoded.replace('\'', "''") != quoted {
                return Err(unsupported());
            }
            decoded
        } else {
            if !sheet
                .as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
                || !sheet
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'))
            {
                return Err(unsupported());
            }
            sheet.to_string()
        };
        let sheet = sheet.to_uppercase();
        if !sheets.contains(&sheet) {
            return Err(unsupported());
        }
        let address_start = end - (area.len() - area.trim_end().len()) - address.len();
        areas.push(NamedArea {
            coordinate: address_start..address_start + address.len(),
            sheet,
            bounds: NamedBounds::parse(address)?,
        });
    }
    Ok(areas)
}

impl NamedBounds {
    fn parse(value: &str) -> Result<Self, Error> {
        let (start, last) = value
            .split_once(':')
            .map_or((value, None), |(a, b)| (a, Some(b)));
        let unsigned_start = start.strip_prefix('$').ok_or_else(unsupported)?;
        if let Some((column, row)) = unsigned_start.split_once('$') {
            let coordinate = |col: &str, row| {
                let col = column_number(&col.to_ascii_uppercase()).ok_or_else(unsupported)?;
                let row = unsigned(row, ROWS).ok_or_else(unsupported)?;
                Ok::<_, Error>((row, col))
            };
            let (top, left) = coordinate(column, row)?;
            let (bottom, right) = if let Some(last) = last {
                let (col, row) = last
                    .strip_prefix('$')
                    .and_then(|text| text.split_once('$'))
                    .ok_or_else(unsupported)?;
                coordinate(col, row)?
            } else {
                (top, left)
            };
            return (top <= bottom && left <= right)
                .then_some(Self::Cells(Rectangle {
                    top,
                    left,
                    bottom,
                    right,
                }))
                .ok_or_else(unsupported);
        }
        let last = last
            .and_then(|last| last.strip_prefix('$'))
            .ok_or_else(unsupported)?;
        if let Some(low) = unsigned(unsigned_start, ROWS) {
            let high = unsigned(last, ROWS)
                .filter(|high| *high >= low)
                .ok_or_else(unsupported)?;
            return Ok(Self::Rows(low, high));
        }
        let low = column_number(&unsigned_start.to_ascii_uppercase()).ok_or_else(unsupported)?;
        let high = column_number(&last.to_ascii_uppercase())
            .filter(|high| *high >= low)
            .ok_or_else(unsupported)?;
        Ok(Self::Columns(low, high))
    }

    fn shift(&self, original: &str, operations: &[Operation]) -> Result<Option<String>, Error> {
        let absolute = |row, col| formula_address("$A$1", row, col);
        match *self {
            Self::Cells(area) => {
                let Some(shifted) = area.shift(operations)? else {
                    return Ok(None);
                };
                if shifted == area {
                    return Ok(Some(original.to_string()));
                }
                let head = absolute(shifted.top, shifted.left)?;
                Ok(Some(if shifted.single() {
                    head
                } else {
                    format!("{head}:{}", absolute(shifted.bottom, shifted.right)?)
                }))
            }
            Self::Rows(low, high) => Ok(transformed(low, high, Axis::Row, operations)?.map(
                |(start, end)| {
                    if (start, end) == (low, high) {
                        original.to_string()
                    } else {
                        format!("{}{start}:{}{end}", '$', '$')
                    }
                },
            )),
            Self::Columns(low, high) => Ok(transformed(low, high, Axis::Column, operations)?.map(
                |(start, end)| {
                    if (start, end) == (low, high) {
                        original.to_string()
                    } else {
                        let label = |column| cell_address(0, column - 1);
                        format!(
                            "{}{}:{}{}",
                            '$',
                            label(start).trim_end_matches('1'),
                            '$',
                            label(end).trim_end_matches('1')
                        )
                    }
                },
            )),
        }
    }
}
