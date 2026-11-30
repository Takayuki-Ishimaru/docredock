use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use crate::sheet_layout::{numeric_sections, supports_visible_custom_format};

use super::{child, has_blank_number_format_section, is_el, BoxError, Node, S_NS};

#[path = "sheet_blank_format.rs"]
mod format;
#[path = "sheet_number_format_inheritance.rs"]
mod inheritance;

const UNSUPPORTED: &str = "Cannot resolve custom formats that can hide cell values.";

#[derive(Clone)]
struct Mask {
    numeric: [bool; 3],
    text: Option<Arc<str>>,
}

#[derive(Default)]
pub(crate) struct SheetMasks(Vec<CellFormat>);

struct CellFormat {
    number_format: u32,
    mask: Option<Mask>,
}

impl SheetMasks {
    pub(crate) fn read(root: Node<'_, '_>) -> Result<Self, BoxError> {
        let mut masks = HashMap::new();
        let num_fmts = child(&root, S_NS, "numFmts");
        for node in root
            .descendants()
            .filter(|node| is_el(node, S_NS, "numFmt"))
        {
            let Some(code) = node.attribute("formatCode") else {
                continue;
            };
            let Some(sections) = format::parse(code) else {
                if has_blank_number_format_section(code) || format::replaces_text(code) {
                    return Err(UNSUPPORTED.into());
                }
                continue;
            };
            // Optional digits in a section such as "#" could hide a zero.
            let display_code = numeric_code(sections);
            if numeric_sections::parse(&display_code).is_none() {
                return Err(UNSUPPORTED.into());
            }
            let id = format_id(&node)?;
            if node.parent() != num_fmts || id < 164 || masks.contains_key(&id) {
                return Err(UNSUPPORTED.into());
            }
            masks.insert(
                id,
                Mask {
                    numeric: sections.numeric.map(|section| section.is_none()),
                    text: match sections.text {
                        format::TextSection::Original => None,
                        format::TextSection::Blank => Some(Arc::from("")),
                        format::TextSection::Literal(text) => Some(Arc::from(text)),
                    },
                },
            );
        }
        if masks.is_empty() {
            return Ok(Self::default());
        }
        let mut definitions = HashMap::new();
        for node in root
            .descendants()
            .filter(|node| node.has_tag_name("numFmt"))
        {
            if node.parent() != num_fmts || !is_el(&node, S_NS, "numFmt") {
                return Err(UNSUPPORTED.into());
            }
            let code = node.attribute("formatCode").ok_or(UNSUPPORTED)?;
            if definitions.insert(format_id(&node)?, code).is_some() {
                return Err(UNSUPPORTED.into());
            }
        }
        let mut cell_formats = Vec::new();
        let mut base_formats = Vec::new();
        let mut base_can_hide = false;
        let mut checked = HashSet::new();
        for tag in ["numFmts", "cellStyleXfs", "cellXfs"] {
            let mut parts = root.children().filter(|node| is_el(node, S_NS, tag));
            let part = parts.next();
            if parts.next().is_some() {
                return Err(UNSUPPORTED.into());
            }
            if tag == "numFmts" {
                continue;
            }
            for xf in part
                .into_iter()
                .flat_map(|part| part.children())
                .filter(Node::is_element)
            {
                if !is_el(&xf, S_NS, "xf") {
                    return Err(UNSUPPORTED.into());
                }
                let direct = xf
                    .attribute("numFmtId")
                    .map(str::parse::<u32>)
                    .transpose()?;
                let id = direct.unwrap_or(0);
                if !masks.contains_key(&id) && checked.insert(id) {
                    let visible = match definitions.get(&id) {
                        Some(code) => supports_visible_custom_format(id, code),
                        None => id < 164,
                    };
                    if !visible {
                        return Err(UNSUPPORTED.into());
                    }
                }
                let application = match xf.attribute("applyNumberFormat").map(str::trim) {
                    None => None,
                    Some("0" | "false") => Some(false),
                    Some("1" | "true") => Some(true),
                    _ => return Err(UNSUPPORTED.into()),
                };
                if tag == "cellStyleXfs" {
                    if xf.attribute("xfId").is_some() {
                        return Err(UNSUPPORTED.into());
                    }
                    let active = application != Some(false);
                    base_can_hide |= active && masks.contains_key(&id);
                    base_formats.push(active.then_some(id));
                    continue;
                }
                let base = match xf.attribute("xfId") {
                    Some(value) => *base_formats
                        .get(value.trim().parse::<usize>()?)
                        .ok_or(UNSUPPORTED)?,
                    // Without a reference, only a direct override can rule out
                    // a named style that conceals the stored value.
                    None if base_can_hide && application != Some(true) => {
                        return Err(UNSUPPORTED.into());
                    }
                    None => None,
                };
                let number_format =
                    inheritance::resolve(direct, application, base, |id| masks.contains_key(&id))
                        .ok_or(UNSUPPORTED)?;
                cell_formats.push(CellFormat {
                    number_format,
                    mask: masks.get(&number_format).cloned(),
                });
            }
        }
        if cell_formats.is_empty() {
            return Err(UNSUPPORTED.into());
        }
        Ok(Self(cell_formats))
    }

    pub(crate) fn is_active(&self) -> bool {
        !self.0.is_empty()
    }

    pub(crate) fn number_format(&self, style: usize) -> Option<u32> {
        self.0.get(style).map(|format| format.number_format)
    }

    pub(crate) fn check_worksheet(&self, root: Node<'_, '_>) -> Result<(), BoxError> {
        if !self.is_active() {
            return Ok(());
        }
        for (part, name, attr) in [("sheetData", "row", "s"), ("cols", "col", "style")] {
            for style in root
                .children()
                .filter(|node| is_el(node, S_NS, part))
                .flat_map(|node| node.children())
                .filter(|node| is_el(node, S_NS, name))
                .filter_map(|node| node.attribute(attr))
            {
                if self.0[0].mask.is_some() || self.lookup(Some(style))?.is_some() {
                    return Err(UNSUPPORTED.into());
                }
            }
        }
        Ok(())
    }

    pub(crate) fn replacement(&self, cell: &Node<'_, '_>) -> Result<Option<&str>, BoxError> {
        if !self.is_active() {
            return Ok(None);
        }
        let Some(mask) = self.lookup(cell.attribute("s"))? else {
            return Ok(None);
        };
        let kind = cell.attribute("t").unwrap_or("n");
        match kind {
            "s" | "str" | "inlineStr" => {
                let part = if kind == "inlineStr" { "is" } else { "v" };
                Ok(mask.text.as_deref().map(|text| {
                    if child(cell, S_NS, part).is_some() {
                        text
                    } else {
                        ""
                    }
                }))
            }
            "e" => Ok(None),
            "n" if mask.numeric == [true; 3] => Ok(Some("")),
            "n" if mask.numeric == [false; 3] => Ok(None),
            "n" => {
                let Some(value) = child(cell, S_NS, "v") else {
                    return Ok(None);
                };
                let mut children = value.children();
                let Some(text) = children.next() else {
                    return Ok(None);
                };
                if !text.is_text() || children.next().is_some() {
                    return Err(UNSUPPORTED.into());
                }
                let raw = text.text().unwrap_or("").trim();
                if raw.is_empty() {
                    return Ok(None);
                }
                let number = raw
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite())
                    .ok_or(UNSUPPORTED)?;
                let sign = if number > 0.0 {
                    0
                } else if number < 0.0 {
                    1
                } else {
                    2
                };
                Ok(mask.numeric[sign].then_some(""))
            }
            _ => Err(UNSUPPORTED.into()),
        }
    }

    fn lookup(&self, style: Option<&str>) -> Result<Option<&Mask>, BoxError> {
        let index = style
            .map(|s| s.trim().parse::<usize>())
            .transpose()?
            .unwrap_or(0);
        self.0
            .get(index)
            .map(|format| format.mask.as_ref())
            .ok_or_else(|| UNSUPPORTED.into())
    }
}

fn format_id(node: &Node<'_, '_>) -> Result<u32, BoxError> {
    node.attribute("numFmtId")
        .and_then(|id| id.parse().ok())
        .ok_or_else(|| UNSUPPORTED.into())
}

pub(crate) fn numeric_display_code(code: &str) -> Option<String> {
    format::parse(code).map(numeric_code)
}

fn numeric_code(sections: format::BlankSections<'_>) -> String {
    sections
        .numeric
        .map(|section| section.unwrap_or("0"))
        .join(";")
}
