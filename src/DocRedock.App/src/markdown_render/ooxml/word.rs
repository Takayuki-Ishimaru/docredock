use super::{
    add, content_types, escape, image_ids, image_relationships, media, media_name,
    owned_relationships, relationships, ImageIds, OFFICE_RELATIONSHIP, PNG, XML_HEADER,
};
use crate::{
    markdown_render::{
        assets::Picture,
        blocks::{Block, LineKind, Run, Runs, Style},
    },
    Error,
};
use std::{fmt::Write as _, fs::File};
use zip::ZipWriter;

const WORD: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
pub(super) const WORD_DRAWING: &str =
    "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing";

pub(super) fn write(archive: &mut ZipWriter<&mut File>, blocks: &[Block]) -> Result<(), Error> {
    let mut types = vec![
        (
            "word/document.xml".into(),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
        ),
        (
            "word/styles.xml".into(),
            "application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml",
        ),
    ];
    let media = media(blocks);
    for (&id, raster) in &media {
        let part = format!("word/media/{}", media_name(id));
        add(archive, &part, &raster.png)?;
        types.push((part, PNG));
    }
    add(archive, "[Content_Types].xml", content_types(types))?;
    add(
        archive,
        "_rels/.rels",
        relationships([("rId1", "officeDocument", "word/document.xml")]),
    )?;
    let ids = image_ids(&media);
    let mut rels = image_relationships(&ids, "media/");
    rels.push(("rId1".into(), "styles", "styles.xml".into()));
    add(
        archive,
        "word/_rels/document.xml.rels",
        owned_relationships(&rels),
    )?;
    add(archive, "word/styles.xml", styles())?;
    add(archive, "word/document.xml", document(blocks, &ids, 1)?)
}

pub(super) fn document(
    blocks: &[Block],
    ids: &ImageIds,
    first_picture_id: u32,
) -> Result<String, Error> {
    let mut output = format!(r#"{XML_HEADER}<w:document xmlns:w="{WORD}"><w:body>"#);
    let mut pictures = WordPictures {
        ids,
        next: first_picture_id,
    };
    for block in blocks {
        crate::cancellation::checkpoint()?;
        match block {
            Block::Line(kind, runs) => paragraph(&mut output, *kind, runs, false, &mut pictures, 9026),
            Block::Picture(picture) => {
                output.push_str("<w:p>");
                pictures.write(&mut output, picture, 9026);
                output.push_str("</w:p>");
            }
            Block::Code(code) => {
                for line in code.lines() {
                    output.push_str(r#"<w:p><w:pPr><w:pStyle w:val="DocRedockCode"/></w:pPr>"#);
                    run(&mut output, line, Style { code: true, ..Style::default() });
                    output.push_str("</w:p>");
                }
            }
            Block::Table(rows) => table(&mut output, rows, &mut pictures)?,
            Block::Rule => output.push_str(concat!(
                r#"<w:p><w:pPr><w:pBdr><w:bottom w:val="single" w:sz="6" w:space="1" w:color="B0B8C6"/>"#,
                "</w:pBdr></w:pPr></w:p>"
            )),
        }
    }
    output.push_str(concat!(
        r#"<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1440" w:right="1440" "#,
        r#"w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>"#,
        "</w:sectPr></w:body></w:document>"
    ));
    Ok(output)
}

fn paragraph(
    output: &mut String,
    kind: LineKind,
    runs: &Runs,
    bold: bool,
    pictures: &mut WordPictures<'_>,
    width: usize,
) {
    output.push_str("<w:p>");
    match kind {
        LineKind::Heading(level) => {
            let _ = write!(
                output,
                r#"<w:pPr><w:pStyle w:val="Heading{level}"/></w:pPr>"#
            );
        }
        LineKind::Item { depth, number } => {
            let indent = (depth.min(12) + 1) * 360;
            let _ = write!(
                output,
                r#"<w:pPr><w:ind w:left="{indent}" w:hanging="240"/></w:pPr>"#
            );
            let marker = number.map_or_else(|| "• ".to_owned(), |n| format!("{n}. "));
            run(output, &marker, Style::default());
        }
        LineKind::Quote => output.push_str(r#"<w:pPr><w:ind w:left="360"/></w:pPr>"#),
        LineKind::Paragraph => {}
    }
    for Run {
        text,
        style,
        picture,
    } in runs
    {
        if let Some(picture) = picture {
            pictures.write(output, picture, width);
        } else {
            run(
                output,
                text,
                Style {
                    bold: bold || style.bold,
                    ..*style
                },
            );
        }
    }
    output.push_str("</w:p>");
}

struct WordPictures<'a> {
    ids: &'a ImageIds,
    next: u32,
}

impl WordPictures<'_> {
    fn write(&mut self, output: &mut String, picture: &Picture, width: usize) {
        let (cx, cy) = picture.raster.fit(width as u32 * 635, 6_000_000, 9525);
        let id = self.next;
        self.next += 1;
        let relationship = &self.ids[&picture.raster.id];
        let alt = escape(&picture.alt);
        let drawing = "http://schemas.openxmlformats.org/drawingml/2006/main";
        let wp = WORD_DRAWING;
        let pic = "http://schemas.openxmlformats.org/drawingml/2006/picture";
        let _ = write!(
            output,
            concat!(
                r#"<w:r><w:drawing><wp:inline xmlns:wp="{wp}" xmlns:a="{drawing}" xmlns:pic="{pic}" xmlns:r="{rels}">"#,
                r#"<wp:extent cx="{cx}" cy="{cy}"/><wp:docPr id="{id}" name="Picture {id}" descr="{alt}"/>"#,
                r#"<a:graphic><a:graphicData uri="{pic}"><pic:pic><pic:nvPicPr><pic:cNvPr id="{id}" name="Picture {id}" descr="{alt}"/>"#,
                r#"<pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="{relationship}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>"#,
                r#"<pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>"#,
                r#"</pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r>"#,
            ),
            wp = wp,
            drawing = drawing,
            pic = pic,
            rels = OFFICE_RELATIONSHIP,
            cx = cx,
            cy = cy,
            id = id,
            alt = alt,
            relationship = relationship
        );
    }
}

fn run(output: &mut String, text: &str, style: Style) {
    output.push_str("<w:r><w:rPr>");
    if style.bold {
        output.push_str("<w:b/>");
    }
    if style.italic {
        output.push_str("<w:i/>");
    }
    if style.strike {
        output.push_str("<w:strike/>");
    }
    if style.code {
        output.push_str(r#"<w:rFonts w:ascii="Consolas" w:hAnsi="Consolas"/>"#);
    }
    output.push_str("</w:rPr>");
    for (index, line) in text.split('\n').enumerate() {
        if index != 0 {
            output.push_str("<w:br/>");
        }
        for (column, cell) in line.split('\t').enumerate() {
            if column != 0 {
                output.push_str("<w:tab/>");
            }
            let _ = write!(
                output,
                r#"<w:t xml:space="preserve">{}</w:t>"#,
                escape(cell)
            );
        }
    }
    output.push_str("</w:r>");
}

fn table(
    output: &mut String,
    rows: &[Vec<Runs>],
    pictures: &mut WordPictures<'_>,
) -> Result<(), Error> {
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    if width == 0 {
        return Ok(());
    }
    if width > 63 {
        return Err(Error::Unsupported(
            "A Word table cannot contain more than 63 columns.",
        ));
    }
    let column_width = 9026 / width;
    output.push_str(concat!(
        r#"<w:tbl><w:tblPr><w:tblW w:w="9026" w:type="dxa"/><w:tblBorders>"#,
        r#"<w:top w:val="single"/><w:left w:val="single"/><w:bottom w:val="single"/><w:right w:val="single"/>"#,
        r#"<w:insideH w:val="single"/><w:insideV w:val="single"/></w:tblBorders></w:tblPr><w:tblGrid>"#,
    ));
    for _ in 0..width {
        let _ = write!(output, r#"<w:gridCol w:w="{column_width}"/>"#);
    }
    output.push_str("</w:tblGrid>");
    for (row, cells) in rows.iter().enumerate() {
        output.push_str("<w:tr>");
        if row == 0 {
            output.push_str("<w:trPr><w:tblHeader/></w:trPr>");
        }
        for column in 0..width {
            let _ = write!(
                output,
                r#"<w:tc><w:tcPr><w:tcW w:w="{column_width}" w:type="dxa"/>"#
            );
            if row == 0 {
                output.push_str(r#"<w:shd w:val="clear" w:color="auto" w:fill="ECF1F9"/>"#);
            }
            output.push_str("</w:tcPr>");
            match cells.get(column) {
                Some(cell) => paragraph(
                    output,
                    LineKind::Paragraph,
                    cell,
                    row == 0,
                    pictures,
                    column_width,
                ),
                None => output.push_str("<w:p/>"),
            }
            output.push_str("</w:tc>");
        }
        output.push_str("</w:tr>");
    }
    output.push_str("</w:tbl>");
    Ok(())
}

fn styles() -> String {
    let mut xml = format!(r#"{XML_HEADER}<w:styles xmlns:w="{WORD}">"#);
    xml.push_str(concat!(
        r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>"#,
        r#"<w:style w:type="paragraph" w:styleId="DocRedockCode"><w:name w:val="DocRedock Code"/><w:basedOn w:val="Normal"/></w:style>"#,
    ));
    for level in 1..=6 {
        let height = 42 - level * 4;
        let outline = level - 1;
        let _ = write!(
            xml,
            concat!(
                r#"<w:style w:type="paragraph" w:styleId="Heading{level}"><w:name w:val="heading {level}"/>"#,
                r#"<w:basedOn w:val="Normal"/><w:pPr><w:keepNext/><w:outlineLvl w:val="{outline}"/></w:pPr>"#,
                r#"<w:rPr><w:b/><w:sz w:val="{height}"/></w:rPr></w:style>"#,
            ),
            level = level,
            outline = outline,
            height = height,
        );
    }
    xml.push_str("</w:styles>");
    xml
}
