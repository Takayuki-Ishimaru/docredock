use super::{
    add, content_types, escape, image_ids, image_relationships, media, media_name,
    owned_relationships, relationships, ImageIds, OFFICE_RELATIONSHIP, PNG, XML_HEADER,
};
use crate::{
    markdown_render::blocks::{pictures, plain, rendered_lines, Block},
    Error,
};
use std::{fmt::Write as _, fs::File};
use zip::ZipWriter;

const SHEET: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
pub(super) const DRAWING: &str =
    "http://schemas.openxmlformats.org/drawingml/2006/spreadsheetDrawing";
pub(super) const DRAWING_TYPE: &str = "application/vnd.openxmlformats-officedocument.drawing+xml";

pub(super) fn write(archive: &mut ZipWriter<&mut File>, blocks: &[Block]) -> Result<(), Error> {
    let mut types = vec![
        (
            "xl/workbook.xml".into(),
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml",
        ),
        (
            "xl/worksheets/sheet1.xml".into(),
            "application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml",
        ),
    ];
    let (worksheet, rows) = worksheet(blocks)?;
    let mut drawing_link = String::new();
    let media = media(blocks);
    if !media.is_empty() {
        let drawing = "xl/drawings/drawing1.xml";
        types.push((drawing.into(), DRAWING_TYPE));
        for (&id, raster) in &media {
            let part = format!("xl/media/{}", media_name(id));
            add(archive, &part, &raster.png)?;
            types.push((part, PNG));
        }
        let ids = image_ids(&media);
        let rels = image_relationships(&ids, "../media/");
        add(
            archive,
            drawing,
            drawing_part(&drawing_anchors(blocks, rows, 1, &ids)?),
        )?;
        add(
            archive,
            "xl/drawings/_rels/drawing1.xml.rels",
            owned_relationships(&rels),
        )?;
        add(
            archive,
            "xl/worksheets/_rels/sheet1.xml.rels",
            relationships([("rId1", "drawing", "../drawings/drawing1.xml")]),
        )?;
        drawing_link = drawing_reference("rId1");
    }
    add(archive, "[Content_Types].xml", content_types(types))?;
    add(
        archive,
        "_rels/.rels",
        relationships([("rId1", "officeDocument", "xl/workbook.xml")]),
    )?;
    add(
        archive,
        "xl/_rels/workbook.xml.rels",
        relationships([("rId1", "worksheet", "worksheets/sheet1.xml")]),
    )?;
    add(
        archive,
        "xl/workbook.xml",
        format!(
            r#"{XML_HEADER}<workbook xmlns="{SHEET}" xmlns:r="{OFFICE_RELATIONSHIP}"><sheets><sheet name="Sheet1" sheetId="1" r:id="rId1"/></sheets></workbook>"#
        ),
    )?;
    add(
        archive,
        "xl/worksheets/sheet1.xml",
        format!("{worksheet}{drawing_link}</worksheet>"),
    )
}

pub(super) fn worksheet(blocks: &[Block]) -> Result<(String, usize), Error> {
    let tables = blocks.iter().any(|block| matches!(block, Block::Table(_)));
    let mut output = format!(r#"{XML_HEADER}<worksheet xmlns="{SHEET}"><sheetData>"#);
    let mut row = 0;
    for block in blocks {
        crate::cancellation::checkpoint()?;
        match block {
            Block::Table(rows) => {
                for cells in rows {
                    row += 1;
                    write_row(&mut output, row, cells.iter().map(plain))?;
                }
            }
            Block::Picture(_) => {}
            block if !tables => {
                for line in rendered_lines(block) {
                    row += 1;
                    write_row(&mut output, row, [line])?;
                }
            }
            _ => {}
        }
    }
    output.push_str("</sheetData>");
    Ok((output, row))
}

pub(super) fn drawing_reference(id: &str) -> String {
    format!(r#"<drawing xmlns="{SHEET}" xmlns:r="{OFFICE_RELATIONSHIP}" r:id="{id}"/>"#)
}

pub(super) fn drawing_part(anchors: &str) -> String {
    format!(r#"{XML_HEADER}<xdr:wsDr xmlns:xdr="{DRAWING}">{anchors}</xdr:wsDr>"#)
}

pub(super) fn drawing_anchors(
    blocks: &[Block],
    mut row: usize,
    first_id: u32,
    ids: &ImageIds,
) -> Result<String, Error> {
    let mut xml = String::new();
    let a = "http://schemas.openxmlformats.org/drawingml/2006/main";
    row = row.saturating_add(1);
    for (index, picture) in blocks.iter().flat_map(pictures).enumerate() {
        crate::cancellation::checkpoint()?;
        let (cx, cy) = picture.raster.fit(6_400_000, 6_000_000, 9525);
        if row >= 1_048_576 || xml.len() > 64 * 1024 * 1024 {
            return Err(Error::Unsupported(
                "The worksheet drawing exceeds its row or XML limits.",
            ));
        }
        let id = first_id
            .checked_add(index as u32)
            .ok_or(Error::InvalidInput(
                "The worksheet drawing has no available shape ID.",
            ))?;
        let alt = escape(&picture.alt);
        let embed = &ids[&picture.raster.id];
        let _ = write!(
            xml,
            concat!(
                r#"<xdr:oneCellAnchor xmlns:xdr="{xdr}" xmlns:a="{a}" xmlns:r="{r}">"#,
                r#"<xdr:from><xdr:col>0</xdr:col><xdr:colOff>0</xdr:colOff><xdr:row>{row}</xdr:row><xdr:rowOff>0</xdr:rowOff></xdr:from>"#,
                r#"<xdr:ext cx="{cx}" cy="{cy}"/><xdr:pic><xdr:nvPicPr><xdr:cNvPr id="{id}" name="Picture {id}" descr="{alt}"/><xdr:cNvPicPr/></xdr:nvPicPr>"#,
                r#"<xdr:blipFill><a:blip r:embed="{embed}"/><a:stretch><a:fillRect/></a:stretch></xdr:blipFill>"#,
                r#"<xdr:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></xdr:spPr>"#,
                r#"</xdr:pic><xdr:clientData/></xdr:oneCellAnchor>"#,
            ),
            xdr = DRAWING,
            a = a,
            r = OFFICE_RELATIONSHIP,
            row = row,
            cx = cx,
            cy = cy,
            id = id,
            alt = alt,
            embed = embed,
        );
        row = row.saturating_add(cy.div_ceil(190_500) as usize + 1);
    }
    Ok(xml)
}

fn write_row(
    output: &mut String,
    row: usize,
    cells: impl IntoIterator<Item = String>,
) -> Result<(), Error> {
    if row > 1_048_576 {
        return Err(Error::Unsupported("The XLSX row limit was exceeded."));
    }
    let _ = write!(output, r#"<row r="{row}">"#);
    for (column, text) in cells.into_iter().enumerate() {
        if column >= 16_384 || text.encode_utf16().count() > 32_767 {
            return Err(Error::Unsupported(
                "The XLSX column or cell text limit was exceeded.",
            ));
        }
        let name = column_name(column + 1);
        let _ = write!(
            output,
            r#"<c r="{name}{row}" t="inlineStr"><is><t xml:space="preserve">{}</t></is></c>"#,
            escape(&text)
        );
        if output.len() > 64 * 1024 * 1024 {
            return Err(Error::Unsupported(
                "The generated worksheet exceeds 64 MiB.",
            ));
        }
    }
    output.push_str("</row>");
    Ok(())
}

pub(super) fn column_name(mut column: usize) -> String {
    let mut reversed = Vec::with_capacity(3);
    while column != 0 {
        column -= 1;
        reversed.push(char::from(b'A' + (column % 26) as u8));
        column /= 26;
    }
    reversed.into_iter().rev().collect()
}
