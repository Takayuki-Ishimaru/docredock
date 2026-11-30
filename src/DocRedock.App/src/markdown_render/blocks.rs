use super::{
    assets::{Assets, Picture},
    RenderFormat, MAX_BLOCKS, MAX_DEPTH, MAX_TABLE_CELLS,
};
use crate::Error;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Style {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
}

pub(super) struct Run {
    pub text: String,
    pub style: Style,
    pub picture: Option<Picture>,
}

pub(super) type Runs = Vec<Run>;

#[derive(Clone, Copy)]
pub(super) enum LineKind {
    Heading(u8),
    Paragraph,
    Item { depth: usize, number: Option<u64> },
    Quote,
}

pub(super) enum Block {
    Line(LineKind, Runs),
    Code(String),
    Table(Vec<Vec<Runs>>),
    Picture(Picture),
    Rule,
}

pub(super) fn plain(runs: &Runs) -> String {
    runs.iter().map(|run| run.text.as_str()).collect()
}

pub(super) fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS
}

pub(super) fn rendered_lines(block: &Block) -> Vec<String> {
    match block {
        Block::Line(kind, runs) => {
            let mut text = plain(runs);
            match kind {
                LineKind::Item { depth, number } => {
                    let indent = "  ".repeat(*depth);
                    let marker = number.map_or_else(|| "- ".to_owned(), |n| format!("{n}. "));
                    text = format!("{indent}{marker}{text}");
                }
                LineKind::Quote => text = format!("> {text}"),
                _ => {}
            }
            text.split('\n').map(str::to_owned).collect()
        }
        Block::Code(code) => code.lines().map(str::to_owned).collect(),
        Block::Table(rows) => rows
            .iter()
            .map(|row| row.iter().map(plain).collect::<Vec<_>>().join(" | "))
            .collect(),
        Block::Picture(picture) => vec![picture.alt.clone()],
        Block::Rule => vec!["--------------------------------".into()],
    }
}

pub(super) fn pictures(block: &Block) -> Box<dyn Iterator<Item = &Picture> + '_> {
    match block {
        Block::Line(_, runs) => Box::new(runs.iter().filter_map(|run| run.picture.as_ref())),
        Block::Table(rows) => Box::new(
            rows.iter()
                .flatten()
                .flatten()
                .filter_map(|run| run.picture.as_ref()),
        ),
        Block::Picture(picture) => Box::new(std::iter::once(picture)),
        _ => Box::new(std::iter::empty()),
    }
}

struct Image {
    source: String,
    alternate: String,
    depth: usize,
}

#[derive(Default)]
struct State {
    blocks: Vec<Block>,
    runs: Runs,
    line: Option<LineKind>,
    style: Style,
    quote_depth: usize,
    lists: Vec<Option<u64>>,
    table: Option<Vec<Vec<Runs>>>,
    code: Option<String>,
    image: Option<Image>,
    is_mermaid: bool,
    cells: usize,
    image_omission: bool,
    mermaid_omission: bool,
}

impl State {
    fn flush(&mut self) {
        if !self.runs.is_empty() {
            self.blocks.push(Block::Line(
                self.line.take().unwrap_or(LineKind::Paragraph),
                std::mem::take(&mut self.runs),
            ));
        } else {
            self.line = None;
        }
    }

    fn text(&mut self, text: &str, inline_code: bool) {
        if text.is_empty() {
            return;
        }
        if let Some(code) = &mut self.code {
            code.push_str(text);
            return;
        }
        let style = Style {
            code: self.style.code || inline_code,
            ..self.style
        };
        if let Some(run) = self
            .runs
            .last_mut()
            .filter(|run| run.style == style && run.picture.is_none())
        {
            run.text.push_str(text);
        } else {
            self.runs.push(Run {
                text: text.to_owned(),
                style,
                picture: None,
            });
        }
    }

    fn start(&mut self, tag: Tag<'_>, depth: usize) -> Result<(), Error> {
        match tag {
            Tag::Heading { level, .. } => {
                self.flush();
                self.line = Some(LineKind::Heading(level as u8));
            }
            Tag::Paragraph if self.line.is_none() => {
                self.line = Some(if self.quote_depth == 0 {
                    LineKind::Paragraph
                } else {
                    LineKind::Quote
                });
            }
            Tag::BlockQuote(_) => self.quote_depth += 1,
            Tag::List(start) => {
                self.flush();
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                let depth = self.lists.len().saturating_sub(1);
                let number = self.lists.last_mut().and_then(|counter| {
                    let current = (*counter)?;
                    *counter = current.checked_add(1);
                    Some(current)
                });
                self.line = Some(LineKind::Item { depth, number });
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                self.code = Some(String::new());
                self.is_mermaid = mermaid_fence(&kind);
            }
            Tag::Table(_) => {
                self.flush();
                self.table = Some(Vec::new());
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.push(Vec::new());
                }
            }
            Tag::TableCell => {
                self.cells += 1;
                if self.cells > MAX_TABLE_CELLS {
                    return Err(Error::Unsupported(
                        "The Markdown table cell limit was exceeded.",
                    ));
                }
            }
            Tag::Emphasis => self.style.italic = true,
            Tag::Strong => self.style.bold = true,
            Tag::Strikethrough => self.style.strike = true,
            Tag::Image { dest_url, .. } => {
                self.image = Some(Image {
                    source: dest_url.into_string(),
                    alternate: String::new(),
                    depth,
                });
            }
            _ => {}
        }
        Ok(())
    }

    fn end(&mut self, tag: TagEnd, assets: &mut Assets<'_>) -> Result<(), Error> {
        match tag {
            TagEnd::Heading(_) | TagEnd::Paragraph | TagEnd::Item => self.flush(),
            TagEnd::BlockQuote(_) => self.quote_depth = self.quote_depth.saturating_sub(1),
            TagEnd::List(_) => {
                self.lists.pop();
            }
            TagEnd::CodeBlock => {
                if let Some(code) = self.code.take() {
                    if self.is_mermaid {
                        match assets.diagram(&code)? {
                            Some(raster) => {
                                self.blocks.push(Block::Picture(Picture {
                                    raster,
                                    alt: "Mermaid diagram".to_owned(),
                                }));
                                return Ok(());
                            }
                            None => self.mermaid_omission = true,
                        }
                    }
                    self.blocks.push(Block::Code(code));
                }
            }
            TagEnd::TableCell => {
                if let Some(row) = self.table.as_mut().and_then(|table| table.last_mut()) {
                    row.push(std::mem::take(&mut self.runs));
                }
            }
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.blocks.push(Block::Table(table));
                }
            }
            TagEnd::Emphasis => self.style.italic = false,
            TagEnd::Strong => self.style.bold = false,
            TagEnd::Strikethrough => self.style.strike = false,
            _ => {}
        }
        Ok(())
    }
}

pub(super) fn mermaid_fence(kind: &CodeBlockKind<'_>) -> bool {
    matches!(kind, CodeBlockKind::Fenced(language) if
        language.split_ascii_whitespace().next()
            .is_some_and(|language| language.eq_ignore_ascii_case("mermaid")))
}

pub(super) fn parse(
    markdown: &str,
    format: RenderFormat,
    assets: &mut Assets<'_>,
) -> Result<(Vec<Block>, Vec<String>), Error> {
    let mut state = State::default();
    let mut depth = 0usize;
    for (index, event) in Parser::new_ext(markdown, options()).enumerate() {
        if index % 4096 == 0 {
            crate::cancellation::checkpoint()?;
        }
        if let Some(image) = &mut state.image {
            match &event {
                Event::Text(value) | Event::Code(value) => image.alternate.push_str(value),
                Event::SoftBreak | Event::HardBreak => image.alternate.push(' '),
                _ => {}
            }
        }
        match event {
            Event::Start(tag) => {
                depth += 1;
                if depth > MAX_DEPTH {
                    return Err(Error::Unsupported(
                        "The Markdown nesting limit was exceeded.",
                    ));
                }
                if state.image.is_none() {
                    state.start(tag, depth)?;
                }
            }
            Event::End(tag) => {
                if let Some(image) = &state.image {
                    if tag == TagEnd::Image && depth == image.depth {
                        let image = state.image.take().expect("image is present");
                        let raster = assets.image(&image.source)?;
                        state.image_omission |= raster.is_none();
                        let picture = raster.map(|raster| Picture {
                            raster,
                            alt: image.alternate.clone(),
                        });
                        state.runs.push(Run {
                            text: image.alternate,
                            style: state.style,
                            picture,
                        });
                    }
                } else {
                    state.end(tag, assets)?;
                }
                depth = depth.saturating_sub(1);
            }
            _ if state.image.is_some() => {}
            Event::Text(value) => state.text(&value, false),
            Event::Code(value) => state.text(&value, true),
            Event::SoftBreak => state.text(" ", false),
            Event::HardBreak => state.text("\n", false),
            Event::TaskListMarker(checked) => {
                state.text(if checked { "[x] " } else { "[ ] " }, false)
            }
            Event::Rule => {
                state.flush();
                state.blocks.push(Block::Rule);
            }
            _ => {}
        }
        if state.blocks.len() > MAX_BLOCKS {
            return Err(Error::Unsupported("The Markdown block limit was exceeded."));
        }
    }
    state.flush();
    let mut warnings = Vec::new();
    let xlsx_tables = format == RenderFormat::Xlsx
        && state
            .blocks
            .iter()
            .any(|item| matches!(item, Block::Table(_)));
    if state.image_omission {
        warnings.push(
            "Unavailable or unsupported Markdown images were written as alternate text.".into(),
        );
    }
    if state.mermaid_omission {
        warnings.push(if xlsx_tables {
            "Mermaid blocks outside the XLSX worksheet tables were omitted.".into()
        } else {
            "Mermaid diagrams were written as source code.".into()
        });
    }
    if xlsx_tables
        && state
            .blocks
            .iter()
            .any(|item| !matches!(item, Block::Table(_) | Block::Picture(_)))
    {
        warnings.push(
            "XLSX places Markdown tables in the worksheet; some text outside the tables was omitted.".into(),
        );
    }
    Ok((state.blocks, warnings))
}
