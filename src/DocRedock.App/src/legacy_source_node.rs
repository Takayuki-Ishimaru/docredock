use crate::{model::BoxError, office, open_office, source, Error, Format};
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek};

const WORD_MAIN: &str = "word/document.xml";
const WORD_ID_NS: &str = "http://schemas.microsoft.com/office/word/2010/wordml";
const NODE_LIMIT: u32 = 200_000;
const PART_LIMIT: u64 = 12 * 1024 * 1024;
const WORKBOOK_LIMIT: u64 = 64 * 1024 * 1024;
const PRESENTATION_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/presentationml/2006/main",
    "http://purl.oclc.org/ooxml/presentationml/main",
];
const DRAWING_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/drawingml/2006/main",
    "http://purl.oclc.org/ooxml/drawingml/main",
];

pub(crate) fn read(
    bytes: &[u8],
    id: &str,
    offset: usize,
    max_chars: usize,
) -> Result<source::Source, Error> {
    if id.len() != 18 || !id.as_bytes()[2..].iter().all(u8::is_ascii_alphanumeric) {
        return Err(Error::InvalidInput("The source node ID is invalid."));
    }
    let (mut archive, format) = open_office(bytes)?;
    let mut remaining = WORKBOOK_LIMIT;
    let result = match format {
        Format::Docx => {
            let xml = xml_part(&mut archive, WORD_MAIN, &mut remaining)?;
            let doc = parse(&xml)?;
            let matches = doc.descendants().filter(|node| {
                matches!(
                    node.tag_name().namespace(),
                    Some(
                        "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
                            | "http://purl.oclc.org/ooxml/wordprocessingml/main"
                    )
                ) && node.has_tag_name("p")
                    && node
                        .attribute((WORD_ID_NS, "paraId"))
                        .is_some_and(|value| word_id(value).eq_ignore_ascii_case(id))
            });
            unique(matches)?
                .map(|node| {
                    let name = node.attribute((WORD_ID_NS, "paraId")).unwrap();
                    node_result(
                        id,
                        WORD_MAIN,
                        &xml,
                        node,
                        offset,
                        max_chars,
                        json!({"kind":"w14_para_id","value":name}),
                    )
                })
                .transpose()?
        }
        Format::Xlsx => {
            let sheets =
                office::source_sheet_names(archive.clone()).map_err(Error::InvalidDocument)?;
            let sheets = sheets
                .as_array()
                .ok_or_else(|| invalid("Invalid sheet inventory."))?;
            let mut result = None;
            for sheet in sheets {
                let name = sheet["name"]
                    .as_str()
                    .ok_or_else(|| invalid("Worksheet name is unavailable."))?;
                let part = sheet["part"]
                    .as_str()
                    .ok_or_else(|| invalid("Worksheet part is unavailable."))?;
                let xml = xml_part(&mut archive, part, &mut remaining)?;
                let doc = parse(&xml)?;
                let matches = doc.descendants().filter(|node| {
                    matches!(
                        node.tag_name().namespace(),
                        Some(
                            "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
                                | "http://purl.oclc.org/ooxml/spreadsheetml/main"
                        )
                    ) && node.has_tag_name("c")
                        && node
                            .attribute("r")
                            .is_some_and(|address| cell_id(name, address).eq_ignore_ascii_case(id))
                });
                if let Some(node) = unique(matches)? {
                    if result.is_some() {
                        return Err(invalid("The node ID matches multiple source entries."));
                    }
                    let address = node.attribute("r").unwrap();
                    let anchor = json!({"kind":"cell_address","value":address,"sheet":name});
                    result = Some(node_result(
                        id, part, &xml, node, offset, max_chars, anchor,
                    )?);
                }
            }
            result
        }
        Format::Pptx => {
            let slides = office::source_slides(archive.clone()).map_err(Error::InvalidDocument)?;
            let mut result = None;
            for (index, part) in slides.iter().enumerate() {
                let slide = index + 1;
                let xml = xml_part(&mut archive, part, &mut remaining)?;
                let doc = parse(&xml)?;
                let matches = doc.descendants().filter(|shape| {
                    shape_id(*shape).is_some_and(|shape_id| {
                        short_id(&format!("slide{slide}:{shape_id}")).eq_ignore_ascii_case(id)
                    })
                });
                if let Some(shape) = unique(matches)? {
                    if result.is_some() {
                        return Err(invalid("The node ID matches multiple source entries."));
                    }
                    let shape_id = shape_id(shape).unwrap();
                    let anchor = json!({"kind":"shape_id","value":shape_id,"slide":slide});
                    result = Some(node_result(
                        id, part, &xml, shape, offset, max_chars, anchor,
                    )?);
                }
            }
            result
        }
        _ => {
            return Err(Error::Unsupported(
                "This format has no compatible source node index.",
            ))
        }
    };
    let mut result = result.ok_or(Error::InvalidInput(
        "The node ID was not found in this document.",
    ))?;
    result.data["format"] = json!(format.as_str());
    Ok(result)
}

fn word_id(para_id: &str) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let hash = Sha256::digest(format!(
        "docx\x1fDocx\x1f/{WORD_MAIN}\x1fw14_para_id:{para_id}"
    ));
    let mut id = String::from("n_");
    for bit in (0..80).step_by(5) {
        let bytes = u16::from_be_bytes([hash[bit / 8], hash[bit / 8 + 1]]);
        id.push(ALPHABET[((bytes >> (11 - bit % 8)) & 31) as usize] as char);
    }
    id
}

fn cell_id(sheet: &str, address: &str) -> String {
    short_id(&format!("{sheet}!{address}"))
}

fn short_id(value: &str) -> String {
    use std::fmt::Write as _;
    let mut id = String::from("n_");
    let hash = Sha256::digest(value);
    for byte in &hash[..8] {
        write!(id, "{byte:02x}").expect("writing to a string succeeds");
    }
    id
}

fn shape_id<'a, 'i>(shape: Node<'a, 'i>) -> Option<&'a str> {
    if !shape
        .tag_name()
        .namespace()
        .is_some_and(|ns| PRESENTATION_NS.contains(&ns))
    {
        return None;
    }
    let properties = match shape.tag_name().name() {
        "sp" => "nvSpPr",
        "pic" => "nvPicPr",
        "cxnSp" => "nvCxnSpPr",
        "graphicFrame" => "nvGraphicFramePr",
        _ => return None,
    };
    presentation_child(presentation_child(shape, properties)?, "cNvPr")?.attribute("id")
}

fn presentation_child<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|child| {
        child.has_tag_name(name) && child.tag_name().namespace() == node.tag_name().namespace()
    })
}

fn parse(xml: &str) -> Result<Document<'_>, Error> {
    Document::parse_with_options(
        xml,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: NODE_LIMIT,
            ..Default::default()
        },
    )
    .map_err(|error| invalid(error))
}

fn unique<'a, 'i>(
    mut matches: impl Iterator<Item = Node<'a, 'i>>,
) -> Result<Option<Node<'a, 'i>>, Error> {
    let found = matches.next();
    if matches.next().is_some() {
        return Err(invalid("The node ID matches multiple source entries."));
    }
    Ok(found)
}

fn xml_part<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    name: &str,
    remaining: &mut u64,
) -> Result<String, Error> {
    let part = archive.by_name(name).map_err(invalid)?;
    if !part.is_file() || part.is_symlink() || part.encrypted() {
        return Err(invalid("The source node part is not a regular XML entry."));
    }
    let limit = PART_LIMIT.min(*remaining);
    if part.size() > limit {
        return Err(invalid("The source node scan exceeded its XML size limit."));
    }
    let mut xml = String::new();
    part.take(limit + 1).read_to_string(&mut xml)?;
    *remaining = remaining
        .checked_sub(xml.len() as u64)
        .filter(|_| xml.len() as u64 <= limit)
        .ok_or_else(|| invalid("The source node scan exceeded its XML size limit."))?;
    Ok(xml)
}

fn node_result(
    id: &str,
    part: &str,
    xml: &str,
    node: Node,
    offset: usize,
    max_chars: usize,
    anchor: Value,
) -> Result<source::Source, Error> {
    let range = node.range();
    let (text, next) = source::window(&xml[range.clone()], offset, max_chars)?;
    let mut value = json!({
        "kind": "node", "node_id": id, "part_uri": format!("/{part}"), "locator": anchor,
        "raw_xml": text, "content": text, "start_byte": range.start, "end_byte": range.end,
        "offset": offset, "next_offset": next, "total_chars": xml[range].encode_utf16().count(),
    });
    if value["locator"]["kind"] == "shape_id" {
        let mut preview = String::new();
        for child in node.descendants().filter(|child| {
            child
                .tag_name()
                .namespace()
                .is_some_and(|ns| DRAWING_NS.contains(&ns))
        }) {
            match child.tag_name().name() {
                "p" if !preview.is_empty() => preview.push('\n'),
                "t" => preview.push_str(child.text().unwrap_or_default()),
                _ => (),
            }
        }
        let (preview, end) = source::window(&preview, 0, max_chars)?;
        value["node"] = json!({
            "id": id, "kind": "shape", "text": preview, "text_truncated": end.is_some(),
            "anchor_format": "pptx", "anchor_part_uri": format!("/{part}"),
            "locators": [{"key":"shape_id","value":value["locator"]["value"]}],
        });
    }
    Ok(source::Source {
        data: value,
        image: None,
    })
}

fn invalid(error: impl std::fmt::Display) -> Error {
    Error::InvalidDocument(BoxError::from(error.to_string()))
}
