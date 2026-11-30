use std::io::{Cursor, Read};

use super::*;

fn worksheet(content: &str) -> String {
    format!(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">{content}</worksheet>"#
    )
}

#[test]
fn default_hidden_rows_keep_distinct_visible_and_source_anchor_coordinates() {
    let sheet = worksheet(
        "<sheetFormatPr defaultRowHeight=\"15\" zeroHeight=\" 1 \"/>\
        <sheetData><row r=\"2\" ht=\"30\"/><row r=\"4\" hidden=\" true \"/><row r=\"7\"/></sheetData>",
    );
    let doc = roxmltree::Document::parse(&sheet).unwrap();
    let grid = Grid::from_worksheet(doc.root_element()).unwrap();
    let offset = 500;
    assert_eq!(grid.position(0, 0, 0, offset, true).1, 0);
    assert_eq!(grid.position(0, 2, 0, offset, true).1, 40 * EMU_PER_PIXEL);
    assert_eq!(grid.position(0, 3, 0, offset, true).1, 40 * EMU_PER_PIXEL);
    assert_eq!(
        grid.position(0, 6, 0, offset, true).1,
        40 * EMU_PER_PIXEL + offset
    );
    assert_eq!(
        grid.position(0, 6, 0, offset, false).1,
        140 * EMU_PER_PIXEL + offset
    );
}

#[test]
fn implicit_sheet_coordinates_keep_raw_and_visible_axis_offsets() {
    let sheet = worksheet(
        "<sheetFormatPr defaultRowHeight=\"15\" zeroHeight=\" 1 \"/>\
        <sheetData><row ht=\"30\"/><row r=\"4\" hidden=\"true\"/><row/><row r=\"7\"/></sheetData>",
    );
    let doc = roxmltree::Document::parse(&sheet).unwrap();
    let grid = Grid::from_worksheet(doc.root_element()).unwrap();
    let offset = 500;
    assert_eq!(grid.position(0, 0, 0, offset, true).1, offset);
    assert_eq!(grid.position(0, 2, 0, offset, true).1, 40 * EMU_PER_PIXEL);
    assert_eq!(grid.position(0, 3, 0, offset, true).1, 40 * EMU_PER_PIXEL);
    assert_eq!(
        grid.position(0, 4, 0, offset, true).1,
        40 * EMU_PER_PIXEL + offset
    );
    assert_eq!(
        grid.position(0, 6, 0, offset, true).1,
        60 * EMU_PER_PIXEL + offset
    );
    assert_eq!(
        grid.position(0, 6, 0, offset, false).1,
        140 * EMU_PER_PIXEL + offset
    );
    // A repeated or regressed explicit reference is out of order, and an omission past
    // the last source row cannot extend beyond the cap.
    for invalid in [
        "<sheetData><row r=\"4\"/><row r=\"3\"/></sheetData>",
        "<sheetData><row r=\"2\"/><row r=\"2\"/></sheetData>",
        "<sheetData><row r=\"0\"/></sheetData>",
    ] {
        let part = worksheet(invalid);
        let doc = roxmltree::Document::parse(&part).unwrap();
        assert!(
            Grid::from_worksheet(doc.root_element()).is_err(),
            "{invalid}"
        );
    }
    let capped = worksheet("<sheetData><row r=\"1048576\"/><row/></sheetData>");
    let doc = roxmltree::Document::parse(&capped).unwrap();
    assert!(Grid::from_worksheet(doc.root_element()).is_err());
}

fn drawing(content: &str) -> String {
    format!(
        r#"<xdr:wsDr xmlns:xdr="{}" xmlns:a="{}" xmlns:r="{}" xmlns:c="{}" xmlns:mc="{}" xmlns:ext="urn:unsupported">{content}</xdr:wsDr>"#,
        XDR[0], DRAWING[0], REL[0], CHART[0], MC[0],
    )
}

fn marker_xml(name: &str, column: u32, row: u32, x: i64, y: i64) -> String {
    let (x, y) = (x * EMU_PER_PIXEL, y * EMU_PER_PIXEL);
    format!("<xdr:{name}><xdr:col>{column}</xdr:col><xdr:colOff>{x}</xdr:colOff><xdr:row>{row}</xdr:row><xdr:rowOff>{y}</xdr:rowOff></xdr:{name}>")
}

fn rect(id: u32, name: &str, hidden: bool) -> String {
    format!(
        r#"<xdr:sp><xdr:nvSpPr><xdr:cNvPr id="{id}" name="{name}" hidden="{}"/></xdr:nvSpPr><xdr:spPr><a:xfrm><a:off x="333" y="999"/><a:ext cx="500" cy="500"/></a:xfrm><a:prstGeom prst="rect"/><a:solidFill><a:srgbClr val="205070"/></a:solidFill></xdr:spPr></xdr:sp>"#,
        u8::from(hidden),
    )
}

fn find_shape<'a, 'i>(doc: &'a Document<'i>, id: &str) -> Xml<'a, 'i> {
    doc.descendants()
        .find(|node| node.attribute("data-shape-id") == Some(id))
        .unwrap_or_else(|| panic!("Missing drawing object {id}"))
}

fn position(node: Xml<'_, '_>) -> (f64, f64) {
    let matrix = node.attribute("transform").unwrap();
    let values = matrix.trim_start_matches("matrix(").trim_end_matches(')');
    let mut values = values
        .split([' ', ','])
        .filter(|value| !value.is_empty())
        .skip(4);
    (
        values.next().unwrap().parse().unwrap(),
        values.next().unwrap().parse().unwrap(),
    )
}

#[test]
fn maps_all_anchor_types_and_edit_modes_to_the_visible_grid() {
    let sheet = worksheet(
        r#"<sheetFormatPr defaultColWidth="8.43" defaultRowHeight="15"/>
        <cols><col min="1" max="1" width="10"/><col min="2" max="2" width="20" hidden="1"/></cols>
        <sheetData><row r="1" ht="30"/><row r="2" ht="90" hidden="true"/></sheetData>"#,
    );
    let from = marker_xml("from", 0, 0, 1, 2);
    let from_hidden = marker_xml("from", 1, 1, 1, 2);
    let from_visible = marker_xml("from", 2, 2, 5, 6);
    let to = marker_xml("to", 2, 2, 3, 4);
    let drawing = drawing(&format!(
        r#"
        <xdr:twoCellAnchor>{from}{to}{}</xdr:twoCellAnchor>
        <xdr:oneCellAnchor>{from_visible}<xdr:ext cx="190500" cy="285750"/>{}</xdr:oneCellAnchor>
        <xdr:absoluteAnchor><xdr:pos x="47625" y="57150"/><xdr:ext cx="19050" cy="28575"/>{}</xdr:absoluteAnchor>
        <xdr:twoCellAnchor editAs="oneCell">{from_hidden}{to}{}</xdr:twoCellAnchor>
        <xdr:twoCellAnchor editAs="absolute">{from_visible}{to_absolute}{}</xdr:twoCellAnchor>
        <xdr:oneCellAnchor>{from_visible}<xdr:ext cx="100" cy="100"/>{}</xdr:oneCellAnchor>"#,
        rect(1, "resized", false),
        rect(2, "one cell", false),
        rect(3, "absolute", false),
        rect(4, "keep size", false),
        rect(5, "fixed", false),
        rect(6, "hidden", true),
        to_absolute = marker_xml("to", 3, 3, 0, 0),
    ));
    let layer = render_sheet_drawing(&sheet, &drawing, None, |_| Ok(None)).unwrap();
    assert!(layer.warnings.is_empty(), "{:?}", layer.warnings);
    assert_eq!((layer.width_px, layer.height_px), (288, 184));
    let doc = Document::parse(&layer.svg).unwrap();
    assert_eq!(position(find_shape(&doc, "1")), (1.0, 2.0));
    assert_eq!(position(find_shape(&doc, "2")), (80.0, 46.0));
    assert_eq!(position(find_shape(&doc, "3")), (5.0, 6.0));
    assert_eq!(position(find_shape(&doc, "4")), (75.0, 40.0));
    assert_eq!(position(find_shape(&doc, "5")), (225.0, 166.0));
    assert!(!layer.svg.contains("hidden</title>"));
    assert_eq!(
        doc.root_element()
            .first_element_child()
            .unwrap()
            .attribute("fill"),
        Some("none")
    );
}

#[test]
fn keeps_compatibility_branches_inert_and_reports_omitted_objects() {
    let visible = rect(2, "&lt;script&gt; &amp; selected", false);
    let unused = rect(3, "unused choice", false);
    let drawing = drawing(&format!(
        r#"<xdr:absoluteAnchor><xdr:pos x="0" y="0"/><xdr:ext cx="95250" cy="95250"/>
        <mc:AlternateContent><mc:Choice Requires="ext">{unused}</mc:Choice><mc:Fallback>{visible}</mc:Fallback></mc:AlternateContent>
        </xdr:absoluteAnchor>
        <xdr:absoluteAnchor><xdr:pos x="0" y="0"/><xdr:ext cx="95250" cy="95250"/><xdr:unknown/></xdr:absoluteAnchor>
        <xdr:oneCellAnchor>{}<xdr:ext cx="95250" cy="95250"/>{}</xdr:oneCellAnchor>"#,
        marker_xml("from", MAX_COLUMNS - 1, MAX_ROWS - 1, 0, 0),
        rect(4, "out of bounds", false),
    ));
    let layer = render_sheet_drawing(&worksheet("<sheetData/>"), &drawing, None, |_| {
        panic!("Invalid and unsupported content must not request package assets")
    })
    .unwrap();
    assert_eq!((layer.width_px, layer.height_px), (14, 14));
    assert_eq!(layer.warnings.len(), 1);
    assert!(layer.warnings[0].ends_with("(2)."));
    assert!(layer.svg.contains("&lt;script&gt; &amp; selected"));
    assert!(!layer.svg.contains("<script>"));
    assert!(!layer.svg.contains("unused choice"));
    assert!(!layer.svg.contains("out of bounds"));
}

#[test]
fn resolves_only_saved_chart_and_image_parts_for_renderable_anchors() {
    let sheet = worksheet("<sheetData/>");
    let chart = format!(
        r#"<c:chartSpace xmlns:c="{}"><c:chart><c:plotArea><c:barChart><c:barDir val="col"/><c:grouping val="clustered"/>
        <c:ser><c:cat><c:strLit><c:pt idx="0"><c:v>2027</c:v></c:pt></c:strLit></c:cat>
        <c:val><c:numRef><c:f>[ExternalWorkbook]Data!A1</c:f><c:numCache><c:pt idx="0"><c:v>17</c:v></c:pt></c:numCache></c:numRef></c:val></c:ser>
        </c:barChart></c:plotArea></c:chart></c:chartSpace>"#,
        CHART[0],
    );
    let drawing = drawing(
        r#"<xdr:absoluteAnchor><xdr:pos x="0" y="0"/><xdr:ext cx="3810000" cy="1905000"/>
        <xdr:graphicFrame><xdr:nvGraphicFramePr><xdr:cNvPr id="10" name="cached chart"/></xdr:nvGraphicFramePr>
        <xdr:xfrm><a:off x="1" y="1"/><a:ext cx="1" cy="1"/></xdr:xfrm>
        <a:graphic><a:graphicData><c:chart r:id="rChart"/></a:graphicData></a:graphic></xdr:graphicFrame></xdr:absoluteAnchor>
        <xdr:absoluteAnchor><xdr:pos x="190500" y="1905000"/><xdr:ext cx="381000" cy="381000"/>
        <xdr:pic><xdr:nvPicPr><xdr:cNvPr id="11" name="cached image"/></xdr:nvPicPr>
        <xdr:blipFill><a:blip r:embed="rImage"/><a:stretch><a:fillRect/></a:stretch></xdr:blipFill>
        <xdr:spPr><a:prstGeom prst="rect"/></xdr:spPr></xdr:pic></xdr:absoluteAnchor>
        <xdr:absoluteAnchor><xdr:pos x="571500" y="1905000"/><xdr:ext cx="381000" cy="381000"/>
        <xdr:pic><xdr:nvPicPr><xdr:cNvPr id="12" name="linked image"/></xdr:nvPicPr>
        <xdr:blipFill><a:blip r:link="rLinked"/><a:stretch><a:fillRect/></a:stretch></xdr:blipFill>
        <xdr:spPr><a:prstGeom prst="rect"/></xdr:spPr></xdr:pic></xdr:absoluteAnchor>"#,
    );
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        2,
        2,
        image::Rgba([5, 10, 15, 255]),
    ))
    .write_to(&mut png, image::ImageFormat::Png)
    .unwrap();
    let mut requests = Vec::new();
    let layer = render_sheet_drawing(&sheet, &drawing, None, |request| match request {
        AssetRequest::Chart("rChart") => {
            requests.push("chart");
            Ok(Some(Asset::Chart(chart.clone())))
        }
        AssetRequest::Picture {
            relationship: "rImage",
            owner: None,
        } => {
            requests.push("image");
            Ok(Some(Asset::Picture(png.get_ref().clone())))
        }
        _ => panic!("Unexpected asset relationship"),
    })
    .unwrap();
    assert_eq!(requests, ["chart", "image"]);
    assert_eq!(layer.warnings.len(), 1);
    assert!(layer.svg.contains(r#"data-point="0" data-value="17""#));
    assert!(!layer.svg.contains("ExternalWorkbook"));
    let svg = Document::parse(&layer.svg).unwrap();
    let image = find_shape(&svg, "11")
        .children()
        .find(|node| node.has_tag_name("image"))
        .unwrap();
    assert!(image
        .attribute("href")
        .unwrap()
        .starts_with("data:image/png;base64,"));
    assert_eq!(position(find_shape(&svg, "11")), (20.0, 200.0));
    assert!(find_shape(&svg, "12")
        .descendants()
        .all(|node| !node.has_tag_name("image")));
}

#[test]
fn uses_the_saved_orientation_when_the_cell_box_is_already_rotated() {
    let sheet = worksheet("<sheetData/>");
    let from = marker_xml("from", 0, 0, 30, 10);
    let drawing = drawing(&format!(
        r#"<xdr:oneCellAnchor>{from}<xdr:ext cx="95250" cy="190500"/>
        <xdr:sp><xdr:nvSpPr><xdr:cNvPr id="9" name="rotated"/></xdr:nvSpPr>
        <xdr:spPr><a:xfrm rot="5400000"><a:off x="0" y="0"/><a:ext cx="190500" cy="95250"/></a:xfrm>
        <a:prstGeom prst="rect"/><a:solidFill><a:srgbClr val="205070"/></a:solidFill></xdr:spPr></xdr:sp>
        </xdr:oneCellAnchor>"#,
    ));
    let layer = render_sheet_drawing(&sheet, &drawing, None, |_| Ok(None)).unwrap();
    let svg = Document::parse(&layer.svg).unwrap();
    assert_eq!(position(find_shape(&svg, "9")), (40.0, 10.0));
    assert_eq!((layer.width_px, layer.height_px), (44, 34));
}

#[test]
fn renders_shapes_and_text_from_the_schedule_workbook() {
    let package = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/DocRedock.Tests/Fixtures/Xlsx/schedule-arrows.xlsx"
    ));
    let mut archive = zip::ZipArchive::new(Cursor::new(package)).unwrap();
    let mut read = |path: &str| {
        let mut xml = String::new();
        archive
            .by_name(path)
            .unwrap()
            .read_to_string(&mut xml)
            .unwrap();
        xml
    };
    let sheet = read("xl/worksheets/sheet1.xml");
    let drawing = read("xl/drawings/drawing1.xml");
    let layer = render_sheet_drawing(&sheet, &drawing, None, |_| Ok(None)).unwrap();
    let svg = Document::parse(&layer.svg).unwrap();
    assert_eq!(position(find_shape(&svg, "2")), (246.8, 56.8));
    assert!(svg.descendants().any(|node| node.has_tag_name("path")));
    assert!(svg.descendants().any(|node| node.has_tag_name("text")));
    assert!(layer.svg.contains("要件定義"));
    assert!(layer.svg.contains("#17365D"));
    assert!(layer.svg.contains("marker-end="));
}
