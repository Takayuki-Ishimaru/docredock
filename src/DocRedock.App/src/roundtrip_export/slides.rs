use std::collections::HashMap;

use roxmltree::{Document, Node};

use crate::{restore::plain_word_projection_line, Block, Section};

use super::source_index::{options, SlideSource};

const P: [&str; 2] = [
    "http://schemas.openxmlformats.org/presentationml/2006/main",
    "http://purl.oclc.org/ooxml/presentationml/main",
];
const A: [&str; 2] = [
    "http://schemas.openxmlformats.org/drawingml/2006/main",
    "http://purl.oclc.org/ooxml/drawingml/main",
];

pub(super) struct ShapeAnchor {
    pub id: u32,
    pub part: String,
    pub line: String,
}

pub(super) fn anchors(section: &Section, slide: &SlideSource) -> Option<Vec<Option<ShapeAnchor>>> {
    let part = slide
        .part
        .strip_prefix("ppt/slides/slide")?
        .strip_suffix(".xml")?;
    if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let document = Document::parse_with_options(&slide.xml, options()).ok()?;
    let root = document.root_element();
    if !matches_node(root, &P, "sld") || flag(root.attribute("show")) == Some(false) {
        return None;
    }
    let common = child(root, &P, "cSld")?;
    let tree = child(common, &P, "spTree")?;
    // A target ID is ambiguous even if its duplicate is in a hidden group.
    let mut counts = HashMap::new();
    for properties in root
        .descendants()
        .filter(|node| matches_node(*node, &P, "cNvPr"))
    {
        if let Some(id) = id(properties) {
            *counts.entry(id).or_insert(0u32) += 1;
        }
    }
    let mut anchors = Vec::new();
    let mut expected = section.blocks.iter();
    collect(
        &slide.xml,
        &slide.part,
        tree,
        &counts,
        &mut expected,
        &mut anchors,
        0,
    )?;
    expected.next().is_none().then_some(anchors)
}

fn collect<'a>(
    xml: &str,
    part: &str,
    container: Node<'_, '_>,
    counts: &HashMap<u32, u32>,
    expected: &mut impl Iterator<Item = &'a Block>,
    output: &mut Vec<Option<ShapeAnchor>>,
    depth: usize,
) -> Option<()> {
    if depth > 64 {
        return None;
    }
    for node in container.children().filter(Node::is_element) {
        if matches_node(node, &P, "grpSp") {
            let properties = child(child(node, &P, "nvGrpSpPr")?, &P, "cNvPr")?;
            if flag(properties.attribute("hidden")) != Some(true) {
                collect(xml, part, node, counts, expected, output, depth + 1)?;
            }
        } else if matches_node(node, &P, "graphicFrame") {
            let properties =
                child(node, &P, "nvGraphicFramePr").and_then(|node| child(node, &P, "cNvPr"));
            if properties.and_then(|node| flag(node.attribute("hidden"))) != Some(true)
                && node.descendants().any(|node| matches_node(node, &A, "tbl"))
            {
                if !matches!(expected.next(), Some(Block::Table(_))) {
                    return None;
                }
                output.push(None);
            }
        } else if matches_node(node, &P, "sp") {
            let properties = child(node, &P, "nvSpPr").and_then(|node| child(node, &P, "cNvPr"));
            if properties.and_then(|node| flag(node.attribute("hidden"))) == Some(true) {
                continue;
            }
            let Some(body) = child(node, &P, "txBody").or_else(|| child(node, &A, "txBody")) else {
                continue;
            };
            let paragraphs: Vec<_> = body
                .children()
                .filter(|node| matches_node(*node, &A, "p"))
                .collect();
            let [paragraph] = paragraphs.as_slice() else {
                for _ in paragraphs {
                    if !matches!(expected.next(), Some(Block::Paragraph(_))) {
                        return None;
                    }
                    output.push(None);
                }
                continue;
            };
            let Block::Paragraph(baseline) = expected.next()? else {
                return None;
            };
            let anchor = properties
                .and_then(id)
                .filter(|id| counts.get(id) == Some(&1))
                .filter(|_| matches_node(body, &P, "txBody"))
                .and_then(|id| {
                    let text = paragraph_text(xml, *paragraph)?;
                    if &text != baseline {
                        return None;
                    }
                    Some(ShapeAnchor {
                        id,
                        part: part.to_owned(),
                        line: plain_word_projection_line(&text)?,
                    })
                });
            output.push(anchor);
        }
    }
    Some(())
}

fn paragraph_text(xml: &str, paragraph: Node<'_, '_>) -> Option<String> {
    let mut text = String::new();
    for node in paragraph.children().filter(Node::is_element) {
        if matches_node(node, &A, "pPr") || matches_node(node, &A, "endParaRPr") {
            continue;
        }
        if !matches_node(node, &A, "r") {
            return None;
        }
        let mut contents = node
            .children()
            .filter(|node| node.is_element() && !matches_node(*node, &A, "rPr"));
        let child = contents
            .next()
            .filter(|node| matches_node(*node, &A, "t"))?;
        let mut values = child.children();
        let value = values.next().filter(Node::is_text)?;
        if contents.next().is_some()
            || values.next().is_some()
            || xml[value.range()].contains('<')
            || node
                .children()
                .filter(|node| matches_node(*node, &A, "rPr"))
                .flat_map(|node| node.children().filter(Node::is_element))
                .any(|prop| {
                    [
                        "vanish",
                        "webHidden",
                        "specVanish",
                        "rPrChange",
                        "hlinkClick",
                        "hlinkMouseOver",
                    ]
                    .iter()
                    .any(|name| matches_node(prop, &A, name))
                })
        {
            return None;
        }
        text.push_str(value.text().filter(|text| !text.is_empty())?);
    }
    Some(text)
}

fn flag(value: Option<&str>) -> Option<bool> {
    match value? {
        "1" | "true" | "on" => Some(true),
        "0" | "false" | "off" => Some(false),
        _ => None,
    }
}

fn id(node: Node<'_, '_>) -> Option<u32> {
    node.attribute("id")?
        .parse()
        .ok()
        .filter(|&number| number > 0)
}

fn matches_node(node: Node<'_, '_>, namespaces: &[&str], name: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == name
        && node
            .tag_name()
            .namespace()
            .is_some_and(|namespace| namespaces.contains(&namespace))
}

fn child<'a, 'i>(node: Node<'a, 'i>, namespaces: &[&str], name: &str) -> Option<Node<'a, 'i>> {
    node.children()
        .find(|child| matches_node(*child, namespaces, name))
}
