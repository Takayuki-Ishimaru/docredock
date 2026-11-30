use crate::office::W_NS;
use crate::word_structure::ParagraphFormat;
use roxmltree::Node;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RevisionMode {
    #[default]
    Final,
    Markup,
    Reject,
}

impl RevisionMode {
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if value.eq_ignore_ascii_case("final") {
            Some(Self::Final)
        } else if value.eq_ignore_ascii_case("markup") {
            Some(Self::Markup)
        } else if value.eq_ignore_ascii_case("reject") {
            Some(Self::Reject)
        } else {
            None
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Final => "final",
            Self::Markup => "markup",
            Self::Reject => "reject",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RevisionReport {
    pub revisions_present: bool,
    pub deleted_text_present: bool,
    pub final_table_grid_unresolved: bool,
}

impl RevisionReport {
    pub fn inspect(root: Node<'_, '_>) -> Self {
        let mut report = Self::default();
        let mut deletion_end = 0;
        // Positions and preorder make this one pass, even with deeply nested revisions.
        for node in root.descendants().filter(Node::is_element) {
            let Some(name) = word_name(node) else {
                continue;
            };
            let kind = local_revision(node, name);
            report.revisions_present |= kind.is_some() || property_change(name);
            let range = node.range();
            if kind == Some(RevisionKind::Deleted) {
                deletion_end = deletion_end.max(range.end);
            }
            if range.start < deletion_end && matches!(name, "t" | "delText" | "drawing" | "pict") {
                report.deleted_text_present = true;
            }
        }
        report
    }

    pub fn merge(&mut self, other: Self) {
        self.revisions_present |= other.revisions_present;
        self.deleted_text_present |= other.deleted_text_present;
        self.final_table_grid_unresolved |= other.final_table_grid_unresolved;
    }

    pub fn sharing_required(self, mode: RevisionMode) -> bool {
        self.revisions_present && mode == RevisionMode::Markup
    }

    pub fn validate(
        self,
        mode: RevisionMode,
        sanitized: bool,
        allow_revision_sharing: bool,
    ) -> Result<(), &'static str> {
        if self.revisions_present && mode == RevisionMode::Reject {
            return Err("Tracked revisions are present; --revisions reject refused the export.");
        }
        if self.sharing_required(mode) && sanitized && !allow_revision_sharing {
            return Err(
                "Sanitized revision markup includes revision history. Use --revisions final or explicitly allow sharing with --allow-revision-sharing.",
            );
        }
        Ok(())
    }

    pub fn as_json(self, mode: RevisionMode) -> Value {
        let included = self.sharing_required(mode);
        json!({
            "required": included,
            "revisions_present": self.revisions_present,
            "revisions_included": included,
            "deleted_text_included": included && self.deleted_text_present,
            "revisions_policy": mode.as_str(),
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RevisionKind {
    Inserted,
    Deleted,
}

impl RevisionKind {
    fn tags(self) -> (&'static str, &'static str) {
        match self {
            Self::Inserted => ("<ins>", "</ins>"),
            Self::Deleted => ("<del>", "</del>"),
        }
    }
}

fn word_name<'a, 'input>(node: Node<'a, 'input>) -> Option<&'input str> {
    let name = node.tag_name();
    name.namespace()
        .filter(|namespace| W_NS.contains(namespace))?;
    Some(name.name())
}

fn child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    node.children()
        .find(|child| word_name(*child) == Some(name))
}

fn attribute<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<&'a str> {
    W_NS.iter()
        .find_map(|namespace| node.attribute((*namespace, name)))
}

fn property_change(name: &str) -> bool {
    matches!(
        name,
        "rPrChange"
            | "pPrChange"
            | "tblPrChange"
            | "tblPrExChange"
            | "trPrChange"
            | "tcPrChange"
            | "tblGridChange"
            | "sectPrChange"
            | "cellMerge"
            | "cellIns"
            | "cellDel"
            | "numberingChange"
    )
}

fn local_revision(node: Node<'_, '_>, name: &str) -> Option<RevisionKind> {
    match name {
        "del" | "moveFrom" | "delText" | "cellDel" => Some(RevisionKind::Deleted),
        "ins" | "moveTo" | "cellIns" => Some(RevisionKind::Inserted),
        "tr" | "tc" => {
            let (properties, deletion, insertion) = if name == "tr" {
                ("trPr", "del", "ins")
            } else {
                ("tcPr", "cellDel", "cellIns")
            };
            let properties = child(node, properties)?;
            if child(properties, deletion).is_some() {
                Some(RevisionKind::Deleted)
            } else {
                child(properties, insertion).map(|_| RevisionKind::Inserted)
            }
        }
        _ => None,
    }
}

pub fn is_wrapper(node: Node<'_, '_>) -> bool {
    matches!(word_name(node), Some("ins" | "del" | "moveFrom" | "moveTo"))
}

pub fn revision_kind(node: Node<'_, '_>) -> Option<RevisionKind> {
    let mut inserted = None;
    for ancestor in node.ancestors() {
        match word_name(ancestor).and_then(|name| local_revision(ancestor, name)) {
            Some(RevisionKind::Deleted) => return Some(RevisionKind::Deleted),
            new @ Some(RevisionKind::Inserted) => inserted = new,
            None => (),
        }
    }
    inserted
}

pub fn keep_node(node: Node<'_, '_>, mode: RevisionMode) -> bool {
    if node.ancestors().filter_map(word_name).any(property_change) {
        return false;
    }
    mode == RevisionMode::Markup || revision_kind(node) != Some(RevisionKind::Deleted)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RevisionStyle {
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    code: bool,
    color: Option<[u8; 3]>,
    highlight: Option<&'static str>,
}

impl RevisionStyle {
    pub fn from_run(node: Node<'_, '_>) -> Self {
        let Some(properties) = child(node, "rPr") else {
            return Self::default();
        };
        let on = |name| {
            child(properties, name).is_some_and(|node| {
                attribute(node, "val").is_none_or(|value| {
                    !["0", "false", "off", "none"]
                        .iter()
                        .any(|off| value.eq_ignore_ascii_case(off))
                })
            })
        };
        Self {
            bold: on("b"),
            italic: on("i"),
            underline: on("u"),
            strike: on("strike") || on("dstrike"),
            ..Self::default()
        }
    }

    pub(crate) fn from_readable_run(node: Node<'_, '_>, code_style: bool) -> Self {
        let mut style = Self::from_run(node);
        let properties = child(node, "rPr");
        let value = |name| {
            properties
                .and_then(|node| child(node, name))
                .and_then(|node| attribute(node, "val"))
        };
        let fonts = properties.and_then(|node| child(node, "rFonts"));
        style.code = code_style
            || fonts.is_some_and(|node| {
                ["ascii", "hAnsi", "eastAsia", "cs"]
                    .into_iter()
                    .filter_map(|attribute_name| attribute(node, attribute_name))
                    .any(crate::word_structure::inline_code_font)
            });
        style.color = value("color").and_then(rgb);
        style.highlight = value("highlight").and_then(highlight);
        style
    }

    fn write(self, output: &mut String, value: &str, mode: TextMode) {
        let markdown = !matches!(mode, TextMode::Html);
        let tags = if markdown {
            [
                (self.bold, "**", "**"),
                (self.italic, "_", "_"),
                (self.underline, "<u>", "</u>"),
                (self.strike, "~~", "~~"),
            ]
        } else {
            [
                (self.bold, "<strong>", "</strong>"),
                (self.italic, "<em>", "</em>"),
                (self.underline, "<u>", "</u>"),
                (self.strike, "<s>", "</s>"),
            ]
        };
        let text = value.trim();
        if text.is_empty() {
            mode.write(output, value);
            return;
        }
        // Delimiters must touch the styled text, including where a Word run has padding.
        let leading = value.len() - value.trim_start().len();
        mode.write(output, &value[..leading]);
        if let Some([r, g, b]) = self.color {
            let _ = write!(output, "<span style=\"color:#{r:02X}{g:02X}{b:02X}\">");
        }
        match self.highlight {
            Some("yellow") => output.push_str("<mark>"),
            Some(color) => {
                let _ = write!(output, "<mark style=\"background-color:{color}\">");
            }
            None => (),
        }
        for (enabled, open, _) in tags {
            if enabled {
                output.push_str(open);
            }
        }
        if self.code && markdown {
            let fence = code_fence(text, 1);
            output.push_str(&fence);
            if text.starts_with('\u{0060}') || text.ends_with('\u{0060}') {
                output.push(' ');
                output.push_str(text);
                output.push(' ');
            } else {
                output.push_str(text);
            }
            output.push_str(&fence);
        } else if self.code {
            output.push_str("<code>");
            write_html_literal(output, text);
            output.push_str("</code>");
        } else {
            mode.write(output, text);
        }
        for (enabled, _, close) in tags.into_iter().rev() {
            if enabled {
                output.push_str(close);
            }
        }
        if self.highlight.is_some() {
            output.push_str("</mark>");
        }
        if self.color.is_some() {
            output.push_str("</span>");
        }
        mode.write(output, &value[leading + text.len()..]);
    }
}

fn rgb(value: &str) -> Option<[u8; 3]> {
    if value.len() != 6 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let component = |start| u8::from_str_radix(&value[start..start + 2], 16).ok();
    Some([component(0)?, component(2)?, component(4)?])
}

fn highlight(value: &str) -> Option<&'static str> {
    Some(match value {
        "black" => "#000000",
        "blue" => "#0000FF",
        "cyan" => "#00FFFF",
        "darkBlue" => "#000080",
        "darkCyan" => "#008080",
        "darkGray" => "#808080",
        "darkGreen" => "#008000",
        "darkMagenta" => "#800080",
        "darkRed" => "#800000",
        "darkYellow" => "#808000",
        "green" => "#00FF00",
        "lightGray" => "#C0C0C0",
        "magenta" => "#FF00FF",
        "red" => "#FF0000",
        "white" => "#FFFFFF",
        "yellow" => "yellow",
        _ => return None,
    })
}

fn code_fence(value: &str, minimum: usize) -> String {
    let mut longest = 0;
    let mut count = 0;
    for byte in value.bytes() {
        if byte == b'\x60' {
            count += 1;
            longest = longest.max(count);
        } else {
            count = 0;
        }
    }
    "\u{0060}".repeat(minimum.max(longest + 1))
}

#[derive(Clone, Copy)]
enum TextMode {
    Html,
    Markdown,
    TableCell,
}

impl TextMode {
    fn write(self, output: &mut String, text: &str) {
        match self {
            Self::Markdown => crate::render::write_inline(output, text),
            Self::TableCell => crate::render::write_table_inline(output, text),
            Self::Html => write_html_literal(output, text),
        }
    }
}

fn write_html_literal(output: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' => output.push_str("&gt;"),
            '\0' => output.push('\u{fffd}'),
            _ => output.push(ch),
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
struct Span {
    text: String,
    kind: Option<RevisionKind>,
    style: RevisionStyle,
    link: Option<Arc<str>>,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct RevisionText {
    spans: Vec<Span>,
    len: usize,
    paragraph: ParagraphFormat,
}

impl RevisionText {
    pub fn push(&mut self, text: &str, kind: Option<RevisionKind>) {
        self.push_styled(text, kind, RevisionStyle::default());
    }

    pub fn push_styled(&mut self, text: &str, kind: Option<RevisionKind>, style: RevisionStyle) {
        self.push_linked(text, kind, style, None);
    }

    pub(crate) fn push_linked(
        &mut self,
        text: &str,
        kind: Option<RevisionKind>,
        style: RevisionStyle,
        link: Option<&Arc<str>>,
    ) {
        if text.is_empty() {
            return;
        }
        self.len += text.len();
        if let Some(previous) = self
            .spans
            .last_mut()
            .filter(|span| span.kind == kind && span.style == style && span.link.as_ref() == link)
        {
            previous.text.push_str(text);
        } else {
            self.spans.push(Span {
                text: text.to_owned(),
                kind,
                style,
                link: link.cloned(),
            });
        }
    }

    pub fn append(&mut self, other: RevisionText) {
        if self.is_empty() {
            *self = other;
            return;
        }
        self.len += other.len;
        let mut spans = other.spans.into_iter();
        if let Some(first) = spans.next() {
            if let Some(last) = self.spans.last_mut().filter(|span| {
                span.kind == first.kind && span.style == first.style && span.link == first.link
            }) {
                last.text.push_str(&first.text);
            } else {
                self.spans.push(first);
            }
        }
        self.spans.extend(spans);
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn is_blank(&self) -> bool {
        self.spans.iter().all(|span| span.text.trim().is_empty())
    }

    pub fn has_marks(&self) -> bool {
        self.spans.iter().any(|span| span.kind.is_some())
    }

    pub(crate) fn set_paragraph_format(&mut self, format: ParagraphFormat) {
        self.paragraph = format;
    }

    pub(crate) fn paragraph_format(&self) -> ParagraphFormat {
        self.paragraph
    }

    pub(crate) fn has_formatting(&self) -> bool {
        self.paragraph != ParagraphFormat::Body
            || self
                .spans
                .iter()
                .any(|span| span.style != RevisionStyle::default() || span.link.is_some())
    }

    pub fn into_text(self) -> String {
        if self.spans.len() == 1 {
            return self.spans.into_iter().next().unwrap().text;
        }
        let mut text = String::with_capacity(self.len);
        for span in self.spans {
            text.push_str(&span.text);
        }
        text
    }

    pub fn as_html(&self, output: &mut String) {
        self.write(output, TextMode::Html);
    }

    pub(crate) fn write_markdown(&self, output: &mut String, in_cell: bool) {
        self.write(output, if in_cell { TextMode::TableCell } else { TextMode::Markdown });
    }

    pub(crate) fn write_paragraph_markdown(&self, output: &mut String) {
        match self.paragraph {
            ParagraphFormat::Heading(level) => {
                output.push_str(&"#".repeat(usize::from(level.min(6))));
                output.push(' ');
            }
            ParagraphFormat::List(item) => {
                output.push_str(&"  ".repeat(item.level));
                if let Some(number) = item.number {
                    let _ = write!(output, "{}. ", number.min(999_999_999));
                } else {
                    output.push_str("- ");
                }
            }
            ParagraphFormat::Code if !self.has_marks() => {
                let text = self.plain_lines();
                let fence = code_fence(&text, 3);
                output.push_str(&fence);
                output.push('\n');
                output.push_str(&text);
                if !text.ends_with('\n') {
                    output.push('\n');
                }
                output.push_str(&fence);
                return;
            }
            ParagraphFormat::Body | ParagraphFormat::Code => (),
        }
        self.write_markdown(output, false);
    }

    pub(crate) fn write_paragraph_html(&self, output: &mut String) {
        match self.paragraph {
            ParagraphFormat::Heading(level) => {
                let level = level.min(6);
                let _ = write!(output, "<h{level}>");
                self.as_html(output);
                let _ = writeln!(output, "</h{level}>");
            }
            ParagraphFormat::List(item) => {
                let tag = if let Some(number) = item.number {
                    let _ = write!(output, "<ol start=\"{number}\"");
                    "ol"
                } else {
                    output.push_str("<ul");
                    "ul"
                };
                if item.level != 0 {
                    let _ = write!(
                        output,
                        " style=\"margin-inline-start:{}em\"",
                        item.level * 2
                    );
                }
                output.push_str("><li>");
                self.as_html(output);
                let _ = writeln!(output, "</li></{tag}>");
            }
            ParagraphFormat::Code if !self.has_marks() => {
                output.push_str("<pre><code>");
                write_html_literal(output, &self.plain_lines());
                output.push_str("</code></pre>\n");
            }
            ParagraphFormat::Body | ParagraphFormat::Code => {
                output.push_str("<p>");
                self.as_html(output);
                output.push_str("</p>\n");
            }
        }
    }

    fn plain_lines(&self) -> String {
        let mut output = String::with_capacity(self.len);
        self.spans
            .iter()
            .for_each(|span| output.push_str(&span.text));
        output
    }

    fn write(&self, output: &mut String, mode: TextMode) {
        let markdown = !matches!(mode, TextMode::Html);
        let line_break = match mode {
            TextMode::Markdown => "\n",
            TextMode::TableCell => "<br>",
            TextMode::Html => "<br>\n",
        };
        let mut line_start = true;
        let mut current_kind = None;
        let mut current_link = None;
        for span in &self.spans {
            for line in span.text.split_inclusive('\n') {
                let newline = line.ends_with('\n');
                let text = if newline {
                    line.trim_end_matches(['\r', '\n'])
                } else {
                    line
                };
                let text = if markdown && line_start {
                    text.trim_start()
                } else {
                    text
                };
                if !text.is_empty() {
                    if current_kind != span.kind {
                        write_link_close(output, &mut current_link, markdown);
                        write_revision_close(output, &mut current_kind);
                        if let Some(kind) = span.kind {
                            output.push_str(kind.tags().0);
                            current_kind = Some(kind);
                        }
                    }
                    if current_link != span.link.as_deref() {
                        write_link_close(output, &mut current_link, markdown);
                        if let Some(target) = span.link.as_deref() {
                            if markdown {
                                output.push('[');
                            } else {
                                output.push_str("<a href=\"");
                                write_html_literal(output, target);
                                output.push_str("\">");
                            }
                            current_link = Some(target);
                        }
                    }
                    span.style.write(output, text, mode);
                    line_start = false;
                }
                if newline {
                    write_link_close(output, &mut current_link, markdown);
                    write_revision_close(output, &mut current_kind);
                    output.push_str(line_break);
                    line_start = true;
                }
            }
        }
        write_link_close(output, &mut current_link, markdown);
        write_revision_close(output, &mut current_kind);
    }
}

fn write_link_close(output: &mut String, current: &mut Option<&str>, markdown: bool) {
    if let Some(target) = current.take() {
        if markdown {
            output.push_str("](");
            write_html_literal(output, target);
            output.push(')');
        } else {
            output.push_str("</a>");
        }
    }
}

fn write_revision_close(output: &mut String, current: &mut Option<RevisionKind>) {
    if let Some(kind) = current.take() {
        output.push_str(kind.tags().1);
    }
}

pub fn final_table_grid_has_ambiguous_columns(table: Node<'_, '_>) -> bool {
    let mut patterns = table
        .children()
        .filter(|row| {
            word_name(*row) == Some("tr") && revision_kind(*row) != Some(RevisionKind::Deleted)
        })
        .map(|row| {
            let mut column = child(row, "trPr")
                .and_then(|properties| child(properties, "gridBefore"))
                .and_then(|before| attribute(before, "val"))
                .and_then(|count| count.parse::<u32>().ok())
                .unwrap_or(0) as u64;
            let mut deleted: Vec<(u64, u64)> = Vec::new();
            for cell in row.children().filter(|cell| word_name(*cell) == Some("tc")) {
                let span = child(cell, "tcPr")
                    .and_then(|p| child(p, "gridSpan"))
                    .and_then(|span| attribute(span, "val"))
                    .and_then(|count| count.parse::<u32>().ok())
                    .filter(|&count| count != 0)
                    .unwrap_or(1) as u64;
                let end = column + span;
                if revision_kind(cell) == Some(RevisionKind::Deleted) {
                    if let Some(previous) =
                        deleted.last_mut().filter(|previous| previous.1 == column)
                    {
                        previous.1 = end;
                    } else {
                        deleted.push((column, end));
                    }
                }
                column = end;
            }
            deleted
        });
    patterns
        .next()
        .is_some_and(|first| patterns.any(|pattern| pattern != first))
}

/// Notes apply to the owning paragraph or table; nested tables have their own notes.
pub fn notes_for_block<'a, 'input>(
    block: Node<'a, 'input>,
    is_visible: impl Fn(Node<'a, 'input>) -> bool,
) -> Vec<String> {
    let table = word_name(block) == Some("tbl");
    let mut positions = HashMap::new();
    if table {
        for (row_position, row) in block
            .children()
            .filter(|child| word_name(*child) == Some("tr"))
            .enumerate()
        {
            positions.insert(row.id(), row_position + 1);
            for (cell_position, cell) in row
                .children()
                .filter(|child| word_name(*child) == Some("tc"))
                .enumerate()
            {
                positions.insert(cell.id(), cell_position + 1);
            }
        }
    } else {
        for name in ["tr", "tc"] {
            if let Some(node) = block
                .ancestors()
                .find(|node| word_name(*node) == Some(name))
            {
                positions.insert(
                    node.id(),
                    node.prev_siblings()
                        .filter(|sibling| word_name(*sibling) == Some(name))
                        .count(),
                );
            }
        }
    }
    let mut owner_properties = HashSet::new();
    block
        .descendants()
        .filter_map(|change| {
            let name = word_name(change)?;
            let owner = change.parent()?;
            let owner_name = word_name(owner)?;
            if !property_change(name) && !matches!(name, "ins" | "del") {
                return None;
            }
            if change
                .ancestors()
                .skip(1)
                .filter_map(word_name)
                .any(property_change)
                || table
                    && change
                        .ancestors()
                        .find(|node| word_name(*node) == Some("tbl"))
                        != Some(block)
                || !is_visible(change)
            {
                return None;
            }
            let description = match name {
                "ins" | "del"
                    if owner_name == "trPr"
                        || owner_name == "rPr"
                            && owner.parent().and_then(word_name) == Some("pPr") =>
                {
                    let subject = if owner_name == "trPr" {
                        "行"
                    } else {
                        "段落区切り"
                    };
                    let action = if name == "ins" {
                        "を追加"
                    } else {
                        "を削除"
                    };
                    format!("{subject}{action}")
                }
                "ins" | "del" => return None,
                "cellIns" => "セルを追加".into(),
                "cellDel" => "セルを削除".into(),
                "cellMerge" => format!(
                    "セル結合: {} → {}",
                    attribute(change, "vMergeOrig").unwrap_or("なし"),
                    attribute(change, "vMerge").unwrap_or("なし")
                ),
                "numberingChange" => format!(
                    "番号: {} → 現在の番号",
                    attribute(change, "original").unwrap_or("以前の番号")
                ),
                _ => {
                    // A property group has one previous revision state in OOXML.
                    // Skip duplicate records from malformed groups instead of rescanning them.
                    if !owner_properties.insert(owner.id()) {
                        return None;
                    }
                    format_changed_properties(child(change, owner_name), owner)
                }
            };
            let mut context = Vec::new();
            for (name, label) in [("tr", "行"), ("tc", "セル")] {
                if let Some(node) = change
                    .ancestors()
                    .find(|node| word_name(*node) == Some(name))
                {
                    if let Some(position) = positions.get(&node.id()) {
                        context.push(format!("{label}{position}"));
                    }
                }
            }
            if context.is_empty() {
                context.push(if table { "表" } else { "段落" }.into());
            }
            Some(format!("変更履歴（{}）: {description}", context.join("・")))
        })
        .collect()
}

fn format_changed_properties(previous: Option<Node<'_, '_>>, current: Node<'_, '_>) -> String {
    fn properties(node: Node<'_, '_>) -> BTreeMap<String, String> {
        let mut result: BTreeMap<String, String> = BTreeMap::new();
        for child in node.children() {
            let Some(name) = word_name(child) else {
                continue;
            };
            if property_change(name) || is_wrapper(child) {
                continue;
            }
            let label = match name {
                "b" => "太字",
                "i" => "斜体",
                "strike" => "取り消し線",
                "dstrike" => "二重取り消し線",
                "u" => "下線",
                "rStyle" => "文字スタイル",
                "pStyle" => "段落スタイル",
                "rFonts" => "フォント",
                "sz" => "文字サイズ（半ポイント）",
                "color" => "文字色",
                "highlight" => "強調色",
                "vanish" => "非表示",
                "jc" => "配置",
                "ind" => "インデント",
                "spacing" => "間隔",
                "numPr" => "段落番号",
                "outlineLvl" => "見出しレベル",
                "tabs" => "タブ位置",
                "tblW" => "表幅",
                "tcW" => "セル幅",
                "gridSpan" => "列の結合数",
                "vMerge" => "縦の結合",
                "gridCol" => "列幅",
                "tblBorders" => "表罫線",
                "tcBorders" => "セル罫線",
                "tblLayout" => "表レイアウト",
                "trHeight" => "行高",
                "gridBefore" => "行の前の列数",
                "gridAfter" => "行の後の列数",
                "shd" => "背景",
                "vAlign" => "縦配置",
                "tblHeader" => "見出し行",
                "cantSplit" => "行の分割禁止",
                "pgSz" => "用紙サイズ",
                "pgMar" => "ページ余白",
                "keepNext" => "次の段落と同じページ",
                "keepLines" => "段落を同じページ",
                "pageBreakBefore" => "段落前の改ページ",
                _ => name,
            };
            let mut attributes = child.attributes().into_iter().collect::<Vec<_>>();
            attributes.sort_by_key(|attribute| attribute.name());
            let value = if child.children().any(|node| node.is_element()) {
                child
                    .children()
                    .filter(|node| node.is_element())
                    .map(|node| {
                        let values = node
                            .attributes()
                            .into_iter()
                            .map(|attribute| attribute.value())
                            .collect::<Vec<_>>()
                            .join("/");
                        format!("{}={values}", node.tag_name().name())
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            } else if attributes.is_empty() {
                "on".into()
            } else {
                attributes
                    .into_iter()
                    .map(|attribute| {
                        if attribute.name() == "val" {
                            attribute.value().to_owned()
                        } else {
                            format!("{}={}", attribute.name(), attribute.value())
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            result
                .entry(label.into())
                .and_modify(|previous| {
                    previous.push_str(", ");
                    previous.push_str(&value);
                })
                .or_insert(value);
        }
        result
    }

    let before = previous.map(properties).unwrap_or_default();
    let after = properties(current);
    let mut labels = before.keys().chain(after.keys()).collect::<Vec<_>>();
    labels.sort_unstable();
    labels.dedup();
    let differences = labels
        .into_iter()
        .filter_map(|label| {
            let original = before.get(label);
            let new = after.get(label);
            (original != new).then(|| {
                format!(
                    "{label}: {} → {}",
                    original.map_or("継承", String::as_str),
                    new.map_or("継承", String::as_str)
                )
            })
        })
        .collect::<Vec<_>>();
    if differences.is_empty() {
        "書式の変更（現在の値は同一）".into()
    } else {
        differences.join("; ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{render, Block, Document, Format, Section};

    fn xml(body: &str) -> String {
        format!(
            r#"<w:body xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="urn:fake">{body}</w:body>"#
        )
    }

    #[test]
    fn recognizes_word_revisions_and_enforces_sharing_policy() {
        let source = xml(r#"
            <w:p><w:del><w:ins><w:r><w:delText>old</w:delText></w:r></w:ins></w:del>
            <w:moveTo><w:r><w:t>new</w:t></w:r></w:moveTo><m:del><w:r><w:t>safe</w:t></w:r></m:del></w:p>
            <w:tbl><w:tr><w:trPr><w:del/></w:trPr><w:tc><w:p><w:r><w:t>deleted row</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
            <w:p><w:r><w:rPr><w:rPrChange><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr><w:t>styled</w:t></w:r></w:p>
        "#);
        for namespace in W_NS {
            assert_revision_modes(&source.replace(W_NS[0], namespace));
        }
    }

    fn assert_revision_modes(source: &str) {
        let document = roxmltree::Document::parse(source).unwrap();
        let body = document.root_element();
        let text = |content: &str| {
            body.descendants()
                .find(|node| node.is_element() && node.text() == Some(content))
                .unwrap()
        };
        assert_eq!(revision_kind(text("old")), Some(RevisionKind::Deleted));
        assert_eq!(revision_kind(text("new")), Some(RevisionKind::Inserted));
        assert_eq!(revision_kind(text("safe")), None);
        assert!(!keep_node(text("deleted row"), RevisionMode::Final));
        assert!(keep_node(text("deleted row"), RevisionMode::Markup));
        assert!(!keep_node(
            body.descendants()
                .find(|node| word_name(*node) == Some("i"))
                .unwrap(),
            RevisionMode::Markup
        ));
        let report = RevisionReport::inspect(body);
        assert!(report.revisions_present && report.deleted_text_present);
        assert!(report.validate(RevisionMode::Markup, false, false).is_ok());
        assert!(report.validate(RevisionMode::Markup, true, false).is_err());
        assert!(report.validate(RevisionMode::Markup, true, true).is_ok());
        assert!(report.validate(RevisionMode::Final, true, false).is_ok());
        assert!(report.validate(RevisionMode::Reject, false, true).is_err());
        assert_eq!(
            report.as_json(RevisionMode::Final)["deleted_text_included"],
            false
        );
        assert_eq!(
            report.as_json(RevisionMode::Markup)["deleted_text_included"],
            true
        );
    }

    #[test]
    fn escaped_text_and_typed_marks_survive_markdown_and_structured_html() {
        let mut text = RevisionText::default();
        text.push("Before ", None);
        text.push("old", Some(RevisionKind::Deleted));
        text.push_styled(
            "new",
            Some(RevisionKind::Inserted),
            RevisionStyle {
                bold: true,
                ..RevisionStyle::default()
            },
        );
        text.push(" <ins>literal & true</ins>", None);
        let mut html = String::new();
        text.as_html(&mut html);
        assert_eq!(
            html,
            "Before <del>old</del><ins><strong>new</strong></ins> &lt;ins&gt;literal &amp; true&lt;/ins&gt;"
        );
        let mut next = RevisionText::default();
        next.push("x|y\ncontinued", Some(RevisionKind::Deleted));
        let markdown = render::markdown(&Document {
            format: Format::Docx,
            sections: vec![Section {
                title: None,
                blocks: vec![
                    Block::RevisionParagraph(text),
                    Block::RevisionTable(vec![vec![next]]),
                ],
            }],
        })
        .unwrap();
        assert!(markdown.contains(
            "Before <del>old</del><ins>**new**</ins> &lt;ins&gt;literal &amp; true&lt;/ins&gt;"
        ));
        assert!(markdown.contains(r"| <del>x\|y</del><br><del>continued</del> |"));
    }

    #[test]
    fn final_table_keeps_deleted_column_uncertainty_separate_from_revision_notes() {
        let source = xml(r#"
            <w:tbl><w:tr><w:tc><w:tcPr><w:cellDel/></w:tcPr></w:tc><w:tc/></w:tr>
            <w:tr><w:tc/><w:tc><w:tcPr><w:cellDel/></w:tcPr></w:tc></w:tr></w:tbl>
            <w:tbl><w:tr><w:tc><w:tcPr><w:gridSpan w:val="2"/><w:cellDel/></w:tcPr></w:tc><w:tc/></w:tr>
            <w:tr><w:tc><w:tcPr><w:cellDel/></w:tcPr></w:tc><w:tc><w:tcPr><w:cellDel/></w:tcPr></w:tc><w:tc/></w:tr></w:tbl>
            <w:p><w:r><w:rPr><w:b/><w:rPrChange><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr></w:r></w:p>
        "#);
        let document = roxmltree::Document::parse(&source).unwrap();
        let mut blocks = document.root_element().children().filter(Node::is_element);
        let ambiguous = blocks.next().unwrap();
        assert!(final_table_grid_has_ambiguous_columns(ambiguous));
        assert_eq!(
            notes_for_block(ambiguous, |_| true),
            [
                "変更履歴（行1・セル1）: セルを削除",
                "変更履歴（行2・セル2）: セルを削除"
            ]
        );
        assert!(!final_table_grid_has_ambiguous_columns(
            blocks.next().unwrap()
        ));
        let paragraph = blocks.next().unwrap();
        let notes = notes_for_block(paragraph, |_| true);
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains("太字: 継承 → on"));
        assert!(notes[0].contains("斜体: on → 継承"));
        assert!(notes_for_block(paragraph, |_| false).is_empty());
    }
}
