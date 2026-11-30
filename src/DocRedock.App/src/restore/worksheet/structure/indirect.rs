use std::ops::RangeInclusive;

use super::*;

const MAX_PRECEDENTS: usize = 16_384;
const MAX_CACHE_PASSES: usize = 64;
const MAX_CACHE_COORDINATE_CHECKS: usize = 4_000_000;
pub(in crate::restore::worksheet) type Inputs = BTreeMap<String, BTreeSet<String>>;

type ChangedCells = BTreeMap<String, BTreeSet<(usize, usize)>>;

pub(super) struct Validation {
    pub inputs: Inputs,
    pub cached: BTreeMap<String, Vec<Range<usize>>>,
}

struct Dependency {
    sheet: String,
    rows: RangeInclusive<usize>,
    columns: RangeInclusive<usize>,
}

impl Dependency {
    fn from_target(current: &str, target: expression::TextTarget) -> Self {
        Self {
            sheet: target
                .sheet
                .map_or_else(|| current.to_owned(), |sheet| sheet.to_uppercase()),
            rows: target.rows,
            columns: target.columns,
        }
    }

    fn intersects(&self, cells: &ChangedCells, remaining: &mut usize) -> bool {
        cells.get(&self.sheet).is_some_and(|entries| {
            entries
                .range(
                    (*self.rows.start(), *self.columns.start())
                        ..=(*self.rows.end(), *self.columns.end()),
                )
                .any(|(_, column)| {
                    if *remaining == 0 {
                        // Insufficient budget to prove this cache is unaffected.
                        return true;
                    }
                    *remaining -= 1;
                    self.columns.contains(column)
                })
        })
    }
}

struct FormulaCache {
    sheet: String,
    address: (usize, usize),
    span: Option<Range<usize>>,
    dependencies: Vec<Dependency>,
    unknown_dependencies: bool,
}

struct Sheet<'a> {
    info: &'a Value,
    document: roxmltree::Document<'a>,
    hidden_rows: BTreeSet<usize>,
    hidden_columns: BTreeSet<usize>,
    default_hidden: bool,
}

impl Sheet<'_> {
    fn visible(&self, rows: RangeInclusive<usize>, columns: RangeInclusive<usize>) -> bool {
        self.info["hidden"] == false
            && !self.default_hidden
            && self.hidden_rows.range(rows).next().is_none()
            && self.hidden_columns.range(columns).next().is_none()
    }
}

pub(in crate::restore::worksheet) fn mentions_indirect(text: &str) -> bool {
    mentions_function(text, b"INDIRECT")
}

fn mentions_function(text: &str, name: &[u8]) -> bool {
    text.as_bytes()
        .windows(name.len())
        .any(|word| word.eq_ignore_ascii_case(name))
}

pub(super) fn validate<'a, R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    sources: impl IntoIterator<Item = (&'a Value, &'a str)>,
    changed: &Inputs,
) -> Result<Validation, Error> {
    let mut sheets = BTreeMap::new();
    let mut uses = Vec::new();
    let mut formulas = Vec::new();
    let mut inputs = Inputs::new();
    for (info, xml) in sources {
        cancellation::checkpoint()?;
        let name = info["name"]
            .as_str()
            .ok_or_else(unsupported)?
            .to_uppercase();
        let document = parse_xml(xml)?;
        let root = document.root_element();
        let data = super::super::only_sheet_data(root)?;
        let default_hidden = optional_child(root, "sheetFormatPr")?
            .map(|node| xml_flag(node.attribute("zeroHeight")))
            .transpose()?
            .flatten()
            .unwrap_or(false);
        let mut hidden_rows = BTreeSet::new();
        let mut hidden_columns = BTreeSet::new();
        for col in optional_child(root, "cols")?
            .into_iter()
            .flat_map(|node| node.children().filter(Node::is_element))
        {
            if xml_flag(col.attribute("hidden"))? == Some(true) {
                let start = col
                    .attribute("min")
                    .and_then(|value| unsigned(value, COLUMNS))
                    .ok_or_else(unsupported)?;
                let end = col
                    .attribute("max")
                    .and_then(|value| unsigned(value, COLUMNS))
                    .ok_or_else(unsupported)?;
                hidden_columns.extend(start..=end);
            }
        }
        for row in data.children().filter(Node::is_element) {
            cancellation::checkpoint()?;
            if xml_flag(row.attribute("hidden"))? == Some(true) {
                hidden_rows.insert(
                    row.attribute("r")
                        .and_then(|value| unsigned(value, ROWS))
                        .ok_or_else(unsupported)?,
                );
            }
            for cell in row.children().filter(Node::is_element) {
                let Some(text) = optional_child(cell, "f")?.and_then(|formula| formula.text())
                else {
                    continue;
                };
                let indirect = mentions_indirect(text);
                if !indirect && changed.is_empty() {
                    continue;
                }
                let mut unknown_dependencies = false;
                let references = expression::references(
                    text,
                    Some("VerifiedTable"),
                    |_| true,
                    |_, _, _| {
                        unknown_dependencies = true;
                        true
                    },
                );
                if indirect && references.is_none() {
                    return Err(unverified_indirect());
                }
                unknown_dependencies |= references.is_none();
                let references = references.unwrap_or_default();
                let cache = if changed.is_empty() {
                    None
                } else {
                    let address = parse_coord(cell.attribute("r").ok_or_else(unsupported)?)?;
                    let mut dependencies = Vec::new();
                    // The ordinary reference spans do not capture OFFSET's return
                    // rectangle or the interior of a range with computed endpoints.
                    unknown_dependencies |= mentions_function(text, b"OFFSET")
                        || text.match_indices(':').any(|(index, _)| {
                            !references
                                .iter()
                                .any(|reference| reference.whole.contains(&index))
                        });
                    for reference in references
                        .iter()
                        .filter(|reference| !reference.reads_reference_text)
                    {
                        if let Some(target) =
                            expression::text_target(&text[reference.whole.clone()], |_| true)
                        {
                            dependencies.push(Dependency::from_target(&name, target));
                        } else {
                            unknown_dependencies = true;
                        }
                    }
                    if indirect {
                        let calls = text
                            .as_bytes()
                            .windows(8)
                            .filter(|word| word.eq_ignore_ascii_case(b"INDIRECT"))
                            .count();
                        unknown_dependencies |= calls
                            != references
                                .iter()
                                .filter(|reference| reference.reads_reference_text)
                                .count();
                    }
                    let index = formulas.len();
                    formulas.push(FormulaCache {
                        sheet: name.clone(),
                        address,
                        span: optional_child(cell, "v")?.map(|node| node.range()),
                        dependencies,
                        unknown_dependencies,
                    });
                    Some(index)
                };
                for reference in references
                    .into_iter()
                    .filter(|reference| reference.reads_reference_text)
                {
                    if uses.len() == MAX_PRECEDENTS {
                        return Err(unverified_indirect());
                    }
                    let precedent_sheet = reference.name.as_deref().unwrap_or(&name).to_uppercase();
                    let address = text[reference.first].replace('$', "").to_ascii_uppercase();
                    let precedent = (precedent_sheet, address);
                    inputs
                        .entry(precedent.0.clone())
                        .or_default()
                        .insert(precedent.1.clone());
                    uses.push((name.clone(), precedent, cache));
                }
            }
        }
        sheets.insert(
            name,
            Sheet {
                info,
                document,
                hidden_rows,
                hidden_columns,
                default_hidden,
            },
        );
    }

    let mut cached = BTreeMap::<String, Vec<Range<usize>>>::new();
    let mut strings = None;
    let mut values = BTreeMap::new();
    for (name, sheet) in &sheets {
        let Some(addresses) = inputs.get(name) else {
            continue;
        };
        let data = super::super::only_sheet_data(sheet.document.root_element())?;
        for row in data.children().filter(Node::is_element) {
            cancellation::checkpoint()?;
            for cell in row.children().filter(Node::is_element) {
                let address = cell.attribute("r").ok_or_else(unsupported)?;
                if !addresses.contains(address) {
                    continue;
                }
                let (row, column) = parse_coord(address)?;
                if !sheet.visible(row..=row, column..=column) {
                    return Err(unverified_indirect());
                }
                if cell.attribute("t") == Some("s") && strings.is_none() {
                    strings = shared::load(archive)?;
                }
                let text = plain_text(cell, strings.as_ref())?;
                values.insert((name.clone(), address.to_owned()), text.to_owned());
            }
        }
    }

    for (current, input, cache) in uses {
        cancellation::checkpoint()?;
        let text = values.get(&input).ok_or_else(unverified_indirect)?;
        let target =
            expression::text_target(text, |name| sheets.contains_key(&name.to_uppercase()))
                .ok_or_else(unverified_indirect)?;
        let dependency = Dependency::from_target(&current, target);
        let target_sheet = sheets
            .get(&dependency.sheet)
            .ok_or_else(unverified_indirect)?;
        if !target_sheet.visible(dependency.rows.clone(), dependency.columns.clone()) {
            return Err(unverified_indirect());
        }
        if let Some(index) = cache {
            let (row, column) = parse_coord(&input.1)?;
            formulas[index].dependencies.push(Dependency {
                sheet: input.0,
                rows: row..=row,
                columns: column..=column,
            });
            formulas[index].dependencies.push(dependency);
        }
    }
    collect_stale_caches(formulas, changed, &sheets, &mut cached)?;
    for spans in cached.values_mut() {
        spans.sort_unstable_by_key(|span| span.start);
        spans.dedup();
    }
    Ok(Validation { inputs, cached })
}

fn collect_stale_caches(
    mut pending: Vec<FormulaCache>,
    changed: &Inputs,
    sheets: &BTreeMap<String, Sheet<'_>>,
    cached: &mut BTreeMap<String, Vec<Range<usize>>>,
) -> Result<(), Error> {
    let mut dirty = ChangedCells::new();
    for (sheet, addresses) in changed {
        let cells = dirty.entry(sheet.clone()).or_default();
        for address in addresses {
            cells.insert(parse_coord(address)?);
        }
    }
    let mut add = |formula: FormulaCache| -> Result<(), Error> {
        if let Some(span) = formula.span {
            let part = sheets[&formula.sheet].info["part"]
                .as_str()
                .ok_or_else(unsupported)?;
            cached.entry(part.to_owned()).or_default().push(span);
        }
        Ok(())
    };
    pending.retain(|formula| formula.unknown_dependencies || !formula.dependencies.is_empty());
    let mut remaining = MAX_CACHE_COORDINATE_CHECKS;
    for _ in 0..MAX_CACHE_PASSES {
        let mut next = Vec::new();
        let previous_count = pending.len();
        for formula in pending {
            cancellation::checkpoint()?;
            if formula.unknown_dependencies
                || formula
                    .dependencies
                    .iter()
                    .any(|dependency| dependency.intersects(&dirty, &mut remaining))
            {
                dirty
                    .entry(formula.sheet.clone())
                    .or_default()
                    .insert(formula.address);
                add(formula)?;
            } else {
                next.push(formula);
            }
        }
        if next.len() == previous_count || next.is_empty() {
            return Ok(());
        }
        pending = next;
    }
    // A deep dependency chain still needs correct results after recalculation.
    for formula in pending {
        cancellation::checkpoint()?;
        add(formula)?;
    }
    Ok(())
}

fn plain_text<'a>(
    cell: Node<'a, '_>,
    strings: Option<&'a shared::Table>,
) -> Result<&'a str, Error> {
    let text = if cell.attribute("t") == Some("inlineStr") {
        let inline = super::super::only_element(cell, "is")?;
        let text = super::super::only_element(inline, "t")?;
        if text.children().count() != 1 {
            return Err(unverified_indirect());
        }
        text.text().ok_or_else(unverified_indirect)?
    } else if cell.attribute("t") == Some("s") {
        let value = super::super::only_element(cell, "v")?;
        let raw = value.text().ok_or_else(unverified_indirect)?;
        if value.children().count() != 1 || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(unverified_indirect());
        }
        let index = raw.parse::<usize>().map_err(|_| unverified_indirect())?;
        strings
            .and_then(|table| table.entries.get(index))
            .and_then(Option::as_ref)
            .filter(|entry| entry.rich.is_none())
            .map(|entry| entry.text.as_str())
            .ok_or_else(unverified_indirect)?
    } else {
        return Err(unverified_indirect());
    };
    if text.len() > expression::MAX_INDIRECT_TEXT || !shared::valid_text(text) {
        return Err(unverified_indirect());
    }
    Ok(text)
}

fn unverified_indirect() -> Error {
    Error::Unsupported(
        "Excel INDIRECT requires a visible cell containing a verified internal A1 reference.",
    )
}
