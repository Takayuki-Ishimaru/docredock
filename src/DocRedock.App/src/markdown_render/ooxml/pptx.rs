use super::{
    add, content_types, escape, image_ids, media, media_name, relationships, OFFICE_RELATIONSHIP,
    PNG, XML_HEADER,
};
use crate::{
    markdown_render::{
        assets::Picture,
        blocks::{pictures, plain, rendered_lines, Block, LineKind},
        validate_title_len,
    },
    Error,
};
use std::{fmt::Write as _, fs::File};
use zip::ZipWriter;

const PRESENTATION: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const DRAWING: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const BODY_LINES: usize = 14;
const MAX_SLIDES: usize = 1000;
const SLIDE_WIDTH: u32 = 12_192_000;
const SLIDE_HEIGHT: u32 = 6_858_000;
const GROUP: &str = concat!(
    r#"<p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr>"#,
    r#"<p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>"#,
);

pub(super) fn write(
    archive: &mut ZipWriter<&mut File>,
    blocks: &[Block],
    title: Option<&str>,
) -> Result<(), Error> {
    let dimensions = (SLIDE_WIDTH, SLIDE_HEIGHT);
    let slides = prepare(blocks, title, dimensions)?;
    let count = slides.len();
    let mut types = vec![
        (
            "ppt/presentation.xml".into(),
            "application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml",
        ),
        (
            "ppt/slideLayouts/slideLayout1.xml".into(),
            "application/vnd.openxmlformats-officedocument.presentationml.slideLayout+xml",
        ),
        (
            "ppt/slideMasters/slideMaster1.xml".into(),
            "application/vnd.openxmlformats-officedocument.presentationml.slideMaster+xml",
        ),
        (
            "ppt/theme/theme1.xml".into(),
            "application/vnd.openxmlformats-officedocument.theme+xml",
        ),
    ];
    let media = media(blocks);
    for (&id, raster) in &media {
        let part = format!("ppt/media/{}", media_name(id));
        add(archive, &part, &raster.png)?;
        types.push((part, PNG));
    }
    let image_ids = image_ids(&media);
    for index in 1..=count {
        types.push((
            format!("ppt/slides/slide{index}.xml"),
            "application/vnd.openxmlformats-officedocument.presentationml.slide+xml",
        ));
    }
    add(archive, "[Content_Types].xml", content_types(types))?;
    add(
        archive,
        "_rels/.rels",
        relationships([("rId1", "officeDocument", "ppt/presentation.xml")]),
    )?;
    let mut rels = vec![(
        "rIdMaster".to_owned(),
        "slideMaster",
        "slideMasters/slideMaster1.xml".to_owned(),
    )];
    let mut slide_ids = String::new();
    for index in 1..=count {
        let id = index + 255;
        let _ = write!(slide_ids, r#"<p:sldId id="{id}" r:id="rId{index}"/>"#);
        rels.push((
            format!("rId{index}"),
            "slide",
            format!("slides/slide{index}.xml"),
        ));
    }
    add(
        archive,
        "ppt/_rels/presentation.xml.rels",
        relationships(
            rels.iter()
                .map(|(id, kind, target)| (id.as_str(), *kind, target.as_str())),
        ),
    )?;
    let mut presentation = root("presentation");
    presentation.push_str(r#"<p:sldMasterIdLst><p:sldMasterId id="2147483648" r:id="rIdMaster"/></p:sldMasterIdLst><p:sldIdLst>"#);
    presentation.push_str(&slide_ids);
    presentation.push_str(r#"</p:sldIdLst><p:sldSz cx="12192000" cy="6858000"/><p:notesSz cx="6858000" cy="9144000"/></p:presentation>"#);
    add(archive, "ppt/presentation.xml", presentation)?;
    add(archive, "ppt/slideMasters/slideMaster1.xml", master())?;
    add(archive, "ppt/slideLayouts/slideLayout1.xml", layout())?;
    add(archive, "ppt/theme/theme1.xml", theme())?;
    add(
        archive,
        "ppt/slideLayouts/_rels/slideLayout1.xml.rels",
        relationships([("rId1", "slideMaster", "../slideMasters/slideMaster1.xml")]),
    )?;
    add(
        archive,
        "ppt/slideMasters/_rels/slideMaster1.xml.rels",
        relationships([
            ("rId1", "theme", "../theme/theme1.xml"),
            ("rId2", "slideLayout", "../slideLayouts/slideLayout1.xml"),
        ]),
    )?;
    for (offset, slide) in slides.iter().enumerate() {
        let index = offset + 1;
        let mut rels = vec![("rId1", "slideLayout", "../slideLayouts/slideLayout1.xml")];
        let target;
        let image_id = slide.picture().map(|picture| picture.raster.id);
        let embed = image_id.map(|id| image_ids[&id].as_str());
        if let Some((id, embed)) = image_id.zip(embed) {
            target = format!("../media/{}", media_name(id));
            rels.push((embed, "image", &target));
        }
        add(
            archive,
            &format!("ppt/slides/slide{index}.xml"),
            slide.xml(dimensions, embed),
        )?;
        add(
            archive,
            &format!("ppt/slides/_rels/slide{index}.xml.rels"),
            relationships(rels),
        )?;
    }
    Ok(())
}

pub(super) fn prepare(
    blocks: &[Block],
    title: Option<&str>,
    dimensions: (u32, u32),
) -> Result<Vec<Slide>, Error> {
    let columns = (u64::from(dimensions.0) * 86 / u64::from(SLIDE_WIDTH)).clamp(16, 180) as usize;
    let first = blocks.iter().position(|block| {
        matches!(block, Block::Line(LineKind::Heading(_), _)) && pictures(block).next().is_none()
    });
    let heading = first.and_then(|index| match &blocks[index] {
        Block::Line(_, runs) => Some(runs),
        _ => None,
    });
    let title = match heading {
        Some(runs) => {
            validate_title_len(runs.iter().map(|run| run.text.len()).sum())?;
            plain(runs)
        }
        None => title.unwrap_or("DocRedock Document").to_owned(),
    };
    let mut lines = Vec::new();
    let mut contents = Vec::new();
    for (index, block) in blocks.iter().enumerate() {
        crate::cancellation::checkpoint()?;
        if Some(index) == first {
            continue;
        }
        if !matches!(block, Block::Picture(_)) {
            let bold = matches!(block, Block::Line(LineKind::Heading(_), _));
            for line in rendered_lines(block) {
                for piece in wrap(&line, columns) {
                    lines.push((piece, bold));
                    if lines.len() == BODY_LINES {
                        contents.push(SlideContent::Text(std::mem::take(&mut lines)));
                        check_slide_count(contents.len())?;
                    }
                }
            }
        }
        for picture in pictures(block) {
            if !lines.is_empty() {
                contents.push(SlideContent::Text(std::mem::take(&mut lines)));
            }
            contents.push(SlideContent::Picture(picture.clone()));
            check_slide_count(contents.len())?;
        }
    }
    if contents.is_empty() || !lines.is_empty() {
        contents.push(SlideContent::Text(lines));
    }
    let count = contents.len();
    check_slide_count(count)?;
    Ok(contents
        .into_iter()
        .enumerate()
        .map(|(offset, content)| Slide {
            title: if offset == 0 {
                title.clone()
            } else {
                format!("{title} ({}/{count})", offset + 1)
            },
            content,
        })
        .collect())
}

fn check_slide_count(count: usize) -> Result<(), Error> {
    if count > MAX_SLIDES {
        return Err(Error::Unsupported(
            "The Markdown content exceeds the PowerPoint slide limit.",
        ));
    }
    Ok(())
}

enum SlideContent {
    Text(Vec<(String, bool)>),
    Picture(Picture),
}

pub(super) struct Slide {
    title: String,
    content: SlideContent,
}

impl Slide {
    pub fn picture(&self) -> Option<&Picture> {
        match &self.content {
            SlideContent::Text(_) => None,
            SlideContent::Picture(picture) => Some(picture),
        }
    }

    pub fn xml(&self, dimensions: (u32, u32), embed: Option<&str>) -> String {
        slide(&self.title, &self.content, dimensions, embed)
    }
}

fn root(name: &str) -> String {
    format!(
        r#"{XML_HEADER}<p:{name} xmlns:p="{PRESENTATION}" xmlns:a="{DRAWING}" xmlns:r="{OFFICE_RELATIONSHIP}">"#
    )
}

fn master() -> String {
    let mut xml = root("sldMaster");
    xml.push_str("<p:cSld><p:spTree>");
    xml.push_str(GROUP);
    xml.push_str(concat!(
        r#"</p:spTree></p:cSld><p:clrMap bg1="lt1" tx1="dk1" bg2="lt2" tx2="dk2" "#,
        r#"accent1="accent1" accent2="accent2" accent3="accent3" accent4="accent4" accent5="accent5" accent6="accent6" hlink="hlink" folHlink="folHlink"/>"#,
        r#"<p:sldLayoutIdLst><p:sldLayoutId id="2147483649" r:id="rId2"/></p:sldLayoutIdLst>"#,
        "<p:txStyles><p:titleStyle/><p:bodyStyle/><p:otherStyle/></p:txStyles></p:sldMaster>",
    ));
    xml
}

fn layout() -> String {
    let mut xml = root("sldLayout");
    xml.push_str("<p:cSld><p:spTree>");
    xml.push_str(GROUP);
    xml.push_str(
        "</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sldLayout>",
    );
    xml
}

fn theme() -> String {
    let mut xml = format!(
        r#"{XML_HEADER}<a:theme xmlns:a="{DRAWING}" name="DocRedock"><a:themeElements><a:clrScheme name="DocRedock">"#
    );
    for (name, color) in [
        ("dk1", "172033"),
        ("lt1", "FFFFFF"),
        ("dk2", "304469"),
        ("lt2", "EEF2F7"),
        ("accent1", "3157D5"),
        ("accent2", "0F766E"),
        ("accent3", "7C3AED"),
        ("accent4", "D97706"),
        ("accent5", "DB2777"),
        ("accent6", "4D7C0F"),
        ("hlink", "0563C1"),
        ("folHlink", "954F72"),
    ] {
        let _ = write!(xml, r#"<a:{name}><a:srgbClr val="{color}"/></a:{name}>"#);
    }
    xml.push_str(r#"</a:clrScheme><a:fontScheme name="DocRedock">"#);
    for name in ["majorFont", "minorFont"] {
        let _ = write!(
            xml,
            r#"<a:{name}><a:latin typeface="Arial"/><a:ea typeface=""/><a:cs typeface=""/></a:{name}>"#
        );
    }
    let fill = r#"<a:solidFill><a:schemeClr val="phClr"/></a:solidFill>"#;
    xml.push_str(r#"</a:fontScheme><a:fmtScheme name="DocRedock"><a:fillStyleLst>"#);
    xml.push_str(&fill.repeat(3));
    xml.push_str("</a:fillStyleLst><a:lnStyleLst>");
    for width in [6350, 12700, 19050] {
        let _ = write!(xml, r#"<a:ln w="{width}">{fill}</a:ln>"#);
    }
    xml.push_str("</a:lnStyleLst><a:effectStyleLst>");
    xml.push_str(&"<a:effectStyle><a:effectLst/></a:effectStyle>".repeat(3));
    xml.push_str("</a:effectStyleLst><a:bgFillStyleLst>");
    xml.push_str(&fill.repeat(3));
    xml.push_str("</a:bgFillStyleLst></a:fmtScheme></a:themeElements></a:theme>");
    xml
}

fn slide(
    title: &str,
    content: &SlideContent,
    (width, height): (u32, u32),
    embed: Option<&str>,
) -> String {
    let horizontal =
        |value: u32| (u64::from(value) * u64::from(width) / u64::from(SLIDE_WIDTH)) as u32;
    let vertical =
        |value: u32| (u64::from(value) * u64::from(height) / u64::from(SLIDE_HEIGHT)) as u32;
    let mut xml = root("sld");
    xml.push_str("<p:cSld><p:spTree>");
    xml.push_str(GROUP);
    shape(
        &mut xml,
        (
            "2",
            "Title",
            horizontal(650_000),
            vertical(400_000),
            horizontal(10_892_000),
            vertical(1_050_000),
            (vertical(3000)).clamp(100, 40000),
        ),
        [(title, true)],
    );
    let body_width = horizontal(10_892_000);
    let body_height = vertical(4_850_000);
    let (left, top) = (horizontal(650_000), vertical(1_550_000));
    match content {
        SlideContent::Text(lines) => shape(
            &mut xml,
            (
                "3",
                "Body",
                left,
                top,
                body_width,
                body_height,
                vertical(1700).clamp(100, 40000),
            ),
            lines.iter().map(|(line, bold)| (line.as_str(), *bold)),
        ),
        SlideContent::Picture(picture) => {
            let (cx, cy) = picture.raster.fit(body_width, body_height, 9525);
            let x = left + (body_width - cx) / 2;
            let y = top + (body_height - cy) / 2;
            let embed = embed.expect("picture slide has a relationship");
            let alt = escape(&picture.alt);
            let _ = write!(
                xml,
                concat!(
                    r#"<p:pic><p:nvPicPr><p:cNvPr id="3" name="Picture" descr="{alt}"/><p:cNvPicPr/><p:nvPr/></p:nvPicPr>"#,
                    r#"<p:blipFill><a:blip r:embed="{embed}"/><a:stretch><a:fillRect/></a:stretch></p:blipFill>"#,
                    r#"<p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm>"#,
                    r#"<a:prstGeom prst="rect"><a:avLst/></a:prstGeom></p:spPr></p:pic>"#,
                ),
                alt = alt,
                embed = embed,
                x = x,
                y = y,
                cx = cx,
                cy = cy
            );
        }
    }
    xml.push_str("</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>");
    xml
}

fn shape<'a>(
    output: &mut String,
    (id, label, x, y, width, height, font): (&str, &str, u32, u32, u32, u32, u32),
    lines: impl IntoIterator<Item = (&'a str, bool)>,
) {
    let _ = write!(
        output,
        concat!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="{label}"/><p:cNvSpPr txBox="1"/><p:nvPr/></p:nvSpPr>"#,
            r#"<p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{width}" cy="{height}"/></a:xfrm>"#,
            r#"<a:prstGeom prst="rect"><a:avLst/></a:prstGeom><a:noFill/><a:ln><a:noFill/></a:ln></p:spPr>"#,
            r#"<p:txBody><a:bodyPr wrap="square"/><a:lstStyle/>"#,
        ),
        id = id,
        label = label,
        x = x,
        y = y,
        width = width,
        height = height,
    );
    let mut any = false;
    for (line, bold) in lines {
        any = true;
        let _ = write!(
            output,
            r#"<a:p><a:r><a:rPr sz="{font}" b="{}"/><a:t>{}</a:t></a:r></a:p>"#,
            u8::from(bold),
            escape(line),
        );
    }
    if !any {
        output.push_str("<a:p/>");
    }
    output.push_str("</p:txBody></p:sp>");
}

fn wrap(line: &str, column_limit: usize) -> Vec<String> {
    let mut output = Vec::new();
    let mut column = 0;
    let mut start = 0;
    for (index, character) in line.char_indices() {
        let step = if character.is_ascii() { 1 } else { 2 };
        if column + step > column_limit {
            output.push(line[start..index].to_owned());
            start = index;
            column = 0;
        }
        column += step;
    }
    output.push(line[start..].to_owned());
    output
}
