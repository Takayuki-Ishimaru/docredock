use std::ops::Range;

use serde_json::Value;

const ESCAPED: [char; 7] = ['\\', '*', '_', '~', '`', '[', ']'];
const STYLE_MARKS: [&str; 5] = ["**", "_", "~~", "<u>", "</u>"];
const ENTITIES: [(&str, char); 3] = [("&lt;", '<'), ("&gt;", '>'), ("&amp;", '&')];

#[derive(Debug)]
pub(super) struct Replacement {
    pub(super) bytes: Range<usize>,
    pub(super) text: String,
    pub(super) at_span_end: bool,
}

pub(super) fn baseline(content: &Value) -> Option<(String, bool)> {
    match content["$kind"].as_str()? {
        "text" => {
            let old = content["text"].as_str()?;
            if !editable_line(old) || old.starts_with(['-', '+', '=', '#', '>']) {
                return None;
            }
            Some((escape(old), false))
        }
        "rich_text" => {
            let runs = content["runs"].as_array()?;
            let mut output = String::new();
            let mut group = String::new();
            let mut style = None;
            for run in runs {
                let value = run["text"].as_str()?;
                if run["kind"] != "text"
                    || run["code"] == true
                    || run["inserted"] == true
                    || run["deleted"] == true
                    || !run["link_target"].is_null()
                    || value.chars().any(invalid_character)
                {
                    return None;
                }
                let next = Style::new(run);
                if style != Some(next) {
                    if let Some(previous) = style {
                        previous.append(&mut output, &group);
                    }
                    group.clear();
                    style = Some(next);
                }
                group.push_str(value);
            }
            style?.append(&mut output, &group);
            editable_line(&output).then_some((output, true))
        }
        _ => None,
    }
}

pub(super) fn replacements(old: &str, new: &str, rich: bool) -> Option<(String, Vec<Replacement>)> {
    if !editable_line(new) || new.starts_with(['-', '+', '=', '#', '>']) {
        return None;
    }
    let original = parse(old, rich)?;
    let edited = parse(new, rich)?;
    if original.marks != edited.marks {
        return None;
    }
    let mut bytes = 0;
    let mut replacements = Vec::new();
    for (before, after) in original.text.iter().zip(edited.text) {
        if *before != after {
            // A new span between existing formatting boundaries has no
            // original run whose properties could be preserved.
            if before.is_empty() {
                return None;
            }
            let mut change = changed_span(before, &after);
            change.bytes.start += bytes;
            change.bytes.end += bytes;
            replacements.push(change);
        }
        bytes += before.len();
    }
    (!replacements.is_empty()).then(|| (original.text.concat(), replacements))
}

fn editable_line(text: &str) -> bool {
    if text.is_empty() || text.trim() != text || text.chars().any(invalid_character) {
        return false;
    }
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    digits == 0 || !matches!(text.as_bytes().get(digits), Some(b'.' | b')'))
}

fn invalid_character(ch: char) -> bool {
    ch.is_control() || matches!(ch, '\u{fffe}' | '\u{ffff}')
}

pub(super) fn escape(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for ch in text.chars() {
        if let Some((entity, _)) = ENTITIES.iter().find(|(_, value)| *value == ch) {
            output.push_str(entity);
            continue;
        }
        if ESCAPED.contains(&ch) {
            output.push('\\');
        }
        output.push(ch);
    }
    output
}

pub(super) fn plain_paragraph(text: &str) -> Option<String> {
    if !editable_line(text)
        || text.len() > 64_000
        || text.starts_with(['-', '+', '=', '#', '>', '!'])
        || text.contains(['<', '>', '|'])
    {
        return None;
    }
    let decoded = parse(text, false)?;
    let plain = decoded.text.concat();
    editable_line(&plain).then_some(plain)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Style<'a> {
    bold: bool,
    italic: bool,
    strike: bool,
    underline: bool,
    color: Option<&'a str>,
    highlight: Option<&'a str>,
}

impl<'a> Style<'a> {
    fn new(run: &'a Value) -> Self {
        Self {
            bold: run["bold"] == true,
            italic: run["italic"] == true,
            strike: run["strike"] == true,
            underline: run["underline"] == true,
            color: run["color"].as_str(),
            highlight: run["highlight_color"].as_str(),
        }
    }

    fn append(self, output: &mut String, text: &str) {
        let start = text.len() - text.trim_start().len();
        let end = text.trim_end().len().max(start);
        output.push_str(&escape(&text[..start]));
        if start == end {
            return;
        }
        for (enabled, mark) in [
            (self.underline, "<u>"),
            (self.strike, "~~"),
            (self.bold, "**"),
            (self.italic, "_"),
        ] {
            if enabled {
                output.push_str(mark);
            }
        }
        output.push_str(&escape(&text[start..end]));
        for (enabled, mark) in [
            (self.italic, "_"),
            (self.bold, "**"),
            (self.strike, "~~"),
            (self.underline, "</u>"),
        ] {
            if enabled {
                output.push_str(mark);
            }
        }
        output.push_str(&escape(&text[end..]));
    }
}

struct Inline {
    text: Vec<String>,
    marks: Vec<&'static str>,
}

fn parse(mut source: &str, rich: bool) -> Option<Inline> {
    let mut text = Vec::new();
    let mut marks = Vec::new();
    let mut chunk = String::new();
    while let Some(ch) = source.chars().next() {
        if let Some(remaining) = source.strip_prefix('\\') {
            let value = remaining
                .chars()
                .next()
                .filter(|value| ESCAPED.contains(value))?;
            chunk.push(value);
            source = &remaining[value.len_utf8()..];
            continue;
        }
        if let Some((entity, value)) = ENTITIES
            .iter()
            .find(|(entity, _)| source.starts_with(entity))
        {
            chunk.push(*value);
            source = &source[entity.len()..];
            continue;
        }
        if rich {
            if let Some(mark) = STYLE_MARKS
                .into_iter()
                .find(|mark| source.starts_with(mark))
            {
                marks.push(mark);
                text.push(std::mem::take(&mut chunk));
                source = &source[mark.len()..];
                continue;
            }
        }
        if ESCAPED.contains(&ch) || matches!(ch, '<' | '>' | '&') || invalid_character(ch) {
            return None;
        }
        chunk.push(ch);
        source = &source[ch.len_utf8()..];
    }
    text.push(chunk);
    Some(Inline { text, marks })
}

fn changed_span(old: &str, new: &str) -> Replacement {
    let prefix: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(left, right)| left == right)
        .map(|(ch, _)| ch.len_utf8())
        .sum();
    let suffix: usize = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(left, right)| left == right)
        .map(|(ch, _)| ch.len_utf8())
        .sum();
    Replacement {
        bytes: prefix..old.len() - suffix,
        text: new[prefix..new.len() - suffix].to_owned(),
        at_span_end: prefix == old.len(),
    }
}
