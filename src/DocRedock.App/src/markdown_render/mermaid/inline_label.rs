//! Parses Mermaid label text into inert styled text runs for SVG rendering.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::fmt::Write;

const MAX_SOURCE_CHARS: usize = 512;
const MAX_RUNS: usize = 256;
const MAX_LINES: usize = 64;
const MAX_EMPH_DEPTH: usize = 8;
const MIN_COLUMNS: usize = 1;
const MAX_COLUMNS: usize = 120;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Run {
    pub(super) text: String,
    pub(super) bold: bool,
    pub(super) italic: bool,
    pub(super) code: bool,
    pub(super) strike: bool,
}

pub(super) fn svg_line(svg: &mut String, line: &[Run], x: f64, y: f64, anchor: &str, style: &str) {
    write!(
        svg,
        r#"<text x="{x:.2}" y="{y:.2}" text-anchor="{anchor}" xml:space="preserve" {style}>"#
    )
    .unwrap();
    for run in line {
        svg.push_str("<tspan");
        for (on, attributes) in [
            (run.bold, r#" font-weight="bold""#),
            (run.italic, r#" font-style="italic""#),
            (run.code, r#" font-family="monospace""#),
            (run.strike, r#" text-decoration="line-through""#),
        ] {
            if on {
                svg.push_str(attributes);
            }
        }
        svg.push('>');
        super::escape(svg, &run.text);
        svg.push_str("</tspan>");
    }
    svg.push_str("</text>");
}

/// Keep indentation and line breaks inside quoted Markdown strings.
pub(super) fn logical_lines(source: &str) -> Result<Vec<&str>, &'static str> {
    let mut lines = Vec::new();
    let (mut start, mut offset) = (0, 0);
    let mut quote = None;
    for raw in source.split_inclusive('\n') {
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        if quote.is_none() && line.trim_start().starts_with("%%") {
            if line.trim_start().starts_with("%%{") {
                return Err(super::BAD_DIRECTIVE);
            }
            offset += raw.len();
            start = offset;
            continue;
        }
        scan_markdown_quotes(line, &mut quote);
        let line_end = offset + line.len();
        offset += raw.len();
        if quote.is_none() {
            lines.push(&source[start..line_end]);
            start = offset;
        }
    }
    if quote.is_some() {
        return Err("Unclosed Mermaid Markdown string");
    }
    Ok(lines)
}

fn scan_markdown_quotes(line: &str, quote: &mut Option<u8>) {
    let mut bytes = line.bytes().peekable();
    let mut plain = None;
    let mut previous = None;
    while let Some(byte) = bytes.next() {
        let before = previous.replace(byte);
        if let Some(end) = *quote {
            if byte == b'\\' {
                bytes.next();
            } else if byte == b'`' && bytes.peek() == Some(&end) {
                bytes.next();
                *quote = None;
            }
        } else if let Some(end) = plain {
            if byte == b'\\' {
                bytes.next();
            } else if byte == end {
                plain = None;
            }
        } else if matches!(byte, b'"' | b'\'')
            && before.is_none_or(|byte| byte.is_ascii_whitespace() || b"[({:|,=".contains(&byte))
        {
            if bytes.peek() == Some(&b'`') {
                bytes.next();
                *quote = Some(byte);
            } else {
                plain = Some(byte);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Style {
    bold: bool,
    italic: bool,
    code: bool,
    strike: bool,
}

enum Tok {
    Word(Vec<(String, Style)>),
    Space,
    Break,
}

/// Character display width: 2 for East Asian wide/fullwidth ranges, else 1.
fn char_width(c: char) -> usize {
    let cp = c as u32;
    let wide = matches!(cp,
        0x1100..=0x115F | 0x2E80..=0x303E | 0x3041..=0x33FF | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF | 0xA000..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
        | 0xFE10..=0xFE19 | 0xFE30..=0xFE6F | 0xFF00..=0xFF60 | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F | 0x1F900..=0x1F9FF | 0x20000..=0x3FFFD);
    if wide {
        2
    } else {
        1
    }
}

pub(super) fn str_width(s: &str) -> usize {
    s.chars().map(char_width).sum()
}

fn run(text: String, style: Style) -> Run {
    Run {
        text,
        bold: style.bold,
        italic: style.italic,
        code: style.code,
        strike: style.strike,
    }
}

fn is_hard_break(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    let inner: String = lower[1..lower.len() - 1]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    inner == "br" || inner == "br/"
}

pub(super) fn parse(source: &str, columns: usize) -> Result<Vec<Vec<Run>>, &'static str> {
    if source.is_empty() || source.chars().count() > MAX_SOURCE_CHARS {
        return Err("label source is empty or too long");
    }
    if !(MIN_COLUMNS..=MAX_COLUMNS).contains(&columns) {
        return Err("label column width out of range");
    }

    let opts = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(source, opts);

    let mut tokens: Vec<Tok> = Vec::new();
    let mut bold = 0usize;
    let mut italic = 0usize;
    let mut strike = 0usize;
    let mut depth = 0usize;
    let mut saw_paragraph = false;
    let mut paragraph_count = 0usize;

    for event in parser {
        match event {
            Event::Start(tag) => {
                depth += 1;
                if depth > MAX_EMPH_DEPTH {
                    return Err("label nesting too deep");
                }
                match tag {
                    Tag::Paragraph => {
                        paragraph_count += 1;
                        if paragraph_count > 1 {
                            return Err("multiple blocks in label");
                        }
                        saw_paragraph = true;
                    }
                    Tag::Strong => bold += 1,
                    Tag::Emphasis => italic += 1,
                    Tag::CodeBlock(_) => return Err("code block in label"),
                    Tag::Strikethrough => strike += 1,
                    _ => return Err("unsupported markup in label"),
                }
            }
            Event::End(end) => {
                depth = depth.saturating_sub(1);
                match end {
                    TagEnd::Strong => bold = bold.saturating_sub(1),
                    TagEnd::Emphasis => italic = italic.saturating_sub(1),
                    TagEnd::Strikethrough => strike = strike.saturating_sub(1),
                    _ => {}
                }
            }
            Event::Text(t) => {
                let style = Style {
                    bold: bold > 0,
                    italic: italic > 0,
                    code: false,
                    strike: strike > 0,
                };
                push_text(&mut tokens, &t, style)?;
            }
            Event::InlineHtml(html) => {
                let lower = html.to_ascii_lowercase();
                if lower.starts_with("<br") && lower.ends_with('>') && is_hard_break(&lower) {
                    tokens.push(Tok::Break);
                } else {
                    return Err("raw html in label");
                }
            }
            Event::SoftBreak | Event::HardBreak => tokens.push(Tok::Break),
            Event::Code(c) => {
                let style = Style {
                    bold: bold > 0,
                    italic: italic > 0,
                    code: true,
                    strike: strike > 0,
                };
                append_fragment(&mut tokens, c.as_ref().to_string(), style);
            }
            Event::Html(_) => return Err("html block in label"),
            Event::InlineMath(_) | Event::DisplayMath(_) => return Err("math in label"),
            Event::TaskListMarker(_) => return Err("list in label"),
            _ => return Err("unsupported content in label"),
        }
    }

    if !saw_paragraph {
        return Err("label has no text block");
    }
    wrap_tokens(&tokens, columns)
}

pub(super) fn plain_breaks(
    source: &str,
    columns: usize,
) -> Result<Option<Vec<Vec<Run>>>, &'static str> {
    let mut tokens = Vec::new();
    let mut start = 0;
    for (at, character) in source.char_indices() {
        if at < start {
            continue;
        }
        let size = match character {
            '\n' => 1,
            '<' => ["<br>", "<br/>", "<br />"]
                .iter()
                .find(|tag| {
                    source[at..]
                        .get(..tag.len())
                        .is_some_and(|text| text.eq_ignore_ascii_case(tag))
                })
                .map_or(0, |tag| tag.len()),
            _ => 0,
        };
        if size == 0 {
            continue;
        }
        push_text(&mut tokens, &source[start..at], Style::default())?;
        tokens.push(Tok::Break);
        start = at + size;
    }
    if start == 0 {
        return Ok(None);
    }
    if source.chars().count() > MAX_SOURCE_CHARS {
        return Err("label too long");
    }
    push_text(&mut tokens, &source[start..], Style::default())?;
    wrap_tokens(&tokens, columns).map(Some)
}

fn append_fragment(tokens: &mut Vec<Tok>, frag: String, style: Style) {
    if frag.is_empty() {
        return;
    }
    if let Some(Tok::Word(frags)) = tokens.last_mut() {
        if let Some(last) = frags.last_mut() {
            if last.1 == style {
                last.0.push_str(&frag);
                return;
            }
        }
        frags.push((frag, style));
    } else {
        tokens.push(Tok::Word(vec![(frag, style)]));
    }
}

fn push_text(tokens: &mut Vec<Tok>, text: &str, style: Style) -> Result<(), &'static str> {
    let mut rest = text;
    while !rest.is_empty() {
        let is_ws = rest.starts_with(char::is_whitespace);
        let idx = rest
            .find(|c: char| c.is_whitespace() != is_ws)
            .unwrap_or(rest.len());
        let (part, tail) = rest.split_at(idx);
        if is_ws {
            tokens.push(Tok::Space);
        } else {
            append_fragment(tokens, part.to_string(), style);
        }
        rest = tail;
    }
    if tokens.len() > MAX_RUNS * 2 {
        return Err("label too many tokens");
    }
    Ok(())
}

fn wrap_tokens(tokens: &[Tok], columns: usize) -> Result<Vec<Vec<Run>>, &'static str> {
    let mut lines: Vec<Vec<Run>> = Vec::new();
    let mut cur: Vec<Run> = Vec::new();
    let mut width = 0usize;
    let mut pending_space = false;

    for tok in tokens {
        match tok {
            Tok::Space => pending_space = true,
            Tok::Break => {
                lines.push(std::mem::take(&mut cur));
                width = 0;
                pending_space = false;
                if lines.len() > MAX_LINES {
                    return Err("label too many lines");
                }
            }
            Tok::Word(frags) => {
                let w: usize = frags.iter().map(|(t, _)| str_width(t)).sum();
                let last_style = frags[frags.len() - 1].1;
                let mut sep = pending_space && width > 0;
                pending_space = false;
                if width + if sep { 1 } else { 0 } + w > columns && width > 0 {
                    lines.push(std::mem::take(&mut cur));
                    width = 0;
                    sep = false;
                    if lines.len() > MAX_LINES {
                        return Err("label too many lines");
                    }
                }
                if sep {
                    cur.push(Run {
                        text: " ".to_string(),
                        bold: last_style.bold,
                        italic: last_style.italic,
                        code: last_style.code,
                        strike: last_style.strike,
                    });
                    width += 1;
                }
                if width + w <= columns {
                    for (text, style) in frags {
                        cur.push(run(text.clone(), *style));
                    }
                    width += w;
                } else {
                    let mut chunk = String::new();
                    for (text, style) in frags {
                        for ch in text.chars() {
                            let cwidth = char_width(ch);
                            if width + cwidth > columns && width != 0 {
                                if !chunk.is_empty() {
                                    cur.push(run(std::mem::take(&mut chunk), *style));
                                }
                                lines.push(std::mem::take(&mut cur));
                                if lines.len() > MAX_LINES {
                                    return Err("label too many lines");
                                }
                                width = 0;
                            }
                            chunk.push(ch);
                            width += cwidth;
                        }
                        if !chunk.is_empty() {
                            cur.push(run(std::mem::take(&mut chunk), *style));
                        }
                    }
                }
            }
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if lines.is_empty() || lines.len() > MAX_LINES {
        return Err("label has no renderable text");
    }
    let mut run_count = 0usize;
    for line in &lines {
        run_count += line.len();
        if line.iter().flat_map(|run| run.text.chars()).any(|c| {
            matches!(c, '\u{0}'..='\u{8}' | '\u{b}' | '\u{c}' | '\u{e}'..='\u{1f}' | '\u{fffe}' | '\u{ffff}')
        }) {
            return Err("Invalid character in Mermaid Markdown label");
        }
    }
    if run_count > MAX_RUNS {
        return Err("label too many runs");
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Vec<Run>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.iter().map(|r| r.text.as_str()).collect())
            .collect()
    }

    #[test]
    fn emphasis_nesting_and_code_are_preserved() {
        let lines = parse("start **bold *nested*** and `x+1` ~~gone~~", 80).unwrap();
        assert_eq!(
            plain(&lines),
            vec!["start bold nested and x+1 gone".to_string()]
        );
        for (term, b, i, c, s) in [
            ("bold", true, false, false, false),
            ("nested", true, true, false, false),
            ("x+1", false, false, true, false),
            ("gone", false, false, false, true),
        ] {
            assert!(
                lines[0].iter().any(|r| r.text.contains(term)
                    && (r.bold, r.italic, r.code, r.strike) == (b, i, c, s)),
                "{term}"
            );
        }
    }

    #[test]
    fn wraps_on_words_and_preserves_styles_and_breaks() {
        let lines = parse("**one two** _three four_  \nfive<br/>六七", 7).unwrap();
        assert_eq!(
            plain(&lines),
            vec!["one two", "three", "four", "five", "六七"]
        );
        assert!(lines[0].iter().all(|r| r.bold));
        assert!(lines[1].iter().all(|r| r.italic) && lines[2].iter().all(|r| r.italic));
    }

    #[test]
    fn unsupported_or_unbounded_rich_text_fails_closed() {
        for source in [
            "<script>x</script>",
            "[x](https://example.invalid)",
            "![x](a.png)",
            "# Header",
            "one\n- list",
        ] {
            assert!(parse(source, 30).is_err(), "{source}");
        }
        assert!(parse(&"a".repeat(513), 30).is_err());
        assert!(parse("hello", 0).is_err());
    }

    #[test]
    fn br_variants_soft_breaks_and_long_words() {
        assert_eq!(plain(&parse("a<br>b<br />c", 30).unwrap()), ["a", "b", "c"]);
        assert_eq!(plain(&parse("one\ntwo", 30).unwrap()), ["one", "two"]);
        let long = "x".repeat(25);
        let lines = parse(&long, 10).unwrap();
        assert_eq!(plain(&lines), ["xxxxxxxxxx", "xxxxxxxxxx", "xxxxx"]);
        assert!(parse("x", 120).is_ok());
        assert!(parse("x", 121).is_err());
    }

    #[test]
    fn nested_same_style_wrapped_word_code_spaces_and_limits() {
        let line = parse("**A __B__ C** and `x   y`", 40).unwrap().remove(0);
        assert!(line.iter().any(|r| r.text.contains("C") && r.bold));
        assert!(line.iter().any(|r| r.text == "x   y" && r.code));
        assert_eq!(
            plain(&parse("one ab**cd**ef", 6).unwrap()),
            ["one", "abcdef"]
        );
        assert_eq!(plain(&parse("ab**cd**efgh", 4).unwrap()), ["abcd", "efgh"]);
        assert_eq!(plain(&parse(" a  b ", 30).unwrap()), ["a b"]);
        assert_eq!(plain(&parse("one\t two", 30).unwrap()), ["one two"]);
        assert_eq!(plain(&parse("日本語", 4).unwrap()), ["日本", "語"]);
        assert_eq!(parse(&("a<br>".repeat(63) + "z"), 30).unwrap().len(), 64);
        assert!(parse(&("a<br>".repeat(64) + "z"), 30).is_err());
        assert!(parse("> block quote", 30).is_err());
    }
}
