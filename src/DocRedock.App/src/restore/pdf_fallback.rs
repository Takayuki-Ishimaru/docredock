use super::{invalid, text, Error};
use pulldown_cmark::{Event, Parser};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub(super) fn verified_body<'a>(
    markdown: &'a [u8],
    manifest: &Value,
    graph: &Value,
    projection_map: &[u8],
) -> Result<&'a str, Error> {
    let markdown = std::str::from_utf8(markdown).map_err(|error| invalid(error.to_string()))?;
    let (body, has_header) = crate::markdown_render::projection_body(markdown)?;
    if !has_header {
        return Err(bad_control());
    }
    let id = text(manifest, "document_id")?;
    let front = super::read_front_matter(markdown.as_bytes())?;
    if front.get("document_id") != Some(&id) || front.get("source_format") != Some(&"pdf") {
        return Err(bad_control());
    }
    let Some(partitions) = graph["partitions"].as_array() else {
        return Err(bad_control());
    };
    let native = manifest["generator"]["name"] == "docredock-rust";
    let projected = if native {
        HashSet::new()
    } else {
        projected_nodes(projection_map)?
    };
    let mut position = 0;
    let mut open = None;
    let mut end = None;
    let mut delete_end = None;
    let mut declared_ids = HashSet::new();
    let mut count = 0;
    for (event, range) in Parser::new(body).into_offset_iter() {
        let (Event::Html(_) | Event::InlineHtml(_)) = event else {
            continue;
        };
        let raw = &body[range.clone()];
        for (relative, _) in raw.match_indices("<!--drmd:") {
            count += 1;
            if count > MAX_CONTROL_MARKERS || end.is_some() {
                return Err(bad_control());
            }
            let tail = &raw[relative + "<!--drmd:".len()..];
            let Some((fields, _)) = tail.split_once("-->") else {
                return Err(bad_control());
            };
            if fields.len() > 4096 {
                return Err(bad_control());
            }
            let marker_start = range.start + relative;
            let marker_end = marker_start + "<!--drmd:".len() + fields.len() + "-->".len();
            if delete_end.take().is_some_and(|previous| {
                previous > marker_start || !body[previous..marker_start].trim().is_empty()
            }) {
                return Err(bad_control());
            }
            let mut items = fields.split_ascii_whitespace();
            let kind = items.next().ok_or_else(bad_control)?;
            let mut attributes = HashMap::new();
            for item in items {
                let (key, value) = item.split_once('=').ok_or_else(bad_control)?;
                if attributes.insert(key, value).is_some() {
                    return Err(bad_control());
                }
            }
            match kind {
                "partition-begin" if open.is_none() => {
                    let partition = partitions.get(position).ok_or_else(bad_control)?;
                    let partition_id = text(partition, "id")?;
                    let nodes = partition["nodes"].as_array().ok_or_else(bad_control)?;
                    let ids = if native {
                        HashSet::new()
                    } else {
                        nodes
                            .iter()
                            .map(|node| text(node, "id"))
                            .filter(|id| {
                                id.as_ref().is_ok_and(|value| projected.contains(*value))
                                    || id.is_err()
                            })
                            .collect::<Result<HashSet<_>, _>>()?
                    };
                    let expected = if native { nodes.len() } else { ids.len() };
                    if attributes.get("id") != Some(&partition_id)
                        || attributes
                            .get("baseline_nodes")
                            .and_then(|x| x.parse::<usize>().ok())
                            != Some(expected)
                    {
                        return Err(bad_control());
                    }
                    open = Some((partition_id, expected, ids));
                }
                "partition-end" if open.is_some() => {
                    let (partition_id, expected, remaining) =
                        open.take().ok_or_else(bad_control)?;
                    if attributes.get("id") != Some(&partition_id)
                        || attributes
                            .get("baseline_nodes")
                            .and_then(|x| x.parse::<usize>().ok())
                            != Some(expected)
                        || !remaining.is_empty()
                    {
                        return Err(bad_control());
                    }
                    position += 1;
                }
                "document-end" if open.is_none() && position == partitions.len() => {
                    if attributes.get("id") != Some(&id)
                        || attributes
                            .get("partitions")
                            .and_then(|x| x.parse::<usize>().ok())
                            != Some(partitions.len())
                    {
                        return Err(bad_control());
                    }
                    if !body[marker_end..].trim().is_empty() {
                        return Err(bad_control());
                    }
                    end = Some(marker_start);
                }
                "block" | "delete" if !native && open.is_some() => {
                    let block_id = attributes.get("id").ok_or_else(bad_control)?;
                    if !declared_ids.insert(*block_id)
                        || !open
                            .as_mut()
                            .is_some_and(|(_, _, ids)| ids.remove(*block_id))
                    {
                        return Err(bad_control());
                    }
                    if kind == "delete" {
                        delete_end = Some(marker_end);
                    }
                }
                "new" if !native && open.is_some() && attributes.contains_key("kind") => {}
                _ => return Err(bad_control()),
            }
        }
    }
    Ok(&body[..end.ok_or_else(bad_control)?])
}

const MAX_CONTROL_MARKERS: usize = 200_000;

fn projected_nodes(bytes: &[u8]) -> Result<HashSet<String>, Error> {
    let value = std::str::from_utf8(bytes).map_err(|error| invalid(error.to_string()))?;
    let mut nodes = HashSet::new();
    for (index, line) in value
        .trim_start_matches('\u{feff}')
        .lines()
        .filter(|line| !line.trim().is_empty())
        .enumerate()
    {
        if index == MAX_CONTROL_MARKERS {
            return Err(bad_control());
        }
        let contribution = super::read_json(line.as_bytes())?;
        if let Some(id) = contribution["node_id"].as_str().filter(|id| !id.is_empty()) {
            nodes.insert(id.to_owned());
        }
    }
    Ok(nodes)
}

fn bad_control() -> Error {
    Error::InvalidInput(
        "The edited PDF projection does not match its verified DRMD control structure.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn managed_pdf_controls_reject_missing_duplicate_and_fake_deletion_anchors() {
        let manifest = json!({"document_id":"baseline"});
        let graph = json!({"partitions":[{"id":"part","nodes":[{"id":"first"},{"id":"second"},{"id":"unprojected"}]}]});
        let map = b"{\"node_id\":\"first\"}\n{\"node_id\":\"second\"}\n";
        let body = concat!(
            "---\ndrmd_schema: 1.0\ndocument_id: baseline\nsource_format: pdf\n---\n",
            "<!--drmd:partition-begin id=part baseline_nodes=2-->\n",
            "<!--drmd:block id=first kind=paragraph-->\n",
            "Changed first body.\n\n",
            "<!--drmd:delete id=second-->\n",
            "<!--drmd:partition-end id=part baseline_nodes=2-->\n",
            "<!--drmd:document-end id=baseline partitions=1-->\n",
        );
        assert!(verified_body(body.as_bytes(), &manifest, &graph, map).is_ok());
        for erroneous in [
            body.replace("delete id=second", "delete id=first"),
            body.replace("<!--drmd:delete id=second-->\n", ""),
            body.replace(
                "delete id=second-->\n",
                "delete id=second-->\nExtra unanchored text.\n",
            ),
            body.replace(
                "partition-end id=part baseline_nodes=2",
                "partition-end id=part baseline_nodes=1",
            ),
        ] {
            assert!(verified_body(erroneous.as_bytes(), &manifest, &graph, map).is_err());
        }
    }
}
