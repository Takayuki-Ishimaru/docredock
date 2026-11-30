use std::{fmt::Write as _, ops::Range};

use roxmltree::Node;
use serde_json::{json, Value};

use crate::{render, restore::plain_word_projection_line, Block, Document, Error, Format};

use super::{
    append_json_line, digest, invalid, sheets, slides,
    source_index::{options, Index, WordSource},
};

const WORD_FILE: &str = "/word/document.xml";
const WORD_NS: &[&str] = &[
    "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
    "http://purl.oclc.org/ooxml/wordprocessingml/main",
];

pub(super) struct Projected {
    pub markdown: String,
    pub graph: Value,
    pub map: Vec<u8>,
    pub anchors: Vec<u8>,
    pub slices: Option<Vec<u8>>,
    pub is_empty: bool,
    pub editable: bool,
}

struct Anchor {
    bytes: Range<usize>,
    hash: String,
    ordinal: usize,
    line: String,
    structural: bool,
}

pub(super) fn make(
    document: &Document,
    index: Option<&Index>,
    document_id: &str,
    projection_id: &str,
    sidecar: &str,
) -> Result<Projected, Error> {
    let format = document.format.as_str();
    let word = index.and_then(|index| index.word.as_ref());
    let editable_anchors = word.and_then(|source| word_anchors(document, source));
    let mut editable = false;
    let mut markdown = format!(
        "---\ndrmd_schema: 1.0\ndrmd_rules: 1.1\ndocument_id: {document_id}\nsource_format: {format}\n"
    );
    if sidecar.trim() == sidecar {
        writeln!(markdown, "roundtrip_store: {sidecar}").map_err(invalid)?;
    }
    markdown.push_str("content_policy: visible\npreserve_drmd_comments: true\n---\n");
    let mut units = markdown.encode_utf16().count();
    let mut partitions = Vec::with_capacity(document.sections.len());
    let mut projection_map = Vec::new();
    let mut anchor_map = Vec::new();
    let mut slices = Vec::new();
    let mut is_empty = true;
    let mut sheet_vacancies = sheets::VACANCY_LIMIT;
    for (section_no, section) in document.sections.iter().enumerate() {
        let sheet_grid = (|| {
            let name = section.title.as_deref()?;
            let mut matching = index?.sheets.iter().filter(|source| source.name == name);
            let source = matching.next()?;
            if matching.next().is_some() {
                return None;
            }
            sheets::grid(section, source, &mut sheet_vacancies)
        })();
        let slide_anchors = (|| {
            let number = section
                .title
                .as_deref()?
                .strip_prefix("Slide ")?
                .parse::<usize>()
                .ok()?;
            let sources = &index?.slides;
            let position = sources
                .binary_search_by_key(&number, |source| source.number)
                .ok()?;
            slides::anchors(section, &sources[position])
        })();
        let partition_id = format!("part-{:04}", section_no + 1);
        let count = sheet_grid.as_ref().map_or_else(
            || {
                section
                    .blocks
                    .iter()
                    .filter(|block| has_text(block))
                    .count()
            },
            |grid| 1 + grid.cells.len(),
        );
        let offset = markdown.len();
        writeln!(
            markdown,
            "<!--drmd:partition-begin id={partition_id} baseline_nodes={count}-->"
        )
        .map_err(invalid)?;
        if let Some(title) = section.title.as_deref() {
            render::write_heading(&mut markdown, title);
        }
        units += markdown[offset..].encode_utf16().count();
        let mut nodes = Vec::with_capacity(count);
        for (block_no, block) in section.blocks.iter().enumerate() {
            if sheet_grid.is_none() && !has_text(block) {
                continue;
            }
            is_empty = false;
            let id = format!("n_{:04}_{:08}", section_no + 1, block_no + 1);
            let anchor = editable_anchors
                .as_ref()
                .and_then(|items| items.get(block_no))
                .and_then(Option::as_ref)
                .filter(|_| section_no == 0);
            let shape = slide_anchors
                .as_ref()
                .and_then(|items| items.get(block_no))
                .and_then(Option::as_ref);
            let (kind, content) = match block {
                Block::WordBreak(_) => unreachable!("Word break markers have no editable text"),
                Block::Picture(_) => unreachable!("image assets are omitted from source projections"),
                Block::Paragraph(text) => (
                    if shape.is_some() {
                        "shape"
                    } else {
                        "paragraph"
                    },
                    json!({"$kind": "text", "text": text}),
                ),
                Block::Table(rows) => ("table", json!({"$kind": "table", "rows": rows})),
                Block::PptxText(_) | Block::RevisionParagraph(_) | Block::RevisionTable(_) | Block::Diagram(_) => {
                    return Err(Error::InvalidInput(
                        "Round-trip exports require a source projection without revision markup or inferred diagrams.",
                    ));
                }
            };
            let mut node = json!({
                "id": id, "kind": kind, "layer": "body", "order": block_no,
                "editability": "read_only", "content": content, "extensions": {},
                "provenance": [{"evidence":"native"}],
                "source": {"format": format, "locators": [], "original_ordinal": block_no},
            });
            let start;
            if let Some(grid) = sheet_grid.as_ref() {
                editable = true;
                let offset = markdown.len();
                let base_operations = if grid.insert_cells {
                    "replace-cell,insert-cell"
                } else {
                    "replace-cell"
                };
                let mut operations = base_operations.to_owned();
                let constraints = if grid.structural {
                    operations.push_str(",insert-row,delete-row,insert-column,delete-column");
                    node["editability"] = json!("editable_with_constraints");
                    node["source"]["part_uri"] = json!(format!("/{}", grid.part));
                    node["extensions"] = json!({"xlsx_sheet_structure": true, "sheet_name":grid.name, "range":grid.range});
                    append_json_line(
                        &mut anchor_map,
                        &json!({"node_id":id,"source":node["source"]}),
                    )?;
                    "safe-formula,source-structure-v1"
                } else {
                    "safe-formula"
                };
                writeln!(markdown,
                    "<!--drmd:sheet-table range={} source-columns={} source-rows={} editability=cell-grid operations={operations} constraints={constraints}-->",
                    grid.range, grid.columns, grid.row_ids).map_err(invalid)?;
                units += markdown[offset..].encode_utf16().count();
                start = units;
                let offset = markdown.len();
                grid.render(&mut markdown)?;
                units += markdown[offset..].encode_utf16().count();
                let table_id = format!("sheet-table:{partition_id}:{}", grid.range);
                if grid.indirect_workbook {
                    node["extensions"]["verified_indirect_workbook"] = json!(true);
                }
                for (order, cell) in grid.cells.iter().enumerate() {
                    let cell_id = format!("n_{:04}_cell_{}", section_no + 1, cell.address);
                    let source = json!({
                        "format": format, "part_uri": format!("/{}", grid.part),
                        "locators": [{"kind":"cell_address","value":cell.address}],
                    });
                    let mut extensions = cell.extensions.clone();
                    extensions["address"] = json!(cell.address);
                    nodes.push(json!({
                        "id": cell_id, "kind": "cell", "layer": "body", "order": order + 1,
                        "editability": "editable_in_place",
                        "content": {"$kind":"text","text":cell.original},
                        "source":source,"extensions":extensions,"provenance":[{"evidence":"native"}],
                    }));
                    append_json_line(
                        &mut projection_map,
                        &json!({
                            "projection_id": projection_id, "node_id": cell_id, "projection_block_id": table_id,
                            "role":"table_cell", "evidence":"native",
                            "markdown_range": {"start":start, "end":units, "length":units-start},
                        }),
                    )?;
                    append_json_line(
                        &mut anchor_map,
                        &json!({"node_id": cell_id, "source": source}),
                    )?;
                }
            } else if let Some(line) = anchor
                .map(|anchor| anchor.line.as_str())
                .or_else(|| shape.map(|shape| shape.line.as_str()))
            {
                editable = true;
                let operations = if anchor.is_some_and(|anchor| anchor.structural) {
                    "replace-text,explicit-delete"
                } else {
                    "replace-text"
                };
                let offset = markdown.len();
                writeln!(markdown,
                    "<!--drmd:block id={id} kind={kind} editability=text operations={operations} constraints=preserve-kind,preserve-order-->")
                    .map_err(invalid)?;
                units += markdown[offset..].encode_utf16().count();
                start = units;
                writeln!(markdown, "{line}").map_err(invalid)?;
                units += line.encode_utf16().count() + 1;
                if let Some(anchor) = anchor {
                    let raw = json!({
                        "part_uri": WORD_FILE, "kind": "xml_element",
                        "start_offset": anchor.bytes.start, "end_offset": anchor.bytes.end,
                        "sha256": anchor.hash,
                    });
                    append_json_line(&mut slices, &raw)?;
                    node["editability"] = json!("editable_in_place");
                    node["raw_slice"] = raw;
                    node["source"] = json!({
                        "format": format, "part_uri": WORD_FILE, "original_ordinal": anchor.ordinal,
                        "locators": [{"kind":"body_child_ordinal","value":anchor.ordinal.to_string()}],
                    });
                } else if let Some(shape) = shape {
                    let shape_id = shape.id.to_string();
                    node["editability"] = json!("editable_with_constraints");
                    node["source"] = json!({
                        "format": format, "part_uri": format!("/{}", shape.part),
                        "locators": [{"kind":"shape_id","value":shape_id}],
                    });
                    node["extensions"] = json!({
                        "shape_id":shape_id,"hidden_object":false,"hidden_slide":false,
                    });
                }
                append_json_line(
                    &mut anchor_map,
                    &json!({"node_id": id, "source": node["source"]}),
                )?;
            } else {
                let offset = markdown.len();
                start = units;
                render::write_block(&mut markdown, block)?;
                // The final blank line is kept outside the primary projection.
                markdown.pop();
                units += markdown[offset..].encode_utf16().count();
            }
            append_json_line(
                &mut projection_map,
                &json!({
                    "projection_id": projection_id, "node_id": id, "projection_block_id": id,
                    "role":"primary_text", "evidence":"native",
                    "markdown_range": {"start":start, "end":units, "length":units-start},
                }),
            )?;
            nodes.push(node);
            markdown.push('\n');
            units += 1;
            render::check_size(&markdown)?;
        }
        let offset = markdown.len();
        writeln!(
            markdown,
            "<!--drmd:partition-end id={partition_id} baseline_nodes={count}-->"
        )
        .map_err(invalid)?;
        units += markdown[offset..].encode_utf16().count();
        let mut partition = json!({"id":partition_id,"order":section_no,"nodes":nodes});
        if document.format == Format::Docx {
            partition["source_part_uri"] = json!(WORD_FILE);
        } else if let Some(grid) = sheet_grid {
            partition["source_part_uri"] = json!(format!("/{}", grid.part));
        }
        partitions.push(partition);
    }
    if is_empty {
        markdown.push_str("\nNo extractable native text was available. The original document is preserved in the sidecar.\n\n");
    }
    writeln!(
        markdown,
        "<!--drmd:document-end id={document_id} partitions={}-->",
        partitions.len()
    )
    .map_err(invalid)?;
    render::check_size(&markdown)?;
    let mut capabilities = vec![
        "extract.text",
        "preserve.unknown_parts",
        "restore.byte_identical",
    ];
    if editable {
        capabilities.push("restore.text_in_place");
    }
    if !slices.is_empty() {
        capabilities.push("preserve.raw_xml_slice");
    }
    if editable_anchors
        .as_ref()
        .is_some_and(|items| items.iter().flatten().any(|anchor| anchor.structural))
    {
        capabilities.extend(["restore.delete_node", "restore.insert_node"]);
    }
    if partitions.iter().any(|partition| {
        partition["nodes"].as_array().is_some_and(|nodes| {
            nodes
                .iter()
                .any(|node| node["extensions"]["xlsx_sheet_structure"] == true)
        })
    }) {
        capabilities.push("restore.worksheet_structure");
    }
    let graph = json!({
        "schema_version":"1.1","document_id":document_id,"format":format,"partitions":partitions,
        "assets":{},"capabilities":{"values":capabilities},
    });
    Ok(Projected {
        markdown,
        graph,
        map: projection_map,
        anchors: anchor_map,
        slices: (!slices.is_empty()).then_some(slices),
        is_empty,
        editable,
    })
}

fn has_text(block: &Block) -> bool {
    match block {
        Block::WordBreak(_) => false,
        Block::Picture(_) => false,
        Block::Paragraph(text) => !text.trim().is_empty(),
        Block::PptxText(text) => !text.is_blank(),
        Block::Table(rows) => rows.iter().flatten().any(|text| !text.trim().is_empty()),
        Block::RevisionParagraph(_) | Block::RevisionTable(_) | Block::Diagram(_) => true,
    }
}

fn word_anchors(document: &Document, source: &WordSource) -> Option<Vec<Option<Anchor>>> {
    let [section] = document.sections.as_slice() else {
        return None;
    };
    let xml = source.xml.as_str();
    let root = roxmltree::Document::parse_with_options(xml, options()).ok()?;
    let document = root.root_element();
    if !word(document, "document")
        || document
            .descendants()
            .any(|node| word(node, "documentProtection"))
    {
        return None;
    }
    let body = document.children().find(|node| word(*node, "body"))?;
    let mut sections = body.children().filter(|node| word(*node, "sectPr"));
    let structural = source.structural
        && sections.next().is_none_or(|section| {
            sections.next().is_none()
                && body.children().filter(Node::is_element).next_back() == Some(section)
        });
    let mut anchors = Vec::with_capacity(section.blocks.len());
    let mut remaining = section.blocks.iter();
    for (ordinal, paragraph) in body.children().filter(Node::is_element).enumerate() {
        if ["sectPr", "bookmarkStart", "bookmarkEnd"]
            .iter()
            .any(|name| word(paragraph, name))
        {
            continue;
        }
        // Direct tables contribute exactly one block. Other containers can
        // emit a varying number of blocks and leave the anchors unproven.
        if word(paragraph, "tbl") {
            if !matches!(remaining.next(), Some(Block::Table(_))) {
                return None;
            }
            anchors.push(None);
            continue;
        }
        if !word(paragraph, "p") {
            return None;
        }
        let actual = paragraph_text(xml, paragraph)?;
        let Block::Paragraph(visible) = remaining.next()? else {
            return None;
        };
        if actual != *visible {
            return None;
        }
        let bytes = paragraph.range();
        let contains_hidden_run = paragraph
            .children()
            .any(crate::office::explicitly_hidden_word_run);
        anchors.push(plain_word_projection_line(&actual).map(|line| Anchor {
            hash: digest(xml[bytes.clone()].as_bytes()),
            bytes,
            ordinal,
            line,
            structural: structural && !contains_hidden_run,
        }));
    }
    remaining.next().is_none().then_some(anchors)
}

fn paragraph_text(xml: &str, paragraph: Node<'_, '_>) -> Option<String> {
    let mut text = String::new();
    for child in paragraph.children().filter(Node::is_element) {
        if word(child, "pPr") {
            if child
                .descendants()
                .filter(Node::is_element)
                .any(|property| {
                    property.tag_name().namespace() != child.tag_name().namespace()
                        || matches!(property.tag_name().name(), "sectPr" | "numPr" | "pPrChange")
                })
            {
                return None;
            }
            continue;
        }
        if !word(child, "r") {
            return None;
        }
        if crate::office::explicitly_hidden_word_run(child) {
            continue;
        }
        let mut run_text = None;
        for run_child in child.children().filter(Node::is_element) {
            if word(run_child, "rPr") {
                if run_child
                    .children()
                    .filter(Node::is_element)
                    .any(|property| {
                        property.tag_name().namespace() != run_child.tag_name().namespace()
                            || matches!(
                                property.tag_name().name(),
                                "vanish"
                                    | "webHidden"
                                    | "specVanish"
                                    | "rPrChange"
                                    | "hlinkClick"
                                    | "hlinkMouseOver"
                            )
                    })
                {
                    return None;
                }
            } else if word(run_child, "t") && run_text.is_none() {
                let mut children = run_child.children();
                let value = children.next().filter(Node::is_text)?;
                if children.next().is_some() || xml[value.range()].contains('<') {
                    return None;
                }
                run_text = value.text().filter(|text| !text.is_empty());
            } else {
                return None;
            }
        }
        text.push_str(run_text?);
    }
    Some(text)
}

fn word(node: Node<'_, '_>, name: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == name
        && node
            .tag_name()
            .namespace()
            .is_some_and(|namespace| WORD_NS.contains(&namespace))
}
