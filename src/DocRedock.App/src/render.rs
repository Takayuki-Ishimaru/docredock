use crate::word_structure::ParagraphFormat;
use crate::{Block, Document, Error};

const MAX_OUTPUT_BYTES: usize = 64 * 1024 * 1024;

pub(crate) fn markdown(document: &Document) -> Result<String, Error> {
    markdown_with_assets(document, None)
}

pub(crate) fn markdown_with_assets(
    document: &Document,
    asset_directory: Option<&str>,
) -> Result<String, Error> {
    let mut output = String::new();
    let mut has_text = false;
    let mut image_number = 0;
    for section in &document.sections {
        if let Some(title) = section.title.as_deref() {
            write_heading(&mut output, title);
            has_text |= document.format == crate::Format::Pptx
                && title.starts_with("スライド ")
                && title.contains(" — ");
        }
        let mut previous_list = false;
        for block in &section.blocks {
            let current_list = matches!(
                block,
                Block::RevisionParagraph(text)
                    if !text.is_blank()
                        && matches!(text.paragraph_format(), ParagraphFormat::List(_))
            );
            if current_list && previous_list && output.ends_with("\n\n") {
                output.pop();
            }
            let start = output.len();
            let emitted = if let (Block::Picture(picture), Some(directory)) = (block, asset_directory) {
                image_number += 1;
                let name = crate::markdown_assets::filename(image_number);
                picture.markdown(&mut output, &format!("{directory}/{name}"));
                true
            } else {
                write_block(&mut output, block)?
            };
            has_text |= emitted;
            if output.len() != start {
                previous_list = current_list;
            }
            check_size(&output)?;
        }
    }
    if !has_text {
        return Err(Error::Unsupported(
            "The document has no extractable text. Image-only pages require OCR.",
        ));
    }
    let end = output.trim_end().len();
    output.truncate(end);
    output.push('\n');
    check_size(&output)?;
    Ok(output)
}

pub(crate) fn write_heading(output: &mut String, title: &str) {
    output.push_str("## ");
    write_cell(output, title);
    output.push_str("\n\n");
}

pub(crate) fn write_block(output: &mut String, block: &Block) -> Result<bool, Error> {
    match block {
        Block::Paragraph(value) if !value.trim().is_empty() => {
            for line in value.lines() {
                write_inline(output, line.trim());
                output.push('\n');
            }
            output.push('\n');
            Ok(true)
        }
        Block::PptxText(text) if !text.is_blank() => {
            text.write_markdown(output);
            Ok(true)
        }
        Block::Table(rows) if rows.iter().flatten().any(|s| !s.trim().is_empty()) => {
            write_table(output, rows, true, |output, text| {
                write_cell_with(output, text, write_table_inline)
            })?;
            Ok(true)
        }
        Block::RevisionParagraph(text) if !text.is_blank() => {
            text.write_paragraph_markdown(output);
            output.push_str("\n\n");
            Ok(true)
        }
        Block::RevisionTable(rows) if rows.iter().flatten().any(|cell| !cell.is_blank()) => {
            write_table(output, rows, false, |output, text| {
                text.write_markdown(output, true)
            })?;
            Ok(true)
        }
        Block::Diagram(diagram) => Ok(diagram.write_markdown(output)),
        Block::Picture(picture) if !picture.alt().is_empty() => {
            write_cell(output, picture.alt());
            output.push_str("\n\n");
            Ok(true)
        }
        Block::WordBreak(marker) => {
            use crate::model::WordBreak;
            output.push_str(match marker {
                WordBreak::Page => "---\n\n",
                WordBreak::Landscape => "<!-- section:landscape -->\n\n",
                WordBreak::Portrait => "<!-- section:portrait -->\n\n",
            });
            Ok(false)
        }
        _ => Ok(false),
    }
}

fn write_table<T>(
    output: &mut String,
    rows: &[Vec<T>],
    pad_short_rows: bool,
    write_value: impl Fn(&mut String, &T),
) -> Result<(), Error> {
    let width = rows.iter().map(Vec::len).max().unwrap_or_default();
    for (index, row) in rows.iter().enumerate() {
        output.push('|');
        let cell_count = if pad_short_rows || index == 0 {
            width
        } else {
            row.len()
        };
        for column in 0..cell_count {
            output.push(' ');
            if let Some(value) = row.get(column) {
                write_value(output, value);
            }
            output.push_str(" |");
        }
        output.push('\n');
        if index == 0 {
            output.push('|');
            for _ in 0..width {
                output.push_str(" --- |");
            }
            output.push('\n');
        }
        check_size(output)?;
    }
    output.push('\n');
    Ok(())
}

pub(crate) fn write_cell(output: &mut String, value: &str) {
    write_cell_with(output, value, write_inline);
}

fn write_cell_with(output: &mut String, value: &str, emit: fn(&mut String, &str)) {
    for (index, line) in value.lines().enumerate() {
        if index != 0 {
            output.push(' ');
        }
        emit(output, line.trim());
    }
}

pub(crate) fn write_inline(output: &mut String, value: &str) {
    write_inline_context(output, value, false);
}

pub(crate) fn write_table_inline(output: &mut String, value: &str) {
    // A closing angle bracket in a table cell cannot introduce a block quote.
    write_inline_context(output, value, true);
}

fn write_inline_context(output: &mut String, value: &str, table_cell: bool) {
    // Protect block markers and inline syntax when document text is emitted as
    // Markdown. Text selected from a source document is never raw markup.
    let leading_digits = value.bytes().take_while(u8::is_ascii_digit).count();
    for (index, unit) in value.char_indices() {
        match unit {
            '&' => output.push_str("&amp;"),
            '<' => output.push_str("&lt;"),
            '>' if !table_cell => output.push_str("&gt;"),
            '\t' => output.push(' '),
            '\0' => output.push('\u{fffd}'),
            '\\' | '[' | ']' | '*' | '_' | '~' | '\u{0060}' | '|' | '#' | '!' | '-' | '+' | '='
                if index == 0 || !matches!(unit, '-' | '+' | '=') =>
            {
                output.push('\\');
                output.push(unit);
            }
            '.' | ')'
                if (1..=9).contains(&leading_digits)
                    && index == leading_digits
                    && value
                        .as_bytes()
                        .get(index + 1)
                        .is_none_or(u8::is_ascii_whitespace) =>
            {
                output.push('\\');
                output.push(unit);
            }
            _ => output.push(unit),
        }
    }
}

pub(crate) fn check_size(output: &str) -> Result<(), Error> {
    if output.len() > MAX_OUTPUT_BYTES {
        Err(Error::Unsupported("The converted Markdown exceeds 64 MiB."))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Format, Section};

    #[test]
    fn source_markup_stays_literal_and_table_columns_align() {
        let document = Document {
            format: Format::Docx,
            sections: vec![Section {
                title: Some("検証 & text".into()),
                blocks: vec![
                    Block::Paragraph("1. <b>A & B</b>\n- [x](y)\n# title".into()),
                    Block::Table(vec![vec!["A|B".into()], vec!["C\nD".into(), "日本".into()]]),
                ],
            }],
        };
        let rendered = markdown(&document).unwrap();
        assert_eq!(
            rendered,
            "## 検証 &amp; text\n\n1\\. &lt;b&gt;A &amp; B&lt;/b&gt;\n\\- \\[x\\](y)\n\\# title\n\n| A\\|B |  |\n| --- | --- |\n| C D | 日本 |\n"
        );
    }

    #[test]
    fn dotted_headings_and_version_cells_keep_their_decimal_points() {
        let mut output = String::new();
        write_heading(&mut output, "1.1 Purpose");
        write_block(
            &mut output,
            &Block::Table(vec![vec!["Version".into(), "1.2".into()]]),
        )
        .unwrap();
        assert_eq!(output, "## 1.1 Purpose\n\n| Version | 1.2 |\n| --- | --- |\n\n");

        output.clear();
        write_inline(&mut output, "1. Literal list marker");
        assert_eq!(output, r"1\. Literal list marker");
    }

    #[test]
    fn a_title_and_blank_cells_are_not_text() {
        let document = Document {
            format: Format::Xlsx,
            sections: vec![Section {
                title: Some("Sheet".into()),
                blocks: vec![Block::Table(vec![vec!["".into(), " \t".into()]])],
            }],
        };
        assert!(matches!(markdown(&document), Err(Error::Unsupported(_))));
    }
}
