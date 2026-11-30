use super::*;

const MAX_MERGES: usize = 1024;
const MAX_IGNORED_ERROR_RANGES: usize = 1024;
const MAX_COVERAGE_CHECKS: usize = 2_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Rectangle {
    pub top: usize,
    pub left: usize,
    pub bottom: usize,
    pub right: usize,
}

impl Rectangle {
    pub fn parse(value: &str) -> Result<Self, Error> {
        let (start, end) = value.split_once(':').unwrap_or((value, value));
        let (top, left) = parse_coord(start)?;
        let (bottom, right) = parse_coord(end)?;
        (top <= bottom && left <= right)
            .then_some(Self {
                top,
                left,
                bottom,
                right,
            })
            .ok_or_else(unsupported)
    }

    pub fn overlaps(self, other: Self) -> bool {
        self.top <= other.bottom
            && other.top <= self.bottom
            && self.left <= other.right
            && other.left <= self.right
    }

    pub fn single(self) -> bool {
        self.top == self.bottom && self.left == self.right
    }

    pub fn format(self) -> String {
        let first = cell_address(self.top - 1, self.left - 1);
        if self.single() {
            first
        } else {
            format!("{first}:{}", cell_address(self.bottom - 1, self.right - 1))
        }
    }

    pub fn shift(self, operations: &[Operation]) -> Result<Option<Self>, Error> {
        let Some((top, bottom)) = transformed(self.top, self.bottom, Axis::Row, operations)? else {
            return Ok(None);
        };
        let Some((left, right)) = transformed(self.left, self.right, Axis::Column, operations)?
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            top,
            left,
            bottom,
            right,
        }))
    }
}

type Merges<'a, 'i> = (Node<'a, 'i>, Vec<(Node<'a, 'i>, Rectangle)>);

type CalculatedErrors<'a, 'i> = (Node<'a, 'i>, Vec<(Node<'a, 'i>, Vec<Rectangle>)>);

pub(super) fn calculated_error_areas<'a, 'i>(
    root: Node<'a, 'i>,
) -> Result<Option<CalculatedErrors<'a, 'i>>, Error> {
    let Some(container) = optional_child(root, "ignoredErrors")? else {
        return Ok(None);
    };
    if container.attributes().len() != 0 {
        return Err(unsupported());
    }
    let mut remaining = MAX_IGNORED_ERROR_RANGES;
    let mut errors = Vec::new();
    for node in container.children().filter(Node::is_element) {
        if !same_ns(container, node, &["ignoredError"])
            || node.attributes().len() != 2
            || xml_flag(node.attribute("calculatedColumn"))? != Some(true)
            || node.children().any(|child| {
                child.is_element() || child.text().is_some_and(|text| !text.trim().is_empty())
            })
        {
            return Err(unsupported());
        }
        let references = node.attribute("sqref").ok_or_else(unsupported)?;
        let rectangles = references
            .split_ascii_whitespace()
            .map(|value| {
                remaining = remaining.checked_sub(1).ok_or_else(unsupported)?;
                Rectangle::parse(value)
            })
            .collect::<Result<Vec<_>, _>>()?;
        if rectangles.is_empty() {
            return Err(unsupported());
        }
        errors.push((node, rectangles));
    }
    if errors.is_empty() {
        return Err(unsupported());
    }
    Ok(Some((container, errors)))
}

pub(super) fn patch_calculated_errors(
    root: Node<'_, '_>,
    operations: &[Operation],
    replacements: &mut Vec<(Range<usize>, String)>,
) -> Result<(), Error> {
    let Some((container, errors)) = calculated_error_areas(root)? else {
        return Ok(());
    };
    let mut changes = Vec::new();
    let mut retained = false;
    for (node, rectangles) in errors {
        let reference = node.attribute_node("sqref").ok_or_else(unsupported)?;
        let mut shifted = Vec::new();
        for rectangle in rectangles {
            if let Some(rectangle) = rectangle.shift(operations)? {
                shifted.push(rectangle.format());
            }
        }
        if shifted.is_empty() {
            changes.push((node.range(), String::new()));
        } else {
            retained = true;
            replace_if_changed(&mut changes, reference, shifted.join(" "));
        }
    }
    if retained {
        replacements.extend(changes);
    } else {
        replacements.push((container.range(), String::new()));
    }
    Ok(())
}

pub(super) fn merged_areas<'a, 'i>(
    root: Node<'a, 'i>,
    data: Node<'a, 'i>,
) -> Result<Option<Merges<'a, 'i>>, Error> {
    let Some(merges) = optional_child(root, "mergeCells")? else {
        return Ok(None);
    };
    let mut areas: Vec<(_, Rectangle)> = Vec::new();
    if merges
        .attributes()
        .any(|attribute| attribute.namespace().is_some() || attribute.name() != "count")
    {
        return Err(unsupported());
    }
    for cell in merges.children().filter(Node::is_element) {
        if !same_ns(merges, cell, &["mergeCell"])
            || cell.attributes().len() != 1
            || cell.children().any(|child| {
                child.is_element() || child.text().is_some_and(|text| !text.trim().is_empty())
            })
            || areas.len() == MAX_MERGES
        {
            return Err(unsupported());
        }
        let area = Rectangle::parse(cell.attribute("ref").ok_or_else(unsupported)?)?;
        if area.single() || areas.iter().any(|(_, other)| area.overlaps(*other)) {
            return Err(unsupported());
        }
        areas.push((cell, area));
    }
    if areas.is_empty()
        || merges
            .attribute("count")
            .is_some_and(|count| count.parse::<usize>().ok() != Some(areas.len()))
    {
        return Err(unsupported());
    }
    let values = data
        .children()
        .filter(|&row| ss(row, "row"))
        .flat_map(|row| row.children().filter(|&cell| ss(cell, "c")))
        .filter(|cell| cell.children().any(|node| node.is_element()))
        .map(|cell| parse_coord(cell.attribute("r").ok_or_else(unsupported)?))
        .collect::<Result<BTreeSet<_>, _>>()?;
    let mut checks = MAX_COVERAGE_CHECKS;
    for (_, area) in &areas {
        for &(row, col) in values.range((area.top, 0)..=(area.bottom, COLUMNS)) {
            checks = checks.checked_sub(1).ok_or_else(unsupported)?;
            if (area.left..=area.right).contains(&col) && (row, col) != (area.top, area.left) {
                return Err(unsupported());
            }
        }
    }
    Ok(Some((merges, areas)))
}

pub(super) fn patch_merges(
    root: Node<'_, '_>,
    data: Node<'_, '_>,
    operations: &[Operation],
    replacements: &mut Vec<(Range<usize>, String)>,
) -> Result<(), Error> {
    let Some((container, areas)) = merged_areas(root, data)? else {
        return Ok(());
    };
    let mut retained = 0;
    let mut changes = Vec::new();
    for (node, area) in areas {
        let Some(shifted) = area.shift(operations)? else {
            changes.push((node.range(), String::new()));
            continue;
        };
        // A surviving merge may not lose the cell owning its displayed value.
        if !retains(&cell_address(area.top - 1, area.left - 1), operations)? {
            return Err(Error::Unsupported(
                "An Excel structural edit would remove a surviving merged cell's anchor.",
            ));
        }
        if shifted.single() {
            changes.push((node.range(), String::new()));
        } else {
            retained += 1;
            let reference = node.attribute_node("ref").ok_or_else(unsupported)?;
            replace_if_changed(&mut changes, reference, shifted.format());
        }
    }
    if retained == 0 {
        replacements.push((container.range(), String::new()));
    } else {
        if let Some(count) = container.attribute_node("count") {
            replace_if_changed(&mut changes, count, retained.to_string());
        }
        replacements.extend(changes);
    }
    Ok(())
}
