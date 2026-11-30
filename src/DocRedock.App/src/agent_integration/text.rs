// Pure text editing for the agent integration: the shared instruction block and
// Codex's config.toml block. No environment or file access; the parent owns I/O.
use super::{Change, Decision, Operation, State};

const MD_BEGIN: &str = "<!-- docredock:begin";
const MD_END: &str = "<!-- docredock:end -->";
const TOML_BEGIN: &str = "# >>> docredock";
const TOML_END: &str = "# <<< docredock <<<";
const TOML_BEGIN_FULL: &str =
    "# >>> docredock (managed by `docredock agents`; remove with `docredock agents uninstall`) >>>";
const APPROVAL_LINE: &str = "default_tools_approval_mode = \"approve\"";

fn is_md_begin(line: &str) -> bool {
    line.trim_end().strip_prefix(MD_BEGIN).is_some_and(|tail| {
        tail == " -->"
            || (tail.starts_with(" (managed by `docredock agents") && tail.ends_with(" -->"))
    })
}

fn is_md_end(line: &str) -> bool {
    line.trim_end() == MD_END
}

fn is_toml_begin(line: &str) -> bool {
    matches!(
        line.trim_end(),
        TOML_BEGIN | TOML_BEGIN_FULL | "# >>> docredock >>>"
    )
}

fn is_toml_end(line: &str) -> bool {
    line.trim_end() == TOML_END
}

struct Doc<'a> {
    text: &'a str,
    lines: Vec<&'a str>,
    ranges: Vec<std::ops::Range<usize>>,
    ending: &'static str,
}

impl<'a> Doc<'a> {
    fn new(text: &'a str) -> Self {
        let mut lines = Vec::new();
        let mut ranges = Vec::new();
        let mut position = 0;
        for raw in text.split_inclusive('\n') {
            let body = raw
                .strip_suffix('\n')
                .map_or(raw, |line| line.strip_suffix('\r').unwrap_or(line));
            lines.push(body);
            ranges.push(position..position + raw.len());
            position += raw.len();
        }
        let ending = if text
            .find('\n')
            .is_some_and(|index| text[..index].ends_with('\r'))
        {
            "\r\n"
        } else {
            "\n"
        };
        Self {
            text,
            lines,
            ranges,
            ending,
        }
    }

    fn find(
        &self,
        is_begin: fn(&str) -> bool,
        is_end: fn(&str) -> bool,
    ) -> Result<Option<(usize, usize)>, String> {
        let mut begin = None;
        let mut block = None;
        for (index, line) in self.lines.iter().enumerate() {
            if is_begin(line) {
                if begin.is_some() || block.is_some() {
                    return Err("Managed blocks overlap or are duplicated.".into());
                }
                begin = Some(index);
            } else if is_end(line) {
                let start = begin
                    .take()
                    .ok_or("A managed block ends before it begins.")?;
                block = Some((start, index));
            }
        }
        if begin.is_some() {
            return Err("A managed block starts but does not end.".into());
        }
        Ok(block)
    }

    fn block_lines(&self, range: (usize, usize)) -> &[&'a str] {
        &self.lines[range.0..=range.1]
    }

    fn put(&self, range: Option<(usize, usize)>, block: &str) -> String {
        if let Some((start, end)) = range {
            let after = self.ranges[end].end;
            let ending = &self.text[self.ranges[end].start + self.lines[end].len()..after];
            return format!(
                "{}{}{}{}",
                &self.text[..self.ranges[start].start],
                block.replace('\n', self.ending),
                ending,
                &self.text[after..],
            );
        }
        let mut text = self.text.to_owned();
        if !self.text.is_empty() {
            if !text.ends_with('\n') {
                text.push_str(self.ending);
            }
            text.push_str(self.ending);
        }
        text.push_str(&block.replace('\n', self.ending));
        text.push_str(self.ending);
        text
    }

    fn take(&self, (mut start, end): (usize, usize)) -> Option<String> {
        if start > 0 && self.lines[start - 1].is_empty() {
            start -= 1;
        }
        let before = &self.text[..self.ranges[start].start];
        let after = &self.text[self.ranges[end].end..];
        (!before.is_empty() || !after.is_empty()).then(|| format!("{before}{after}"))
    }
}

fn missing() -> Decision {
    Decision {
        state: State::Missing,
        change: Change::Keep,
        detail: None,
    }
}

fn installed() -> Decision {
    Decision {
        state: State::Installed,
        change: Change::Keep,
        detail: None,
    }
}

fn conflict(detail: &str) -> Decision {
    Decision {
        state: State::Conflict,
        change: Change::Keep,
        detail: Some(detail.to_string()),
    }
}

fn write(text: String) -> Decision {
    Decision {
        state: State::Installed,
        change: Change::Write(text),
        detail: None,
    }
}

fn markdown_has_example_markers(lines: &[&str]) -> bool {
    let mut fence = None;
    for line in lines {
        if fence.is_some() && (is_md_begin(line) || is_md_end(line)) {
            return true;
        }
        let trimmed = line.trim_start_matches(' ');
        if line.len() - trimmed.len() > 3 {
            continue;
        }
        let Some(quote @ (b'`' | b'~')) = trimmed.bytes().next() else {
            continue;
        };
        let width = trimmed.bytes().take_while(|byte| *byte == quote).count();
        if width < 3 {
            continue;
        }
        if let Some((kind, minimum)) = fence {
            if quote == kind && width >= minimum && trimmed[width..].trim().is_empty() {
                fence = None;
            }
        } else if quote != b'`' || !trimmed[width..].contains('`') {
            fence = Some((quote, width));
        }
    }
    false
}

fn toml_has_ambiguous_markers(lines: &[&str]) -> bool {
    let mut multiline = None;
    for line in lines {
        if multiline.is_some() && (is_toml_begin(line) || is_toml_end(line)) {
            return true;
        }
        let bytes = line.as_bytes();
        let mut position = 0;
        let mut quote = None;
        while let Some(&byte) = bytes.get(position) {
            if let Some(active) = multiline {
                if byte == b'\\' && active == b'"' {
                    position += 2;
                    continue;
                }
                if byte == active {
                    let count = bytes[position..]
                        .iter()
                        .take_while(|next| **next == byte)
                        .count();
                    if count >= 3 {
                        multiline = None;
                    }
                    position += count;
                    continue;
                }
            } else if let Some(active) = quote {
                if byte == b'\\' && active == b'"' {
                    position += 2;
                    continue;
                }
                if byte == active {
                    quote = None;
                }
            } else if byte == b'#' {
                break;
            } else if matches!(byte, b'\'' | b'"') {
                if bytes.get(position + 1..position + 3) == Some(&[byte, byte]) {
                    multiline = Some(byte);
                    position += 3;
                    continue;
                }
                quote = Some(byte);
            }
            position += 1;
        }
    }
    multiline.is_some()
}

/// The shared instruction block in a file the user also writes in.
pub(super) fn instructions(
    existing: Option<&str>,
    template: &str,
    operation: Operation,
) -> Decision {
    let Some(text) = existing else {
        return match operation {
            Operation::Status | Operation::Uninstall => missing(),
            Operation::Install => write(format!("{template}\n")),
        };
    };
    let doc = Doc::new(text);
    if markdown_has_example_markers(&doc.lines) {
        return conflict("An example inside a Markdown code fence contains a DocRedock marker.");
    }
    let range = match doc.find(is_md_begin, is_md_end) {
        Ok(range) => range,
        Err(message) => return conflict(&message),
    };
    match operation {
        Operation::Status => match range {
            None => missing(),
            Some(range) => {
                if doc.block_lines(range).join("\n") == template {
                    installed()
                } else {
                    Decision {
                        state: State::Outdated,
                        change: Change::Keep,
                        detail: None,
                    }
                }
            }
        },
        Operation::Install => match range {
            Some(range) if doc.block_lines(range).join("\n") == template => installed(),
            range => write(doc.put(range, template)),
        },
        Operation::Uninstall => match range {
            None => missing(),
            Some(range) => match doc.take(range) {
                None => Decision {
                    state: State::Missing,
                    change: Change::Delete,
                    detail: None,
                },
                Some(text) => Decision {
                    state: State::Missing,
                    change: Change::Write(text),
                    detail: None,
                },
            },
        },
    }
}

/// A TOML basic string, JSON-style: control characters escaped.
fn basic_string(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The managed block of config.toml; a TOML literal string for the path unless it needs escaping.
fn toml_block(cli: &str, approve: bool) -> String {
    let value = if cli.contains('\'') || cli.chars().any(|c| (c as u32) < 0x20) {
        basic_string(cli)
    } else {
        format!("'{cli}'")
    };
    let mut block = format!(
        "{TOML_BEGIN_FULL}\n[mcp_servers.docredock]\ncommand = {value}\nargs = [\"mcp\"]\n"
    );
    if approve {
        block.push_str(APPROVAL_LINE);
        block.push('\n');
    }
    block.push_str(TOML_END);
    block
}

fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(|c| !c.is_whitespace() && *c != '"' && *c != '\'')
        .collect()
}

fn is_docredock(name: &str) -> bool {
    name == "mcp_servers.docredock" || name.starts_with("mcp_servers.docredock.")
}

/// A message when the lines (outside our block) register mcp_servers.docredock in any TOML
/// spelling, or might: escaped keys and inline tables are refused rather than parsed.
fn toml_conflict(lines: &[&str]) -> Option<&'static str> {
    let mut table = String::new();
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            let inner = line.trim_start_matches('[');
            let Some(close) = inner.find(']') else {
                continue;
            };
            let raw = &inner[..close];
            let root = raw.split('.').next().unwrap_or_default();
            if raw.contains('\\') && (root.contains('\\') || normalize_key(root) == "mcp_servers") {
                return Some("A table name uses escaped or quoted key syntax that DocRedock cannot check safely; it was left alone.");
            }
            table = normalize_key(&inner[..close]);
            if is_docredock(&table) {
                return Some("A [mcp_servers.docredock] table exists that DocRedock did not write; it was left alone.");
            }
            continue;
        }
        let Some(equals) = line.find('=') else {
            continue;
        };
        let raw_key = line[..equals].trim_end();
        if raw_key.contains('\\') && (table.is_empty() || table == "mcp_servers") {
            return Some("A key uses escaped key syntax that DocRedock cannot check safely; it was left alone.");
        }
        let key = normalize_key(&line[..equals]);
        if table.is_empty() && key == "mcp_servers" {
            return Some("An mcp_servers value exists that cannot be extended safely.");
        }
        let full = if table.is_empty() {
            key
        } else {
            format!("{table}.{key}")
        };
        if is_docredock(&full) {
            return Some("An mcp_servers.docredock setting exists that DocRedock did not write; it was left alone.");
        }
    }
    None
}

fn has_approval(lines: &[&str], range: (usize, usize)) -> bool {
    lines[range.0..=range.1]
        .iter()
        .any(|line| line.trim() == APPROVAL_LINE)
}

fn approval(state: State, change: Change) -> Decision {
    Decision {
        state,
        change,
        detail: None,
    }
}

/// The Codex config.toml file: the first Decision owns the sole Change (the mcp block),
/// the second reports the approval line inside it (its Change is never applied by the parent).
pub(super) fn codex_config(
    existing: Option<&str>,
    cli: &str,
    operation: Operation,
    auto_approve: Option<bool>,
) -> (Decision, Decision) {
    let Some(text) = existing else {
        return match operation {
            Operation::Status | Operation::Uninstall => {
                (missing(), approval(State::Missing, Change::Keep))
            }
            Operation::Install => {
                let approve = auto_approve == Some(true);
                let block = toml_block(cli, approve);
                let approval = if approve {
                    installed()
                } else {
                    approval(State::Missing, Change::Keep)
                };
                (write(format!("{block}\n")), approval)
            }
        };
    };
    let doc = Doc::new(text);
    if toml_has_ambiguous_markers(&doc.lines) {
        let decision =
            conflict("A multiline TOML string makes the DocRedock marker boundaries ambiguous.");
        return (decision.clone(), decision);
    }
    let range = match doc.find(is_toml_begin, is_toml_end) {
        Ok(range) => range,
        Err(message) => {
            let decision = conflict(&message);
            return (decision.clone(), decision);
        }
    };
    let outside: Vec<&str> = match range {
        Some((start, end)) => doc.lines[..start]
            .iter()
            .chain(doc.lines[end + 1..].iter())
            .copied()
            .collect(),
        None => doc.lines.clone(),
    };
    if let Some(detail) = toml_conflict(&outside) {
        let decision = conflict(detail);
        return (decision.clone(), decision);
    }
    let approved = range.is_some_and(|range| has_approval(&doc.lines, range));
    match operation {
        Operation::Status => {
            let mcp = match range {
                None => missing(),
                Some(range) => {
                    if doc.block_lines(range).join("\n") == toml_block(cli, approved) {
                        installed()
                    } else {
                        Decision {
                            state: State::Outdated,
                            change: Change::Keep,
                            detail: None,
                        }
                    }
                }
            };
            let approval = match (range, auto_approve) {
                (None, _) => approval(State::Missing, Change::Keep),
                (Some(_), None) if approved => installed(),
                (Some(_), None) => approval(State::Missing, Change::Keep),
                (Some(_), Some(true)) if approved => installed(),
                (Some(_), Some(true)) => {
                    approval(State::Outdated, Change::Write(toml_block(cli, true)))
                }
                (Some(_), Some(false)) if !approved => approval(State::Missing, Change::Keep),
                (Some(_), Some(false)) => approval(State::Outdated, Change::Delete),
            };
            (mcp, approval)
        }
        Operation::Install => {
            let target = auto_approve.unwrap_or(approved);
            let mcp = match range {
                Some(range) if doc.block_lines(range).join("\n") == toml_block(cli, target) => {
                    installed()
                }
                range => write(doc.put(range, &toml_block(cli, target))),
            };
            let approval = match (range, auto_approve) {
                (None, Some(true)) => installed(),
                (None, _) => approval(State::Missing, Change::Keep),
                (Some(_), None) if approved => installed(),
                (Some(_), None) => approval(State::Missing, Change::Keep),
                (Some(_), Some(want)) if want == approved => installed(),
                (Some(_), Some(true)) => {
                    approval(State::Outdated, Change::Write(toml_block(cli, true)))
                }
                (Some(_), Some(false)) => approval(State::Missing, Change::Delete),
            };
            (mcp, approval)
        }
        Operation::Uninstall => {
            let mcp = match range {
                None => missing(),
                Some(range) => match doc.take(range) {
                    None => Decision {
                        state: State::Missing,
                        change: Change::Delete,
                        detail: None,
                    },
                    Some(text) => Decision {
                        state: State::Missing,
                        change: Change::Write(text),
                        detail: None,
                    },
                },
            };
            let approval = if approved {
                approval(State::Missing, Change::Delete)
            } else {
                approval(State::Missing, Change::Keep)
            };
            (mcp, approval)
        }
    }
}
