use std::{
    borrow::Cow,
    io::{Read, Seek},
    ops::Range,
};

use roxmltree::Node;

use super::{only_element, parse_xml, read_xml, ss, unsupported, Error};

const PART: &str = "xl/sharedStrings.xml";
const SEPARATOR: &str = "<!--drmd:rich-run-->";
const MAX_RUNS: usize = 1_024;
const MAX_TEXT_UNITS: usize = 32_767;

pub(crate) struct Table {
    pub entries: Vec<Option<Entry>>,
}

pub(crate) struct Entry {
    pub text: String,
    pub rich: Option<Rich>,
}

pub(crate) struct Rich {
    source: String,
    namespaces: String,
    range: Range<usize>,
    text_spans: Vec<TextSpan>,
    pub values: Vec<String>,
}

struct TextSpan {
    leaf: Range<usize>,
    value: Option<Range<usize>>,
    space: Option<Range<usize>>,
}

pub(crate) fn load<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
) -> Result<Option<Table>, Error> {
    let relationship = super::super::editable::package_relationship(
        archive,
        "xl/_rels/workbook.xml.rels",
        "sharedStrings",
    )?;
    let Some(relationship) = relationship else {
        return Ok(None);
    };
    if !matches!(
        relationship.as_str(),
        "sharedStrings.xml" | "/xl/sharedStrings.xml"
    ) {
        return Err(unsupported());
    }
    let source = read_xml(archive, PART)?;
    let document = parse_xml(&source)?;
    let root = document.root_element();
    if !ss(root, "sst") {
        return Err(unsupported());
    }
    let mut entries = Vec::new();
    let mut rich_budget = super::MAX_METADATA_BYTES as usize;
    for item in root.children().filter(Node::is_element) {
        if ss(item, "extLst") {
            continue;
        }
        if !ss(item, "si") || entries.len() >= 500_000 {
            return Err(unsupported());
        }
        let plain = only_element(item, "t").ok().and_then(text_node);
        let entry = if let Some(text) = plain.and_then(|node| node.text()) {
            Some(Entry {
                text: text.to_owned(),
                rich: None,
            })
        } else {
            rich(&source, item).map(|rich| Entry {
                text: rich.values.concat(),
                rich: Some(rich),
            })
        };
        if let Some(entry) = &entry {
            let size = entry.text.len()
                + entry.rich.as_ref().map_or(0, |rich| {
                    rich.source.len()
                        + rich.namespaces.len()
                        + rich.text_spans.len() * std::mem::size_of::<TextSpan>()
                });
            rich_budget = rich_budget.checked_sub(size).ok_or_else(unsupported)?;
        }
        entries.push(entry);
    }
    Ok(Some(Table { entries }))
}

pub(crate) fn rich(xml: &str, container: Node<'_, '_>) -> Option<Rich> {
    let namespace = container.tag_name().namespace()?;
    let mut runs = container.children().filter(Node::is_element);
    let first = runs.next()?;
    let mut range = first.range();
    let mut values = Vec::new();
    let mut text_spans = Vec::new();
    for run in std::iter::once(first).chain(runs) {
        if !ss(run, "r")
            || run.tag_name().namespace() != Some(namespace)
            || values.len() == MAX_RUNS
        {
            return None;
        }
        let mut children = run.children().filter(Node::is_element);
        let first = children.next()?;
        let leaf = if first.has_tag_name((namespace, "rPr")) {
            children.next()?
        } else {
            first
        };
        if !leaf.has_tag_name((namespace, "t")) || children.next().is_some() {
            return None;
        }
        if xml.get(leaf.range())?.contains("<![CDATA[") {
            return None;
        }
        let value = match leaf.first_child() {
            None => "",
            Some(_) => text_node(leaf)?.text()?,
        };
        if !valid_text(value) {
            return None;
        }
        let relative = |span: Range<usize>| span.start - range.start..span.end - range.start;
        text_spans.push(TextSpan {
            leaf: relative(leaf.range()),
            value: leaf.first_child().map(|text| relative(text.range())),
            space: leaf
                .attribute_node(("http://www.w3.org/XML/1998/namespace", "space"))
                .map(|space| relative(space.range_value())),
        });
        values.push(value.to_owned());
        range.end = run.range().end;
    }
    project(&values)?;
    let mut namespaces = String::new();
    for binding in container.namespaces() {
        let prefix = binding.name();
        if prefix == Some("xml") {
            continue;
        }
        namespaces.push_str(" xmlns");
        if let Some(prefix) = prefix {
            namespaces.push(':');
            namespaces.push_str(prefix);
        }
        namespaces.push_str("=\"");
        namespaces.push_str(&escape_xml(binding.uri()));
        namespaces.push('"');
        if namespaces.len() > 16_384 {
            return None;
        }
    }
    Some(Rich {
        source: xml.get(range.clone())?.to_owned(),
        range,
        namespaces,
        text_spans,
        values,
    })
}

impl Rich {
    pub(super) fn replace_runs(&self, values: &[String]) -> Result<(Range<usize>, String), Error> {
        if values.len() != self.values.len() {
            return Err(unsupported());
        }
        let mut runs = self.source.clone();
        for ((span, original), value) in self.text_spans.iter().zip(&self.values).zip(values).rev()
        {
            if original != value {
                let mut leaf = self.source[span.leaf.clone()].to_owned();
                if let Some(text) = &span.value {
                    leaf.replace_range(
                        text.start - span.leaf.start..text.end - span.leaf.start,
                        &escape_xml(value),
                    );
                } else if leaf.ends_with("/>") {
                    let name = leaf[1..]
                        .split([' ', '\t', '\n', '\r', '/'])
                        .next()
                        .ok_or_else(unsupported)?
                        .to_owned();
                    leaf.truncate(leaf.len() - 2);
                    leaf.push_str(&format!(">{}</{name}>", escape_xml(value)));
                } else {
                    let point = leaf.rfind("</").ok_or_else(unsupported)?;
                    leaf.insert_str(point, &escape_xml(value));
                }
                if value.trim() != value {
                    if let Some(space) = &span.space {
                        leaf.replace_range(
                            space.start - span.leaf.start..space.end - span.leaf.start,
                            "preserve",
                        );
                    } else {
                        let opening = super::opening_tag_end(&leaf, 0)?;
                        leaf.insert_str(opening, r#" xml:space="preserve""#);
                    }
                }
                runs.replace_range(span.leaf.clone(), &leaf);
            }
        }
        Ok((self.range.clone(), runs))
    }

    pub(super) fn inline(&self, values: &[String], namespace: &str) -> Result<String, Error> {
        let (_, runs) = self.replace_runs(values)?;
        let mut prefix = "drmd";
        while self.namespaces.contains(&format!(" xmlns:{prefix}=\"")) {
            prefix = match prefix {
                "drmd" => "drmdInline",
                "drmdInline" => "drmdInlineString",
                _ => return Err(unsupported()),
            };
        }
        Ok(format!(
            "<{prefix}:is xmlns:{prefix}=\"{namespace}\"{}>{runs}</{prefix}:is>",
            self.namespaces
        ))
    }
}

fn text_node<'a, 'b>(node: Node<'a, 'b>) -> Option<Node<'a, 'b>> {
    let mut children = node.children();
    let first = children.next().filter(Node::is_text)?;
    // A leaf with several source text nodes has no single verified edit span.
    (children.next().is_none()).then_some(first)
}

pub(super) fn valid_text(text: &str) -> bool {
    !text.chars().any(char::is_control)
        && !text.contains(['\u{fffe}', '\u{ffff}'])
        && !text.as_bytes().windows(7).any(|candidate| {
            candidate.starts_with(b"_x")
                && candidate[6] == b'_'
                && candidate[2..6].iter().all(u8::is_ascii_hexdigit)
        })
}

fn valid_value(value: &str) -> bool {
    valid_text(value) && value.encode_utf16().count() <= MAX_TEXT_UNITS
}

pub(super) fn project<S: AsRef<str>>(runs: &[S]) -> Option<String> {
    if runs.is_empty() || runs.len() > MAX_RUNS {
        return None;
    }
    let mut result = String::new();
    let mut count = 0;
    for (index, run) in runs.iter().enumerate() {
        let text = run.as_ref();
        count += text.encode_utf16().count();
        if count > MAX_TEXT_UNITS || !valid_text(text) {
            return None;
        }
        if index != 0 {
            result.push_str(SEPARATOR);
        }
        result.push_str(&escape_markdown(text));
    }
    (count != 0 && result.trim() == result).then_some(result)
}

pub(super) fn decode_edit<S: AsRef<str>>(runs: &[S], edit: &str) -> Option<Vec<String>> {
    let baseline = project(runs)?;
    if baseline == edit {
        return None;
    }
    let replacement: Vec<_> = edit
        .split(SEPARATOR)
        .map(decode_markdown)
        .collect::<Option<_>>()?;
    let result = if replacement.len() == runs.len() {
        replacement
    } else if let [value] = replacement.as_slice() {
        infer_run_changes(runs, value)?
    } else {
        return None;
    };
    let text = result.concat();
    (!text.is_empty()
        && valid_value(&text)
        && project(&result).is_some()
        && result
            .iter()
            .zip(runs)
            .any(|(new, old)| new != old.as_ref()))
    .then_some(result)
}

pub(super) fn equivalent_unmarked(runs: usize, original: &str, value: &str) -> bool {
    runs > 1 && !value.contains(SEPARATOR) && decode_markdown(value).as_deref() == Some(original)
}

fn infer_run_changes<S: AsRef<str>>(runs: &[S], value: &str) -> Option<Vec<String>> {
    let original: String = runs.iter().map(AsRef::as_ref).collect();
    let offset = original
        .chars()
        .zip(value.chars())
        .take_while(|(a, b)| a == b)
        .map(|(unit, _)| unit.len_utf8())
        .sum::<usize>();
    let suffix = original[offset..]
        .chars()
        .rev()
        .zip(value[offset..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(unit, _)| unit.len_utf8())
        .sum::<usize>();
    let end = original.len() - suffix;
    let mut start = 0;
    let mut matching = Vec::new();
    for (index, run) in runs.iter().enumerate() {
        let limit = start + run.as_ref().len();
        if start <= offset && end <= limit {
            matching.push((index, start));
        }
        start = limit;
    }
    if let [(index, start)] = matching.as_slice() {
        let mut output: Vec<_> = runs.iter().map(|run| run.as_ref().to_owned()).collect();
        output[*index].replace_range(
            offset - start..end - start,
            &value[offset..value.len() - suffix],
        );
        return Some(output);
    }
    if original.chars().count() != value.chars().count() {
        return None;
    }
    let mut chars = value.chars();
    Some(
        runs.iter()
            .map(|run| chars.by_ref().take(run.as_ref().chars().count()).collect())
            .collect(),
    )
}

pub(super) fn decode_markdown(value: &str) -> Option<String> {
    if value.len() > 4 * MAX_TEXT_UNITS {
        return None;
    }
    let mut text = String::new();
    let mut rest = value;
    while let Some(character) = rest.chars().next() {
        if let Some(tail) = rest.strip_prefix('\\') {
            let escaped = tail
                .chars()
                .next()
                .filter(|character| markdown_special(*character))?;
            text.push(escaped);
            rest = &tail[escaped.len_utf8()..];
            continue;
        }
        if let Some((entity, decoded)) = [("&amp;", '&'), ("&lt;", '<'), ("&gt;", '>')]
            .into_iter()
            .find(|(entity, _)| rest.starts_with(entity))
        {
            text.push(decoded);
            rest = &rest[entity.len()..];
            continue;
        }
        if markdown_special(character) || matches!(character, '&' | '<' | '>') {
            return None;
        }
        text.push(character);
        rest = &rest[character.len_utf8()..];
    }
    valid_value(&text).then_some(text)
}

fn markdown_special(character: char) -> bool {
    matches!(character, '\\' | '|' | '*' | '_' | '~' | '`' | '[' | ']')
}

fn escape_markdown(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            character => {
                if markdown_special(character) {
                    escaped.push('\\');
                }
                escaped.push(character);
            }
        }
    }
    escaped
}

pub(super) fn escape_xml(value: &str) -> Cow<'_, str> {
    if !value.contains(['&', '<', '>', '"']) {
        return Cow::Borrowed(value);
    }
    let mut result = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => result.push_str("&amp;"),
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            '"' => result.push_str("&quot;"),
            character => result.push(character),
        }
    }
    Cow::Owned(result)
}
