use super::{
    assets::Raster,
    blocks::{pictures, Block},
    RenderFormat,
};
use crate::Error;
use std::{collections::BTreeMap, fs::File, io::Write, path::Path};
use zip::{write::SimpleFileOptions, ZipWriter};

mod pptx;
mod template;
mod word;
mod xlsx;

const RELATIONSHIPS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const OFFICE_RELATIONSHIP: &str =
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const XML_HEADER: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>"#;
const PNG: &str = "image/png";
type ImageIds = BTreeMap<usize, String>;

fn media(blocks: &[Block]) -> BTreeMap<usize, &Raster> {
    blocks
        .iter()
        .flat_map(pictures)
        .map(|picture| (picture.raster.id, picture.raster.as_ref()))
        .collect()
}

fn media_name(id: usize) -> String {
    format!("docredock-image-{id}.png")
}

fn image_ids(media: &BTreeMap<usize, &Raster>) -> ImageIds {
    media
        .keys()
        .map(|id| (*id, format!("rIdDocRedockImage{id}")))
        .collect()
}

fn image_relationships(ids: &ImageIds, directory: &str) -> Vec<(String, &'static str, String)> {
    ids.iter()
        .map(|(id, name)| {
            (
                name.clone(),
                "image",
                format!("{directory}{}", media_name(*id)),
            )
        })
        .collect()
}

fn owned_relationships(entries: &[(String, &'static str, String)]) -> String {
    relationships(
        entries
            .iter()
            .map(|(id, kind, target)| (id.as_str(), *kind, target.as_str())),
    )
}

pub(super) fn write(
    output: &mut File,
    format: RenderFormat,
    blocks: &[Block],
    title: Option<&str>,
    template: Option<&Path>,
) -> Result<(), Error> {
    if let Some(path) = template {
        return self::template::write(output, path, format, blocks, title);
    }
    let mut archive = ZipWriter::new(output);
    match format {
        RenderFormat::Docx => word::write(&mut archive, blocks)?,
        RenderFormat::Pptx => pptx::write(&mut archive, blocks, title)?,
        RenderFormat::Xlsx => xlsx::write(&mut archive, blocks)?,
        _ => unreachable!("OOXML writer accepts only Office formats"),
    }
    archive.finish().map_err(super::invalid)?;
    Ok(())
}

fn add(
    archive: &mut ZipWriter<&mut File>,
    name: &str,
    content: impl AsRef<[u8]>,
) -> Result<(), Error> {
    crate::cancellation::checkpoint()?;
    let content = content.as_ref();
    if content.len() > 64 * 1024 * 1024 {
        return Err(Error::Unsupported(
            "A generated Office part exceeds 64 MiB.",
        ));
    }
    archive
        .start_file(name, SimpleFileOptions::default())
        .map_err(super::invalid)?;
    archive.write_all(content)?;
    Ok(())
}

fn content_types(entries: impl IntoIterator<Item = (String, &'static str)>) -> String {
    let mut xml = format!(
        r#"{XML_HEADER}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/>"#
    );
    for (path, mime) in entries {
        xml.push_str(&format!(
            r#"<Override PartName="/{path}" ContentType="{mime}"/>"#
        ));
    }
    xml.push_str("</Types>");
    xml
}

fn relationships<'a>(entries: impl IntoIterator<Item = (&'a str, &'a str, &'a str)>) -> String {
    let mut xml = format!(r#"{XML_HEADER}<Relationships xmlns="{RELATIONSHIPS}">"#);
    for (id, kind, target) in entries {
        xml.push_str(&format!(
            r#"<Relationship Id="{id}" Type="{OFFICE_RELATIONSHIP}/{kind}" Target="{target}"/>"#
        ));
    }
    xml.push_str("</Relationships>");
    xml
}

fn escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            // XML 1.0 cannot carry these characters even as references.
            '\u{0000}'..='\u{0008}'
            | '\u{000b}'
            | '\u{000c}'
            | '\u{000e}'..='\u{001f}'
            | '\u{fffe}'
            | '\u{ffff}' => escaped.push('\u{fffd}'),
            _ => escaped.push(character),
        }
    }
    escaped
}
