use std::collections::{HashMap, HashSet};

use roxmltree::Node;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    editable_inline, editable_marker, eligible_node, escape_xml, hash_matches, hex_digest, invalid,
    package_relationship, parse_xml, read_json, read_xml_part, unsupported_edits, value_usize,
    word_element, Edit, Error, ReplacementSpan, Target, MAX_EDITS,
};

const APPEND: &str = "<!--drmd:new kind=paragraph-->";
const DELETE: &str = "<!--drmd:delete id=";
const SETTINGS: &str = "word/settings.xml";

pub(super) fn plan(
    markdown: &str,
    graph: &Value,
    projection_map: &[u8],
    baseline_hash: &Value,
) -> Result<Option<Vec<Edit>>, Error> {
    if !markdown
        .lines()
        .any(|line| line == APPEND || line.starts_with(DELETE))
    {
        return Ok(None);
    }
    let partitions = graph["partitions"]
        .as_array()
        .ok_or_else(unsupported_edits)?;
    let mut nodes = HashMap::new();
    for partition in partitions {
        for node in partition["nodes"].as_array().into_iter().flatten() {
            if eligible_node(node, "docx") {
                let id = node["id"].as_str().ok_or_else(unsupported_edits)?;
                if nodes.insert(id, node).is_some() {
                    return Err(unsupported_edits());
                }
            }
        }
    }
    let mut lines = markdown.split_inclusive('\n').peekable();
    let mut edits = Vec::new();
    let mut ranges = HashMap::new();
    let mut reconstructed = Sha256::new();
    let mut units = 0;
    let mut append = |bytes: &str| {
        reconstructed.update(bytes.as_bytes());
        units += bytes.encode_utf16().count();
        units
    };
    while let Some(line) = lines.next() {
        let body = line.trim_end_matches(['\r', '\n']);
        let eol = &line[body.len()..];
        if let Some(id) = body
            .strip_prefix(DELETE)
            .and_then(|s| s.strip_suffix("-->"))
        {
            let node = nodes.remove(id).ok_or_else(unsupported_edits)?;
            let (baseline, rich) =
                editable_inline::baseline(&node["content"]).ok_or_else(unsupported_edits)?;
            let marker = format!(
                "<!--drmd:block id={id} kind=paragraph editability=text operations=replace-text,explicit-delete constraints=preserve-kind,preserve-order{}-->{eol}",
                if rich { " rich-text=inline-v1" } else { "" }
            );
            let start = append(&marker);
            append(&baseline);
            let end = append(eol);
            ranges.insert(id, start..end);
            append(eol);
            let (slice, digest) = raw_anchor(node)?;
            let content = &node["content"];
            let old = if rich {
                content["runs"]
                    .as_array()
                    .ok_or_else(unsupported_edits)?
                    .iter()
                    .map(|run| run["text"].as_str())
                    .collect::<Option<String>>()
                    .ok_or_else(unsupported_edits)?
            } else {
                content["text"]
                    .as_str()
                    .ok_or_else(unsupported_edits)?
                    .to_owned()
            };
            edits.push(Edit {
                node_id: Some(id.to_owned()),
                target: Target::WordDelete {
                    slice,
                    slice_hash: digest.to_owned(),
                },
                old,
                replacements: Vec::new(),
            });
        } else if body == APPEND {
            let partition = partitions
                .iter()
                .filter_map(|p| Some((p["order"].as_u64()?, p["id"].as_str()?)))
                .max()
                .ok_or_else(unsupported_edits)?
                .1;
            let document = graph["document_id"]
                .as_str()
                .ok_or_else(unsupported_edits)?;
            let mut new_paragraphs = Vec::new();
            loop {
                let text = lines.next().ok_or_else(unsupported_edits)?;
                let old = editable_inline::plain_paragraph(text.trim_end_matches(['\r', '\n']))
                    .ok_or_else(unsupported_edits)?;
                new_paragraphs.push(old);
                if edits.len() + new_paragraphs.len() > MAX_EDITS {
                    return Err(unsupported_edits());
                }
                if lines
                    .peek()
                    .is_some_and(|line| matches!(*line, "\n" | "\r\n"))
                {
                    lines.next();
                }
                let next = lines.next().ok_or_else(unsupported_edits)?;
                let next_body = next.trim_end_matches(['\r', '\n']);
                if next_body == APPEND {
                    continue;
                }
                if let Some(marker) = editable_marker(next_body) {
                    let node = nodes.get(marker.id).ok_or_else(unsupported_edits)?;
                    let (slice, digest) = raw_anchor(node)?;
                    let start = append(next);
                    let end = append(lines.next().ok_or_else(unsupported_edits)?);
                    if ranges.insert(marker.id, start..end).is_some() {
                        return Err(unsupported_edits());
                    }
                    edits.extend(new_paragraphs.into_iter().map(|old| Edit {
                        node_id: None,
                        target: Target::WordInsertBefore {
                            slice: slice.clone(),
                            slice_hash: digest.into(),
                        },
                        old,
                        replacements: Vec::new(),
                    }));
                    break;
                }
                let count = next
                    .trim_end_matches(['\r', '\n'])
                    .strip_prefix(&format!(
                        "<!--drmd:partition-end id={partition} baseline_nodes="
                    ))
                    .and_then(|value| value.strip_suffix("-->"))
                    .and_then(|value| value.parse::<usize>().ok());
                let end = lines.next().ok_or_else(unsupported_edits)?;
                if count.is_none()
                    || end.trim_end_matches(['\r', '\n'])
                        != format!(
                            "<!--drmd:document-end id={document} partitions={}-->",
                            partitions.len()
                        )
                    || lines.next().is_some()
                {
                    return Err(unsupported_edits());
                }
                append(next);
                append(end);
                edits.extend(new_paragraphs.into_iter().map(|old| Edit {
                    node_id: None,
                    target: Target::WordAppend,
                    old,
                    replacements: Vec::new(),
                }));
                break;
            }
        } else {
            append(line);
        }
        if edits.len() > MAX_EDITS {
            return Err(unsupported_edits());
        }
    }
    if !hash_matches(&hex_digest(&reconstructed.finalize()), baseline_hash) {
        return Err(unsupported_edits());
    }
    check_ranges(projection_map, ranges)?;
    Ok(Some(edits))
}

fn raw_anchor(node: &Value) -> Result<(std::ops::Range<usize>, &str), Error> {
    let slice = &node["raw_slice"];
    let start = value_usize(&slice["start_offset"]).ok_or_else(unsupported_edits)?;
    let end = value_usize(&slice["end_offset"])
        .filter(|end| *end > start)
        .ok_or_else(unsupported_edits)?;
    let digest = slice["sha256"].as_str().ok_or_else(unsupported_edits)?;
    Ok((start..end, digest))
}

fn check_ranges(
    projection_map: &[u8],
    expected: HashMap<&str, std::ops::Range<usize>>,
) -> Result<(), Error> {
    if expected.is_empty() {
        return Ok(());
    }
    let mut seen = HashSet::new();
    let map = std::str::from_utf8(projection_map).map_err(|error| invalid(error.to_string()))?;
    for line in map
        .trim_start_matches('\u{feff}')
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let entry = read_json(line.as_bytes())?;
        let Some(id) = entry["node_id"].as_str() else {
            continue;
        };
        let Some((id, range)) = expected.get_key_value(id) else {
            continue;
        };
        let actual = &entry["markdown_range"];
        if entry["role"] != "primary_text"
            || entry["projection_block_id"] != *id
            || !seen.insert(*id)
            || value_usize(&actual["start"]) != Some(range.start)
            || value_usize(&actual["end"]) != Some(range.end)
            || value_usize(&actual["length"]) != Some(range.len())
        {
            return Err(unsupported_edits());
        }
    }
    if seen.len() != expected.len() {
        return Err(unsupported_edits());
    }
    Ok(())
}

pub(super) fn check_settings<R: std::io::Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
) -> Result<(), Error> {
    let document = package_relationship(archive, "_rels/.rels", "officeDocument")?;
    if !matches!(
        document.as_deref(),
        Some("word/document.xml" | "/word/document.xml")
    ) {
        return Err(unsupported_edits());
    }
    check_text_settings(archive)
}

pub(super) fn check_text_settings<R: std::io::Read + std::io::Seek>(
    archive: &mut zip::ZipArchive<R>,
) -> Result<(), Error> {
    let settings = package_relationship(archive, "word/_rels/document.xml.rels", "settings")?;
    if !matches!(
        settings.as_deref(),
        None | Some("settings.xml" | "/word/settings.xml")
    ) || (settings.is_some() && archive.index_for_name(SETTINGS).is_none())
    {
        return Err(unsupported_edits());
    }
    if archive.index_for_name(SETTINGS).is_some() {
        let xml = read_xml_part(archive, SETTINGS)?;
        let document = parse_xml(&xml)?;
        let settings = document.root_element();
        if !word_element(settings, "settings")
            || settings.descendants().any(|child| {
                word_element(child, "documentProtection")
                    || (word_element(child, "trackRevisions")
                        && !matches!(
                            child.attribute((child.tag_name().namespace().unwrap_or(""), "val")),
                            Some("0" | "false" | "off")
                        ))
            })
        {
            return Err(unsupported_edits());
        }
    }
    Ok(())
}

pub(super) fn check_deletion(paragraph: Node) -> Result<(), Error> {
    if paragraph
        .descendants()
        .filter(Node::is_element)
        .any(|node| {
            node.tag_name().namespace() != paragraph.tag_name().namespace()
                || crate::office::explicitly_hidden_word_run(node)
                || [
                    "sectPr",
                    "numPr",
                    "pPrChange",
                    "ins",
                    "del",
                    "moveFrom",
                    "moveTo",
                ]
                .contains(&node.tag_name().name())
        })
    {
        return Err(unsupported_edits());
    }
    Ok(())
}

pub(super) fn append_paragraphs(
    xml: &str,
    body: Node,
    additions: &[&str],
    spans: &mut Vec<ReplacementSpan>,
) -> Result<(), Error> {
    let last = body.children().filter(Node::is_element).next_back();
    let mut sections = body.children().filter(|&node| word_element(node, "sectPr"));
    let offset = match sections.next() {
        Some(section) if Some(section) == last => section.range().start,
        Some(_) => return Err(unsupported_edits()),
        None => {
            body.range().start
                + xml[body.range()]
                    .rfind("</")
                    .ok_or_else(unsupported_edits)?
        }
    };
    let text = new_paragraphs(body, additions.iter().copied())?;
    spans.push(ReplacementSpan {
        range: offset..offset,
        text,
    });
    Ok(())
}

pub(super) fn insert_before(
    xml: &str,
    paragraph: Node,
    edits: &[&Edit],
) -> Result<ReplacementSpan, Error> {
    let range = paragraph.range();
    let hash = hex_digest(&Sha256::digest(xml[range.clone()].as_bytes()));
    for edit in edits {
        let Target::WordInsertBefore { slice, slice_hash } = &edit.target else {
            return Err(unsupported_edits());
        };
        if *slice != range || !hash.eq_ignore_ascii_case(slice_hash) {
            return Err(invalid(
                "A Word insertion anchor does not match its preserved source slice.",
            ));
        }
    }
    check_deletion(paragraph)?;
    Ok(ReplacementSpan {
        range: range.start..range.start,
        text: new_paragraphs(paragraph, edits.iter().map(|edit| edit.old.as_str()))?,
    })
}

fn new_paragraphs<'a>(
    context: Node,
    texts: impl Iterator<Item = &'a str>,
) -> Result<String, Error> {
    let namespace = context
        .tag_name()
        .namespace()
        .ok_or_else(unsupported_edits)?;
    Ok(texts
        .map(|text| {
            format!(
                "<p xmlns=\"{namespace}\"><r><t>{}</t></r></p>",
                escape_xml(text)
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::restore::editable::{patch_part, DOCUMENT_XML};
    use serde_json::json;

    #[test]
    fn explicit_deletion_and_tail_insertion_preserve_every_other_document_byte() {
        let ns = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        let prefix =
            format!("<w:document xmlns:w=\"{ns}\"><w:body><w:p><w:r><w:t>Other</w:t></w:r></w:p>");
        let deleted = "<w:p><w:r><w:t>Remove</w:t></w:r></w:p>";
        let suffix = "<w:sectPr/></w:body></w:document>";
        let xml = format!("{prefix}{deleted}{suffix}");
        let md_prefix = "日本😀\r\n<!--drmd:partition-begin id=part-0001 baseline_nodes=1-->\r\n";
        let block_marker = "<!--drmd:block id=n_delete kind=paragraph editability=text operations=replace-text,explicit-delete constraints=preserve-kind,preserve-order-->\r\n";
        let md_end = "<!--drmd:partition-end id=part-0001 baseline_nodes=1-->\r\n<!--drmd:document-end id=doc_1 partitions=1-->\r\n";
        let baseline = format!("{md_prefix}{block_marker}Remove\r\n\r\n{md_end}");
        let draft = format!("{md_prefix}<!--drmd:delete id=n_delete-->\r\n{APPEND}\r\n日本 &amp; river\r\n\r\n{md_end}");
        let graph = json!({"document_id": "doc_1", "partitions": [{
            "id": "part-0001", "order": 0, "nodes": [{
                "id": "n_delete", "kind": "paragraph", "layer": "body",
                "editability": "editable_in_place", "content": {"$kind": "text", "text": "Remove"},
                "raw_slice": {"kind": "xml_element", "part_uri": "/word/document.xml",
                    "start_offset": prefix.len(), "end_offset": prefix.len() + deleted.len(),
                    "sha256": hex_digest(&Sha256::digest(deleted))}
            }]
        }]});
        let start = md_prefix.encode_utf16().count() + block_marker.encode_utf16().count();
        let map = json!({"node_id": "n_delete", "projection_block_id": "n_delete", "role": "primary_text",
            "markdown_range": {"start": start, "end": start + 8, "length": 8}}).to_string();
        let digest = json!(hex_digest(&Sha256::digest(baseline.as_bytes())));
        let edits = plan(&draft, &graph, map.as_bytes(), &digest)
            .unwrap()
            .unwrap();
        assert_eq!(
            patch_part(&xml, DOCUMENT_XML, &edits).unwrap(),
            format!("{prefix}<p xmlns=\"{ns}\"><r><t>日本 &amp; river</t></r></p>{suffix}")
        );
        assert!(plan(
            &draft.replace("日本😀", "Changed"),
            &graph,
            map.as_bytes(),
            &digest
        )
        .is_err());
        assert!(plan(
            &draft.replace("日本 &amp; river", "# Heading"),
            &graph,
            map.as_bytes(),
            &digest
        )
        .is_err());
        assert!(plan(&draft, &graph, format!("{map}\n{map}").as_bytes(), &digest).is_err());
    }

    #[test]
    fn paragraph_removal_refuses_section_properties_and_foreign_markup() {
        let ns = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
        for properties in [
            "<pPr><sectPr/></pPr>",
            "<pPr><numPr/></pPr>",
            "<r><x:ext xmlns:x=\"urn:test\"/></r>",
        ] {
            let source = format!("<p xmlns=\"{ns}\">{properties}<r><t>Text</t></r></p>");
            assert!(check_deletion(parse_xml(&source).unwrap().root_element()).is_err());
        }
    }
}
#[test]
fn refuses_to_delete_paragraphs_with_hidden_runs_even_when_requested() {
    let source = r#"<w:p xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:r><w:t>Visible</w:t></w:r><w:r><w:rPr><w:vanish/></w:rPr><w:t>Hidden</w:t></w:r></w:p>"#;
    let document = parse_xml(source).unwrap();
    assert!(check_deletion(document.root_element()).is_err());
}
