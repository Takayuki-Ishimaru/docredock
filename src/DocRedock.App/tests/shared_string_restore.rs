use docredock_rust::{
    html::{export_html, Layout},
    read_document, restore,
    roundtrip_export::{export_roundtrip_to, Profile, SidecarForm},
};
use std::{
    fs,
    io::{Read, Write},
    path::Path,
};

const SHEET: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const RELS: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
const TYPES: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

fn member(path: &Path, name: &str) -> String {
    let mut archive = zip::ZipArchive::new(fs::File::open(path).unwrap()).unwrap();
    let mut output = String::new();
    archive
        .by_name(name)
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    output
}

#[test]
fn editing_one_shared_string_cell_keeps_the_table_and_other_cells_unchanged() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("shared.xlsx");
    let table = format!(
        r#"<sst xmlns="{SHEET}" count="3" uniqueCount="2"><si><t>共有文字</t></si><si><r><rPr><b/></rPr><t>Rich text</t></r></si></sst>"#
    );
    let original_sheet = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>0</v></c></row><row r="2"><c r="A2" t="s"><v>1</v></c><c r="B2"><v>42</v></c></row></sheetData></worksheet>"#
    );
    workbook(&source, &original_sheet, &table);

    let projection = scratch.path().join("projection.md");
    let before = export(&source, &projection);
    assert!(before.contains("| 共有文字 | 共有文字 |"));
    fs::write(
        &projection,
        before.replacen("共有文字", "新しい単独文字", 1),
    )
    .unwrap();
    let restored = restore::restore_edited(&projection, None, false).unwrap();
    assert_eq!(restored.fidelity, "F1");
    assert_eq!(member(&restored.output_path, "xl/sharedStrings.xml"), table);
    assert_eq!(
        member(&restored.output_path, "independent.bin"),
        "Keep this package part"
    );
    let new_sheet = member(&restored.output_path, "xl/worksheets/sheet1.xml");
    let expected = original_sheet.replacen(
        r#"<c r="A1" t="s"><v>0</v></c>"#,
        &format!(r#"<c r="A1" t="inlineStr"><is xmlns="{SHEET}"><t xml:space="preserve">新しい単独文字</t></is></c>"#),
        1,
    );
    assert_eq!(new_sheet, expected);
    let edited = read_document(&restored.output_path, false).unwrap();
    let values = format!("{:?}", edited.sections);
    assert!(values.contains("新しい単独文字") && values.contains("共有文字"));

    fs::write(
        &projection,
        before.replace("Rich text", "New single styled run"),
    )
    .unwrap();
    let output = scratch.path().join("single-styled.xlsx");
    restore::restore_edited(&projection, Some(&output), false).unwrap();
    assert!(member(&output, "xl/worksheets/sheet1.xml")
        .contains("<r><rPr><b/></rPr><t>New single styled run</t></r>"));
}

fn workbook(source: &Path, sheet: &str, table: &str) {
    workbook_with_sheets(source, &[("Data", sheet)], table, false);
}

#[test]
fn blank_custom_sections_hide_values_in_markdown_and_roundtrip_projections() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("concealed.xlsx");
    let sheet = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData><row r="1">
        <c r="A1" s="1" t="s"><v>0</v></c>
        <c r="B1" s="1"><v>31879653</v></c>
        <c r="C1" s="2"><f>42-42</f><v>0</v></c>
        <c r="D1" s="3"><v>-29</v></c>
        <c r="E1" s="2" t="s"><v>1</v></c>
        </row></sheetData></worksheet>"#
    );
    let table = format!(
        r#"<sst xmlns="{SHEET}"><si><r><rPr><b/></rPr><t>Concealed rich run</t></r></si><si><t>Visible text</t></si></sst>"#
    );
    let styles = format!(
        r#"<styleSheet xmlns="{SHEET}">
        <numFmts><numFmt numFmtId="164" formatCode=";;;"/><numFmt numFmtId="165" formatCode="0.0%;[Red](0.00%);;@"/>
        <numFmt numFmtId="166" formatCode="0.00"/></numFmts>
        <cellXfs><xf numFmtId="0"/><xf numFmtId="164"/><xf numFmtId="165"/><xf numFmtId="166"/></cellXfs>
        </styleSheet>"#
    );
    workbook_with_metadata(
        &source,
        &[("Data", &sheet)],
        &table,
        false,
        "",
        &[("xl/styles.xml", &styles)],
    );
    let document = read_document(&source, false).unwrap();
    assert!(matches!(document.sections[0].blocks.as_slice(),
        [docredock_rust::Block::Table(rows)] if rows == &[vec!["", "", "", "-29", "Visible text"]]));

    let projection = scratch.path().join("projection.md");
    let exported = export_roundtrip_to(
        &source,
        &projection,
        false,
        false,
        Profile::RoundTrip,
        SidecarForm::Directory,
    )
    .unwrap();
    assert!(!exported.editable);
    assert!(exported
        .warnings
        .iter()
        .any(|warning| warning.contains("blank number format sections")));
    let markdown = fs::read_to_string(projection).unwrap();
    let graph = fs::read_to_string(exported.sidecar_path.join("graph/index.json")).unwrap();
    for text in [markdown, graph] {
        assert!(!text.contains("Concealed rich run"));
        assert!(!text.contains("31879653"));
        assert!(text.contains("Visible text"));
        assert!(text.contains("-29"));
    }
}

#[test]
fn blank_custom_sections_do_not_admit_unresolved_mixed_formats() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("mixed.xlsx");
    let sheet = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData><row r="1">
        <c r="A1" s="1"><v>98731</v></c>
        <c r="B1" s="2" t="inlineStr"><is><t>Replacement would conceal this</t></is></c>
        </row></sheetData></worksheet>"#
    );
    let table = format!(r#"<sst xmlns="{SHEET}"/>"#);
    for (code, differential) in [
        (
            r#"<numFmt numFmtId="165" formatCode="0;0;0;&quot;redacted&quot;@"/>"#,
            "",
        ),
        ("", ""),
        (
            r#"<numFmt numFmtId="165" formatCode="0"/>"#,
            r#"<dxfs><dxf><numFmt numFmtId="166" formatCode="0;0;0;&quot;redacted&quot;"/></dxf></dxfs>"#,
        ),
    ] {
        let styles = format!(
            r#"<styleSheet xmlns="{SHEET}">
            <numFmts><numFmt numFmtId="164" formatCode=";;;"/>{code}</numFmts>
            <cellXfs><xf numFmtId="0"/><xf numFmtId="164"/><xf numFmtId="165"/></cellXfs>
            {differential}</styleSheet>"#
        );
        workbook_with_metadata(
            &source,
            &[("Data", &sheet)],
            &table,
            false,
            "",
            &[("xl/styles.xml", &styles)],
        );
        let error = read_document(&source, false).unwrap_err();
        assert!(
            error.to_string().contains("can hide cell values"),
            "{error}"
        );
        let projection = scratch.path().join("projection.md");
        assert!(export_roundtrip_to(
            &source,
            &projection,
            false,
            false,
            Profile::RoundTrip,
            SidecarForm::Directory,
        )
        .is_err());
        assert!(!projection.exists());
        assert!(!projection.with_extension("drmd").exists());
    }
}

#[test]
fn colored_fixed_excel_text_display_stays_read_only_without_original_strings() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("fixed.xlsx");
    let sheet = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData><row r="1">
        <c r="A1" s="1" t="s"><v>0</v></c>
        <c r="B1" s="1" t="inlineStr"><is><t>Inline original</t></is></c>
        <c r="C1" s="1" t="str"><f>FORMULA</f><v>Cached original</v></c>
        <c r="D1" s="1" t="str"><f>NO_CACHE</f></c>
        <c r="E1" s="1"><v>-17</v></c>
        <c r="F1" t="s"><v>1</v></c>
        </row></sheetData></worksheet>"#
    );
    let strings = format!(
        r#"<sst xmlns="{SHEET}"><si><r><rPr><b/></rPr><t>Shared original</t></r></si>
        <si><t>Unformatted cell</t></si></sst>"#
    );
    let label = format!("Public; {}", "公開".repeat(45));
    let styles = format!(
        r#"<styleSheet xmlns="{SHEET}"><numFmts>
        <numFmt numFmtId="164" formatCode="0;-0;0;[Red]&quot;{label}&quot;"/>
        </numFmts><cellStyleXfs><xf numFmtId="0"/><xf numFmtId="164"/></cellStyleXfs>
        <cellXfs><xf numFmtId="0" xfId="0"/><xf xfId="1" applyNumberFormat="false"/></cellXfs></styleSheet>"#
    );
    workbook_with_metadata(
        &source,
        &[("Data", &sheet)],
        &strings,
        false,
        "",
        &[("xl/styles.xml", &styles)],
    );
    let cells = [
        label.as_str(),
        label.as_str(),
        label.as_str(),
        "",
        "-17",
        "Unformatted cell",
    ];
    let document = read_document(&source, false).unwrap();
    assert!(matches!(document.sections[0].blocks.as_slice(),
        [docredock_rust::Block::Table(rows)] if rows == &[cells.to_vec()]));
    let projection = scratch.path().join("projection.md");
    let exported = export_roundtrip_to(
        &source,
        &projection,
        false,
        false,
        Profile::RoundTrip,
        SidecarForm::Directory,
    )
    .unwrap();
    assert!(!exported.editable);
    let html = export_html(&source, scratch.path(), false, false, Layout::Source).unwrap();
    for text in [
        fs::read_to_string(&projection).unwrap(),
        fs::read_to_string(exported.sidecar_path.join("graph/index.json")).unwrap(),
        fs::read_to_string(html.output_path).unwrap(),
    ] {
        for original in [
            "Shared original",
            "Inline original",
            "Cached original",
            "FORMULA",
            "NO_CACHE",
        ] {
            assert!(!text.contains(original), "{text}");
        }
        assert!(
            text.contains(&label) && text.contains("Unformatted cell"),
            "{text}"
        );
    }
    let restored = scratch.path().join("restored.xlsx");
    restore::restore_original(&projection, Some(&restored), false).unwrap();
    assert_eq!(fs::read(restored).unwrap(), fs::read(&source).unwrap());
    let baseline = fs::read_to_string(&projection).unwrap();
    fs::write(&projection, baseline.replacen(&label, "Replacement", 1)).unwrap();
    let rejected = scratch.path().join("rejected.xlsx");
    assert!(restore::restore_edited(&projection, Some(&rejected), false).is_err());
    assert!(!rejected.exists());
    for unresolved in [
        format!("0;-0;0;&quot;{}&quot;", "公開".repeat(151)),
        format!("[DBNum1]0;-0;0;&quot;{label}&quot;"),
        format!("0;-0;0;[Color+1]&quot;{label}&quot;"),
        format!("0;-0;0;[Color01]&quot;{label}&quot;"),
    ] {
        let styles = format!(
            r#"<styleSheet xmlns="{SHEET}"><numFmts>
            <numFmt numFmtId="164" formatCode="{unresolved}"/>
            </numFmts><cellXfs><xf numFmtId="0"/><xf numFmtId="164"/></cellXfs></styleSheet>"#
        );
        workbook_with_metadata(
            &source,
            &[("Data", &sheet)],
            &strings,
            false,
            "",
            &[("xl/styles.xml", &styles)],
        );
        assert!(read_document(&source, false)
            .unwrap_err()
            .to_string()
            .contains("can hide cell values"));
    }
}

fn workbook_with_sheets(source: &Path, sheets: &[(&str, &str)], table: &str, calc_chain: bool) {
    workbook_with_metadata(source, sheets, table, calc_chain, "", &[]);
}

fn workbook_with_metadata(
    source: &Path,
    sheets: &[(&str, &str)],
    table: &str,
    calc_chain: bool,
    workbook_extra: &str,
    extra_parts: &[(&str, &str)],
) {
    workbook_with_hidden_sheets(
        source,
        sheets,
        &[],
        table,
        calc_chain,
        workbook_extra,
        extra_parts,
    );
}

fn workbook_with_hidden_sheets(
    source: &Path,
    sheets: &[(&str, &str)],
    hidden: &[&str],
    table: &str,
    calc_chain: bool,
    workbook_extra: &str,
    extra_parts: &[(&str, &str)],
) {
    let mut archive = zip::ZipWriter::new(fs::File::create(source).unwrap());
    let sheet_list: String = sheets
        .iter()
        .enumerate()
        .map(|(index, (name, _))| {
            let id = index + 1;
            let state = if hidden.contains(name) {
                r#" state="hidden""#
            } else {
                ""
            };
            format!(r#"<sheet name="{name}" sheetId="{id}" r:id="sheet{id}"{state}/>"#)
        })
        .collect();
    let sheet_links: String = sheets.iter().enumerate().map(|(index, _)| {
        let id = index + 1;
        format!(r#"<Relationship Id="sheet{id}" Type="{TYPES}/worksheet" Target="worksheets/sheet{id}.xml"/>"#)
    }).collect();
    let calc_link = if calc_chain {
        format!(r#"<Relationship Id="calc" Type="{TYPES}/calcChain" Target="calcChain.xml"/>"#)
    } else {
        String::new()
    };
    let mut files = vec![
        (
            "_rels/.rels",
            format!(
                r#"<Relationships xmlns="{RELS}"><Relationship Id="root" Type="{TYPES}/officeDocument" Target="xl/workbook.xml"/></Relationships>"#
            ),
        ),
        (
            "xl/workbook.xml",
            format!(
                r#"<workbook xmlns="{SHEET}" xmlns:r="{TYPES}"><sheets>{sheet_list}</sheets>{workbook_extra}</workbook>"#
            ),
        ),
        (
            "xl/_rels/workbook.xml.rels",
            format!(
                r#"<Relationships xmlns="{RELS}">{sheet_links}<Relationship Id="sst" Type="{TYPES}/sharedStrings" Target="sharedStrings.xml"/>{calc_link}</Relationships>"#
            ),
        ),
        ("xl/sharedStrings.xml", table.to_owned()),
        ("independent.bin", "Keep this package part".into()),
    ].into_iter().map(|(name, data)| (name.to_owned(), data)).collect::<Vec<_>>();
    files.extend(sheets.iter().enumerate().map(|(index, (_, xml))| {
        (
            format!("xl/worksheets/sheet{}.xml", index + 1),
            (*xml).to_owned(),
        )
    }));
    if calc_chain {
        files.extend([
            (
                "[Content_Types].xml".into(),
                r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/xl/calcChain.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.calcChain+xml"/></Types>"#.into(),
            ),
            (
                "xl/calcChain.xml".into(),
                format!(r#"<calcChain xmlns="{SHEET}"><c r="C1" i="1"/><c r="A1" i="2"/></calcChain>"#),
            ),
        ]);
    }
    files.extend(
        extra_parts
            .iter()
            .map(|(name, xml)| ((*name).into(), (*xml).into())),
    );
    for (name, data) in files {
        archive
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(data.as_bytes()).unwrap();
    }
    archive.finish().unwrap();
}

fn export(source: &Path, projection: &Path) -> String {
    let baseline = export_roundtrip_to(
        source,
        projection,
        false,
        false,
        Profile::RoundTrip,
        SidecarForm::Zip,
    )
    .unwrap();
    assert!(baseline.editable);
    fs::read_to_string(projection).unwrap()
}

fn sheet_edit(table: &str, directives: &str) -> String {
    let position = table.find("<!--drmd:sheet-table ").unwrap();
    let end = position + table[position..].find('\n').unwrap() + 1;
    format!("{}{directives}{}", &table[..end], &table[end..])
}

#[test]
fn restores_rows_and_columns_in_declared_order_and_keeps_package_parts() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("structure.xlsx");
    let table =
        format!(r#"<sst xmlns="{SHEET}" count="1" uniqueCount="1"><si><t>日本語</t></si></sst>"#);
    let sheet = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetPr syncHorizontal="1" syncVertical="true" syncRef="C2"/><dimension ref="A1:C3"/><sheetViews><sheetView topLeftCell="A1" workbookViewId="0"><pane xSplit="2" ySplit="2" topLeftCell="C3" activePane="topRight" state="frozen"/><selection pane="topRight" activeCell="C2" sqref="B2:C3"/></sheetView></sheetViews><cols><col min="2" max="3" width="17" customWidth="1"/></cols><sheetData>
        <row r="1" spans="1:3"><c r="A1"><v>1</v></c><c r="B1"><v>11</v></c><c r="C1"><v>12</v></c></row>
        <row r="2" spans="1:3" ht="20" customHeight="1"><c r="A2" t="s"><v>0</v></c><c r="B2"><v>22</v></c><c r="C2"><v>23</v></c></row>
        <row r="3"><c r="A3"><v>31</v></c><c r="C3"><v>33</v></c></row>
        </sheetData></worksheet>"#
    );
    workbook(&source, &sheet, &table);
    let projection = scratch.path().join("structure.md");
    let baseline = export(&source, &projection);
    assert!(baseline.contains("insert-row,delete-row,insert-column,delete-column"));
    let directives = concat!(
        "<!--drmd:sheet-edit operation=insert-row at=2 count=2-->\n",
        "<!--drmd:sheet-edit operation=delete-row at=5-->\n",
        "<!--drmd:sheet-edit operation=insert-column at=B count=2-->\n",
        "<!--drmd:sheet-edit operation=delete-column at=D-->\n"
    );
    let edited =
        sheet_edit(&baseline, directives).replace("| 日本語 | 22 | 23 |", "| 日本語 | 22 | 205 |");
    fs::write(&projection, edited).unwrap();
    let diff = restore::diff(&projection).unwrap();
    assert!(diff.valid);
    let operations = diff.data["patch_set"]["operations"].as_array().unwrap();
    assert_eq!(
        operations
            .iter()
            .map(|op| op["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec![
            "replace_content",
            "insert_row",
            "delete_row",
            "insert_column",
            "delete_column"
        ]
    );
    let output = scratch.path().join("updated.xlsx");
    restore::restore_edited(&projection, Some(&output), false).unwrap();
    let edited = member(&output, "xl/worksheets/sheet1.xml");
    for expected in [
        r#"sheetPr syncHorizontal="1" syncVertical="true" syncRef="D4""#,
        r#"dimension ref="A1:D4""#,
        r#"activeCell="D4" sqref="D4""#,
        r#"pane xSplit="3" ySplit="4" topLeftCell="D5" activePane="topRight" state="frozen""#,
        r#"col min="4" max="4" width="17" customWidth="1""#,
        r#"<row r="4"  ht="20" customHeight="1">"#,
        r#"<c r="A4" t="s"><v>0</v></c>"#,
        r#"<c r="D4"><v>205</v></c>"#,
    ] {
        assert!(edited.contains(expected), "missing {expected} in {edited}");
    }
    assert!(!edited.contains(r#"<row r="2""#));
    assert!(!edited.contains("<v>22</v>"));
    assert!(!edited.contains("<v>33</v>"));
    for part in [
        "xl/sharedStrings.xml",
        "xl/_rels/workbook.xml.rels",
        "independent.bin",
    ] {
        assert_eq!(member(&source, part), member(&output, part));
    }
    let restored = read_document(&output, false).unwrap();
    let visible = format!("{:?}", restored.sections);
    assert!(visible.contains("日本語") && visible.contains("205"));

    fs::write(&projection, sheet_edit(&baseline, directives)).unwrap();
    let only_structure = scratch.path().join("only-structure.xlsx");
    restore::restore_edited(&projection, Some(&only_structure), false).unwrap();
    assert_eq!(
        member(&source, "xl/workbook.xml"),
        member(&only_structure, "xl/workbook.xml")
    );

    // Delete the only shared-text occurrence in a separate edit. The optional
    // count metadata is removed without compacting the shared string table.
    let no_frozen_rows = sheet.replace("ySplit=\"2\"", "ySplit=\"1\"");
    let text_source = scratch.path().join("shared-deletion.xlsx");
    workbook(&text_source, &no_frozen_rows, &table);
    let text_projection = scratch.path().join("shared-deletion.md");
    let baseline = export(&text_source, &text_projection);
    fs::write(
        &text_projection,
        sheet_edit(
            &baseline,
            "<!--drmd:sheet-edit operation=delete-row at=2-->\n",
        ),
    )
    .unwrap();
    let deleted = scratch.path().join("deleted.xlsx");
    restore::restore_edited(&text_projection, Some(&deleted), false).unwrap();
    let strings = member(&deleted, "xl/sharedStrings.xml");
    assert!(!strings.contains("count=") && !strings.contains("uniqueCount="));
    assert!(strings.contains("<si><t>日本語</t></si>"));
}

#[test]
fn rejects_unbound_unsafe_or_conflicting_structure_without_writing_output() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("structure.xlsx");
    let sheet = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData><row r="1"><c r="A1"><v>10</v></c></row><row r="2"><c r="A2"><v>20</v></c></row></sheetData></worksheet>"#
    );
    let table = format!(r#"<sst xmlns="{SHEET}"/>"#);
    workbook(&source, &sheet, &table);
    let projection = scratch.path().join("structure.md");
    let baseline = export(&source, &projection);
    let output = scratch.path().join("existing.xlsx");
    fs::write(&output, b"Existing output").unwrap();
    let directive = "<!--drmd:sheet-edit operation=delete-row at=2-->\n";
    for edited in [
        format!("{baseline}{directive}"),
        sheet_edit(&baseline, directive).replace("| 20 |", "| 21 |"),
        sheet_edit(
            &baseline,
            "<!--drmd:sheet-edit operation=insert-column at=XFD-->\n",
        ),
        sheet_edit(
            &baseline,
            "<!--drmd:sheet-edit operation=insert-row at=1 count=0-->\n",
        ),
        sheet_edit(&baseline, directive).replace("source-rows=1,2", "source-rows=1,3"),
        sheet_edit(
            &baseline,
            "<!--drmd:sheet-edit operation=insert-row at=3-->\n",
        ),
        sheet_edit(
            &baseline,
            "<!--drmd:sheet-edit operation=insert-column at=B-->\n",
        ),
    ] {
        fs::write(&projection, edited).unwrap();
        assert!(!restore::diff(&projection).unwrap().valid);
        assert!(restore::restore_edited(&projection, Some(&output), true).is_err());
        assert_eq!(fs::read(&output).unwrap(), b"Existing output");
    }

    let styled_source = scratch.path().join("last-column-style.xlsx");
    let styled = sheet.replace(
        "<sheetData>",
        r#"<cols><col min="16384" max="16384" width="17" customWidth="1"/></cols><sheetData>"#,
    );
    workbook(&styled_source, &styled, &table);
    let styled_projection = scratch.path().join("last-column-style.md");
    let baseline = export(&styled_source, &styled_projection);
    assert!(baseline.contains("source-structure-v1"));
    fs::write(
        &styled_projection,
        sheet_edit(
            &baseline,
            "<!--drmd:sheet-edit operation=insert-column at=A-->\n",
        ),
    )
    .unwrap();
    assert!(!restore::diff(&styled_projection).unwrap().valid);
    assert!(restore::restore_edited(&styled_projection, Some(&output), true).is_err());
    assert_eq!(fs::read(&output).unwrap(), b"Existing output");

    let invalid_anchor = scratch.path().join("invalid-sync-ref.xlsx");
    let invalid_sheet = sheet.replace(
        "<sheetData>",
        r#"<sheetPr syncVertical="1" syncRef="A1:A2"/><sheetData>"#,
    );
    workbook(&invalid_anchor, &invalid_sheet, &table);
    let invalid_projection = scratch.path().join("invalid-sync-ref.md");
    let baseline = export(&invalid_anchor, &invalid_projection);
    assert!(!baseline.contains("source-structure-v1"));
    fs::write(&invalid_projection, sheet_edit(&baseline, directive)).unwrap();
    assert!(!restore::diff(&invalid_projection).unwrap().valid);
    assert!(restore::restore_edited(&invalid_projection, Some(&output), true).is_err());
    assert_eq!(fs::read(&output).unwrap(), b"Existing output");

    let formula_source = scratch.path().join("formula.xlsx");
    let formula_sheet = sheet.replace("<v>20</v>", r#"<f>INDIRECT(A1)*2</f><v>20</v>"#);
    workbook(&formula_source, &formula_sheet, &table);
    let formula_projection = scratch.path().join("formula.md");
    let baseline = export(&formula_source, &formula_projection);
    assert!(!baseline.contains("source-structure-v1"));
    fs::write(&formula_projection, sheet_edit(&baseline, directive)).unwrap();
    assert!(!restore::diff(&formula_projection).unwrap().valid);
    assert!(restore::restore_edited(&formula_projection, Some(&output), true).is_err());
    assert_eq!(fs::read(&output).unwrap(), b"Existing output");
}

#[test]
fn structural_edits_shift_a1_formulas_and_their_cross_sheet_dependents() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("with-formulas.xlsx");
    let data = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData>
        <row r="1"><c r="A1"><v>1</v></c><c r="B1"><v>2</v></c><c r="C1"><f>SUM($B$1:B2)</f><v>6</v></c></row>
        <row r="2"><c r="A2"><v>3</v></c><c r="B2"><v>4</v></c><c r="C2"><f>A2+B1</f><v>5</v></c></row>
        <row r="3"><c r="A3"><v>5</v></c><c r="B3"><v>6</v></c><c r="C3"><f>SUM(B3:B2)</f><v>10</v></c></row>
        </sheetData></worksheet>"#
    );
    let calculations = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData><row r="1"><c r="A1"><f>Data!$B$2+SUM('Data'!B2:B3)</f><v>14</v></c><c r="B1"><f>A1*2</f><v>28</v></c></row></sheetData></worksheet>"#
    );
    let table = format!(r#"<sst xmlns="{SHEET}"/>"#);
    workbook_with_sheets(
        &source,
        &[("Data", &data), ("Calculations", &calculations)],
        &table,
        true,
    );
    let projection = scratch.path().join("with-formulas.md");
    let baseline = export(&source, &projection);
    assert!(baseline.contains("source-structure-v1"));
    let edited = sheet_edit(
        &baseline,
        concat!(
            "<!--drmd:sheet-edit operation=insert-row at=2-->\n",
            "<!--drmd:sheet-edit operation=delete-row at=3-->\n",
            "<!--drmd:sheet-edit operation=insert-column at=B-->\n"
        ),
    );
    fs::write(&projection, edited).unwrap();
    let diff = restore::diff(&projection).unwrap();
    assert!(diff.valid);
    assert_eq!(
        diff.data["dirty_set"]["dirty_part_uris"],
        serde_json::json!([
            "/[Content_Types].xml",
            "/xl/_rels/workbook.xml.rels",
            "/xl/calcChain.xml",
            "/xl/workbook.xml",
            "/xl/worksheets/sheet1.xml",
            "/xl/worksheets/sheet2.xml"
        ])
    );
    let output = scratch.path().join("updated.xlsx");
    restore::restore_edited(&projection, Some(&output), false).unwrap();
    let data = member(&output, "xl/worksheets/sheet1.xml");
    assert!(
        data.contains(r#"<c r="D1"><f>SUM($C$1:C2)</f></c>"#),
        "{data}"
    );
    assert!(
        data.contains(r#"<c r="D3"><f>SUM(C3:C3)</f></c>"#),
        "{data}"
    );
    assert!(!data.contains("<f>A2+B1</f>"));
    let formulas = member(&output, "xl/worksheets/sheet2.xml");
    assert!(
        formulas.contains("<f>#REF!+SUM(&apos;Data&apos;!C3:C3)</f>")
            || formulas.contains("<f>#REF!+SUM('Data'!C3:C3)</f>"),
        "{formulas}"
    );
    assert!(formulas.contains("<f>A1*2</f></c>"), "{formulas}");
    assert!(!formulas.contains("<v>"));
    let workbook = member(&output, "xl/workbook.xml");
    assert!(workbook.contains(r#"fullCalcOnLoad="1""#));
    assert!(!member(&output, "xl/_rels/workbook.xml.rels").contains("calcChain"));
    assert!(!member(&output, "[Content_Types].xml").contains("calcChain"));
    let archive = zip::ZipArchive::new(fs::File::open(output).unwrap()).unwrap();
    assert!(archive.index_for_name("xl/calcChain.xml").is_none());
}

#[test]
fn structural_restore_moves_merges_and_workbook_and_local_names() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("names-and-merges.xlsx");
    let data = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData>
        <row r="1"><c r="A1"><v>10</v></c><c r="B1"><v>20</v></c><c r="C1"><v>30</v></c></row>
        <row r="2"><c r="A2"><v>1</v></c><c r="B2"><v>2</v></c></row>
        <row r="3"><c r="A3"><v>3</v></c></row>
        <row r="4"><c r="A4"><v>4</v></c><c r="C4"><v>5</v></c></row>
        </sheetData><mergeCells count="2"><mergeCell ref="B2:C3"/><mergeCell ref="A4:B4"/></mergeCells></worksheet>"#
    );
    let formulas = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData><row r="1"><c r="A1"><f>SUM(測定値)+Data!Owned</f><v>10</v></c><c r="B1"><f>Data!$C$4</f><v>5</v></c></row></sheetData></worksheet>"#
    );
    let names = r#"<definedNames><definedName name="測定値">'Data'!$A$2:$A$4</definedName><definedName name="Owned" localSheetId="0">Data!$B$2</definedName><definedName name="_xlnm.Print_Area" localSheetId="0">Data!$A$1:$C$4</definedName><definedName name="_xlnm.Print_Titles" localSheetId="0">Data!$1:$2,Data!$A:$B</definedName></definedNames>"#;
    workbook_with_metadata(
        &source,
        &[("Data", &data), ("Stats", &formulas)],
        &format!(r#"<sst xmlns="{SHEET}"/>"#),
        false,
        names,
        &[],
    );
    let projection = scratch.path().join("edits.md");
    let baseline = export(&source, &projection);
    assert!(baseline.contains("source-structure-v1"), "{baseline}");
    fs::write(
        &projection,
        sheet_edit(
            &baseline,
            concat!(
                "<!--drmd:sheet-edit operation=insert-row at=3 count=2-->\n",
                "<!--drmd:sheet-edit operation=insert-column at=C-->\n",
                "<!--drmd:sheet-edit operation=delete-row at=6-->\n"
            ),
        ),
    )
    .unwrap();
    let diff = restore::diff(&projection).unwrap();
    assert!(diff.valid, "{:?}", diff.data);
    assert_eq!(
        diff.data["dirty_set"]["dirty_part_uris"],
        serde_json::json!([
            "/xl/workbook.xml",
            "/xl/worksheets/sheet1.xml",
            "/xl/worksheets/sheet2.xml"
        ])
    );
    let output = scratch.path().join("merged.xlsx");
    restore::restore_edited(&projection, Some(&output), false).unwrap();
    let worksheet = member(&output, "xl/worksheets/sheet1.xml");
    assert!(
        worksheet.contains(r#"<mergeCells count="1"><mergeCell ref="B2:D5"/></mergeCells>"#),
        "{worksheet}"
    );
    let book = member(&output, "xl/workbook.xml");
    assert!(
        book.contains("apos;Data&apos;!$A$2:$A$5") || book.contains("'Data'!$A$2:$A$5"),
        "{book}"
    );
    assert!(book.contains("Data!$A$1:$D$5") && book.contains("Data!$1:$2,Data!$A:$B"));
    assert!(book.contains(r#"fullCalcOnLoad="1""#));
    let stats = member(&output, "xl/worksheets/sheet2.xml");
    assert!(
        stats.contains("<f>SUM(測定値)+Data!Owned</f></c>"),
        "{stats}"
    );
    assert!(stats.contains("<f>#REF!</f></c>"));
    assert!(export(&output, &scratch.path().join("reexport.md")).contains("source-structure-v1"));

    let before = fs::read(&output).unwrap();
    fs::write(
        &projection,
        sheet_edit(
            &baseline,
            "<!--drmd:sheet-edit operation=delete-row at=2-->\n",
        ),
    )
    .unwrap();
    assert!(!restore::diff(&projection).unwrap().valid);
    assert!(restore::restore_edited(&projection, Some(&output), true).is_err());
    assert_eq!(fs::read(&output).unwrap(), before);
}

#[test]
fn structural_restore_keeps_table_ranges_filters_columns_and_headers_consistent() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("table.xlsx");
    let data = format!(
        r#"<worksheet xmlns="{SHEET}" xmlns:r="{TYPES}"><sheetData>
        <row r="1"><c r="A1" t="inlineStr"><is><t>Item</t></is></c><c r="B1" t="s"><v>0</v></c></row>
        <row r="2"><c r="A2"><v>1</v></c><c r="B2"><v>2</v></c></row>
        <row r="3"><c r="A3"><v>3</v></c><c r="B3"><v>4</v></c></row>
        </sheetData><tableParts count="1"><tablePart r:id="table1"/></tableParts></worksheet>"#
    );
    let table = format!(
        r#"<table xmlns="{SHEET}" id="5" name="Orders" displayName="Orders" ref="A1:B3" totalsRowShown="0"><autoFilter ref="A1:B3"/><tableColumns count="2"><tableColumn id="2" name="Item"/><tableColumn id="8" name="Amount"/></tableColumns><tableStyleInfo name="TableStyleMedium2" showRowStripes="1"/></table>"#
    );
    let rels = format!(
        r#"<Relationships xmlns="{RELS}"><Relationship Id="table1" Type="{TYPES}/table" Target="../tables/table1.xml"/></Relationships>"#
    );
    let content_types = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/xl/tables/table1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.table+xml"/></Types>"#;
    let formulas = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData><row r="1"><c r="A1"><f>SUM(Orders[Amount])+SUM(Orders[#Data])+SUM(Orders)</f><v>16</v></c></row></sheetData></worksheet>"#
    );
    workbook_with_metadata(
        &source,
        &[("Data", &data), ("Stats", &formulas)],
        &format!(r#"<sst xmlns="{SHEET}"><si><t>Amount</t></si></sst>"#),
        false,
        "",
        &[
            ("xl/worksheets/_rels/sheet1.xml.rels", &rels),
            ("xl/tables/table1.xml", &table),
            ("[Content_Types].xml", content_types),
        ],
    );
    let projection = scratch.path().join("table.md");
    let baseline = export(&source, &projection);
    assert!(baseline.contains("source-structure-v1"), "{baseline}");
    fs::write(
        &projection,
        sheet_edit(
            &baseline,
            concat!(
                "<!--drmd:sheet-edit operation=insert-row at=2-->\n",
                "<!--drmd:sheet-edit operation=insert-column at=B-->\n"
            ),
        ),
    )
    .unwrap();
    let diff = restore::diff(&projection).unwrap();
    assert!(diff.valid, "{:?}", diff.data);
    assert_eq!(
        diff.data["dirty_set"]["dirty_part_uris"],
        serde_json::json!([
            "/xl/tables/table1.xml",
            "/xl/workbook.xml",
            "/xl/worksheets/sheet1.xml",
            "/xl/worksheets/sheet2.xml"
        ])
    );
    let output = scratch.path().join("updated-table.xlsx");
    restore::restore_edited(&projection, Some(&output), false).unwrap();
    let restored = member(&output, "xl/tables/table1.xml");
    let document = roxmltree::Document::parse(&restored).unwrap();
    assert_eq!(document.root_element().attribute("ref"), Some("A1:C4"));
    let filter = document.root_element().first_element_child().unwrap();
    assert_eq!(filter.attribute("ref"), Some("A1:C4"));
    let columns = filter.next_sibling_element().unwrap();
    assert_eq!(columns.attribute("count"), Some("3"));
    let titles: Vec<_> = columns
        .children()
        .filter(|node| node.is_element())
        .map(|node| {
            (
                node.attribute("id").unwrap(),
                node.attribute("name").unwrap(),
            )
        })
        .collect();
    assert_eq!(titles, [("2", "Item"), ("9", "Column1"), ("8", "Amount")]);
    let sheet = member(&output, "xl/worksheets/sheet1.xml");
    assert!(sheet.contains(r#"r="B1" t="inlineStr"><is><t>Column1</t></is></c>"#));
    assert!(sheet.contains(r#"r="C3"><v>2</v></c>"#));
    assert_eq!(member(&output, "xl/worksheets/_rels/sheet1.xml.rels"), rels);
    assert_eq!(member(&output, "[Content_Types].xml"), content_types);
    assert!(member(&output, "xl/worksheets/sheet2.xml")
        .contains("<f>SUM(Orders[Amount])+SUM(Orders[#Data])+SUM(Orders)</f></c>"));

    let second = scratch.path().join("reexport-table.md");
    let second_baseline = export(&output, &second);
    assert!(second_baseline.contains("source-structure-v1"));
    fs::write(
        &second,
        sheet_edit(
            &second_baseline,
            "<!--drmd:sheet-edit operation=delete-column at=A-->\n",
        ),
    )
    .unwrap();
    let narrowed = scratch.path().join("narrowed-table.xlsx");
    restore::restore_edited(&second, Some(&narrowed), false).unwrap();
    let narrowed_table = member(&narrowed, "xl/tables/table1.xml");
    assert!(
        narrowed_table.contains(r#"ref="A1:B4""#)
            && narrowed_table.contains(r#"<tableColumns count="2">"#)
    );
    assert!(!narrowed_table.contains(r#"name="Item""#));

    let original = fs::read(&output).unwrap();
    let body_edit = baseline.replacen("| 1 | 2 |", "| 1 | 9 |", 1);
    assert_ne!(body_edit, baseline);
    fs::write(&projection, body_edit).unwrap();
    assert!(restore::diff(&projection).unwrap().valid);
    assert!(restore::preflight(&projection).is_ok());
    let body_output = scratch.path().join("body-edited.xlsx");
    restore::restore_edited(&projection, Some(&body_output), false).unwrap();
    assert_eq!(member(&body_output, "xl/tables/table1.xml"), table);
    assert!(member(&body_output, "xl/worksheets/sheet1.xml").contains(r#"r="B2"><v>9</v>"#));

    let renamed = baseline.replacen("| Item | Amount |", "| Item | Revenue |", 1);
    assert_ne!(renamed, baseline);
    for (label, bad) in [
        ("rename table header without directives", renamed),
        (
            "delete header row",
            sheet_edit(
                &baseline,
                "<!--drmd:sheet-edit operation=delete-row at=1-->\n",
            ),
        ),
        (
            "delete referenced column",
            sheet_edit(
                &baseline,
                "<!--drmd:sheet-edit operation=delete-column at=B-->\n",
            ),
        ),
        (
            "rename table header with directives",
            sheet_edit(
                &baseline.replacen("| Item | Amount |", "| Reworded | Amount |", 1),
                "<!--drmd:sheet-edit operation=insert-row at=2-->\n",
            ),
        ),
    ] {
        fs::write(&projection, bad).unwrap();
        assert!(!restore::diff(&projection).unwrap().valid, "{label}");
        assert!(restore::preflight(&projection).is_err(), "{label}");
        assert!(
            restore::restore_edited(&projection, Some(&output), true).is_err(),
            "{label}"
        );
        assert_eq!(fs::read(&output).unwrap(), original);
    }
}

#[test]
fn structural_restore_rebases_dynamic_names_and_scoped_dependencies() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("dynamic.xlsx");
    let data = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData>
        <row r="1"><c r="A1"><v>1</v></c><c r="B1"><v>21</v></c></row>
        <row r="2"><c r="A2"><v>2</v></c><c r="B2"><v>22</v></c></row>
        <row r="3"><c r="A3"><v>3</v></c><c r="B3"><v>23</v></c></row>
        <row r="4"><c r="A4"><v>4</v></c><c r="B4"><v>24</v></c></row>
        </sheetData></worksheet>"#
    );
    let formulas = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData><row r="1"><c r="A1"><f>SUM(IndexWindow)+SUM(Data!ScopedWindow)</f><v>69</v></c></row></sheetData></worksheet>"#
    );
    let names = concat!(
        r#"<definedNames><definedName name="IndexWindow">Data!$B$2:INDEX(Data!$B:$B,COUNTA(Data!$B:$B))</definedName>"#,
        r#"<definedName name="ScopedWindow" localSheetId="0">=OFFSET(Data!$B$2,0,0,DataCount,1)</definedName>"#,
        r#"<definedName name="DataCount" localSheetId="0">COUNTA(Data!$B$2:$B$4)</definedName></definedNames>"#,
    );
    workbook_with_metadata(
        &source,
        &[("Data", &data), ("Stats", &formulas)],
        &format!(r#"<sst xmlns="{SHEET}"/>"#),
        false,
        names,
        &[],
    );
    let projection = scratch.path().join("dynamic.md");
    let baseline = export(&source, &projection);
    assert!(baseline.contains("source-structure-v1"), "{baseline}");
    let edited = sheet_edit(
        &baseline,
        concat!(
            "<!--drmd:sheet-edit operation=insert-row at=3-->\n",
            "<!--drmd:sheet-edit operation=insert-column at=B-->\n",
        ),
    );
    fs::write(&projection, edited).unwrap();
    let diff = restore::diff(&projection).unwrap();
    assert!(diff.valid, "{:?}", diff.data);
    assert!(restore::preflight(&projection).is_ok());
    let output = scratch.path().join("restored-dynamic.xlsx");
    assert_eq!(
        restore::restore_edited(&projection, Some(&output), false)
            .unwrap()
            .fidelity,
        "F1"
    );
    let book = member(&output, "xl/workbook.xml");
    assert!(
        book.contains("Data!$C$2:INDEX(Data!$C:$C,COUNTA(Data!$C:$C))"),
        "{book}"
    );
    assert!(
        book.contains("=OFFSET(Data!$C$2,0,0,DataCount,1)")
            && book.contains("COUNTA(Data!$C$2:$C$5)")
    );
    assert!(book.contains(r#"fullCalcOnLoad="1""#));
    assert!(member(&output, "xl/worksheets/sheet2.xml")
        .contains("<f>SUM(IndexWindow)+SUM(Data!ScopedWindow)</f></c>"));
    assert!(export(&output, &scratch.path().join("dynamic-reexport.md"))
        .contains("source-structure-v1"));
    let original = fs::read(&output).unwrap();
    fs::write(
        &projection,
        sheet_edit(
            &baseline,
            "<!--drmd:sheet-edit operation=delete-row at=2-->\n",
        ),
    )
    .unwrap();
    assert!(!restore::diff(&projection).unwrap().valid);
    assert!(restore::preflight(&projection).is_err());
    assert!(restore::restore_edited(&projection, Some(&output), true).is_err());
    assert_eq!(fs::read(&output).unwrap(), original);

    for (label, definition) in [
        ("external", "OFFSET('[External.xlsx]Data'!$B$2,0,0,1,1)"),
        ("indirect", "INDIRECT(Data!$B$2)"),
        ("indirect-cycle", "INDIRECT(&quot;IndexWindow&quot;)"),
        ("relative", "OFFSET(Data!$B2,0,0,1,1)"),
        ("cycle", "IndexWindow"),
    ] {
        let invalid = scratch.path().join(format!("dynamic-{label}.xlsx"));
        let metadata = format!(
            r#"<definedNames><definedName name="IndexWindow">{definition}</definedName></definedNames>"#
        );
        workbook_with_metadata(
            &invalid,
            &[("Data", &data)],
            &format!(r#"<sst xmlns="{SHEET}"/>"#),
            false,
            &metadata,
            &[],
        );
        assert!(
            !export(
                &invalid,
                &scratch.path().join(format!("invalid-{label}.md"))
            )
            .contains("source-structure-v1"),
            "{label}"
        );
    }
}

#[test]
fn structural_indirect_preserves_literal_targets_and_rebases_verified_dependencies() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("indirect.xlsx");
    let data = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData>
        <row r="1"><c r="A1"><v>1</v></c><c r="B1"><v>11</v></c></row>
        <row r="2"><c r="A2"><v>2</v></c><c r="B2"><v>12</v></c></row>
        <row r="3"><c r="A3"><v>3</v></c><c r="B3"><v>13</v></c></row>
        </sheetData></worksheet>"#
    );
    let stats = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData>
        <row r="1"><c r="A1"><f>SUM(INDIRECT("Data!B"&amp;ROW(Data!$B$3)))+INDIRECT("Pinned")</f><v>25</v></c>
        <c r="B1"><f>INDIRECT("R[1]C",FALSE)</f><v>5</v></c>
        <c r="C1"><f>INDIRECT("Data!B"&amp;2)</f><v>12</v></c></row>
        <row r="2"><c r="B2"><v>5</v></c></row>
        </sheetData></worksheet>"#
    );
    let names = concat!(
        r#"<definedNames><definedName name="Pinned">Data!$B$2</definedName>"#,
        r#"<definedName name="Frozen">=INDIRECT("Data!$B$2")</definedName>"#,
        r#"<definedName name="RowTarget">=INDIRECT("Data!B"&amp;ROW(Data!$B$3))</definedName></definedNames>"#,
    );
    workbook_with_metadata(
        &source,
        &[("Data", &data), ("Stats", &stats)],
        &format!(r#"<sst xmlns="{SHEET}"/>"#),
        true,
        names,
        &[],
    );
    let projection = scratch.path().join("indirect.md");
    let baseline = export(&source, &projection);
    assert!(baseline.contains("source-structure-v1"), "{baseline}");
    let edited = baseline.replacen(
        r#"`=INDIRECT("Data!B"&amp;2)` → 12"#,
        r#"`=INDIRECT("Data!B"&amp;3)` → 12"#,
        1,
    );
    assert_ne!(edited, baseline, "{baseline}");
    fs::write(
        &projection,
        sheet_edit(
            &edited,
            concat!(
                "<!--drmd:sheet-edit operation=insert-row at=3-->\n",
                "<!--drmd:sheet-edit operation=insert-column at=B-->\n",
            ),
        ),
    )
    .unwrap();
    let diff = restore::diff(&projection).unwrap();
    assert!(diff.valid, "{:?}", diff.data);
    assert!(restore::preflight(&projection).is_ok());
    let output = scratch.path().join("indirect-restored.xlsx");
    assert_eq!(
        restore::restore_edited(&projection, Some(&output), false)
            .unwrap()
            .fidelity,
        "F1"
    );
    let book_xml = member(&output, "xl/workbook.xml");
    let book = roxmltree::Document::parse(&book_xml).unwrap();
    let defined = |name| {
        book.descendants()
            .find(|node| node.attribute("name") == Some(name))
            .unwrap()
            .text()
            .unwrap()
    };
    assert_eq!(defined("Pinned"), "Data!$C$2");
    assert_eq!(defined("Frozen"), r#"=INDIRECT("Data!$B$2")"#);
    assert_eq!(
        defined("RowTarget"),
        r#"=INDIRECT("Data!B"&ROW(Data!$C$4))"#
    );
    let worksheet = member(&output, "xl/worksheets/sheet2.xml");
    let document = roxmltree::Document::parse(&worksheet).unwrap();
    let formula = |address| {
        let cell = document
            .descendants()
            .find(|child| child.attribute("r") == Some(address))
            .unwrap();
        assert!(!cell.children().any(|child| child.has_tag_name((
            "http://schemas.openxmlformats.org/spreadsheetml/2006/main",
            "v"
        ))));
        cell.children()
            .find(|child| {
                child.has_tag_name((
                    "http://schemas.openxmlformats.org/spreadsheetml/2006/main",
                    "f",
                ))
            })
            .unwrap()
            .text()
            .unwrap()
    };
    assert_eq!(
        formula("A1"),
        r#"SUM(INDIRECT("Data!B"&ROW(Data!$C$4)))+INDIRECT("Pinned")"#
    );
    assert_eq!(formula("B1"), r#"INDIRECT("R[1]C",FALSE)"#);
    assert_eq!(formula("C1"), r#"INDIRECT("Data!B"&3)"#);
    assert!(worksheet.contains("&amp;"));
    let archive = zip::ZipArchive::new(fs::File::open(&output).unwrap()).unwrap();
    assert!(archive.index_for_name("xl/calcChain.xml").is_none());
    let projected = export(&output, &scratch.path().join("indirect-reexport.md"));
    assert!(projected.contains("source-structure-v1"), "{projected}");
    let non_calculated_override = baseline.replacen(r#"`=INDIRECT("Data!B"&amp;2)` → 12"#, "77", 1);
    assert_ne!(non_calculated_override, baseline);
    fs::write(&projection, non_calculated_override).unwrap();
    let original = fs::read(&output).unwrap();
    assert!(!restore::diff(&projection).unwrap().valid);
    assert!(restore::preflight(&projection).is_err());
    assert!(restore::restore_edited(&projection, Some(&output), true).is_err());
    assert_eq!(fs::read(&output).unwrap(), original);
}

#[test]
fn cell_indirect_resolves_plain_text_and_rechecks_the_restored_workbook() {
    let scratch = tempfile::tempdir().unwrap();
    let data = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData>
        <row r="1"><c r="A1" t="inlineStr"><is><t>Data!B2</t></is></c><c r="B1"><v>10</v></c><c r="C1"><v>100</v></c></row>
        <row r="2"><c r="A2" t="s"><v>0</v></c><c r="B2"><v>20</v></c><c r="C2"><v>200</v></c></row>
        <row r="3"><c r="B3"><v>30</v></c><c r="C3"><v>300</v></c></row>
        </sheetData></worksheet>"#
    );
    let stats = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData>
        <row r="1"><c r="A1"><f>SUM(INDIRECT(Data!$A$1))</f><v>20</v></c><c r="B1"><f>1+1</f><v>2</v></c><c r="C1"><f>A1+3</f><v>23</v></c><c r="D1"><f>OFFSET(B1,0,-1)</f><v>20</v></c></row>
        <row r="2"><c r="A2"><f>INDIRECT(Data!A2,TRUE)</f><v>30</v></c></row>
        <row r="3"><c r="B3"><v>30</v></c></row>
        </sheetData></worksheet>"#
    );
    let hidden = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData><row r="1"><c r="A1"><v>9</v></c></row></sheetData></worksheet>"#
    );
    let shared = format!(r#"<sst xmlns="{SHEET}"><si><t>$B$3</t></si></sst>"#);
    let source = scratch.path().join("cell-indirect.xlsx");
    let write_source = |file: &Path, data: &str| {
        workbook_with_hidden_sheets(
            file,
            &[("Data", data), ("Stats", &stats), ("Hidden", &hidden)],
            &["Hidden"],
            &shared,
            true,
            "",
            &[],
        );
    };
    write_source(&source, &data);
    let projection = scratch.path().join("cell-indirect.md");
    let baseline = export(&source, &projection);
    assert!(
        baseline.contains("source-structure-v1")
            && baseline.contains("`=SUM(INDIRECT(Data!$A$1))` → 20"),
        "{baseline}"
    );

    // Editing only the resolved target removes stale caches on another sheet.
    let target_only = baseline.replacen("| 20 | 200 |", "| 25 | 200 |", 1);
    assert_ne!(target_only, baseline);
    fs::write(&projection, &target_only).unwrap();
    let target_diff = restore::diff(&projection).unwrap();
    assert!(target_diff.valid, "{:?}", target_diff.data);
    assert!(target_diff.data["dirty_set"]["dirty_part_uris"]
        .to_string()
        .contains("sheet2.xml"));
    let revised_target = scratch.path().join("changed-target.xlsx");
    restore::restore_edited(&projection, Some(&revised_target), false).unwrap();
    let target_result = member(&revised_target, "xl/worksheets/sheet2.xml");
    assert!(target_result.contains("<f>SUM(INDIRECT(Data!$A$1))</f></c>"));
    assert!(target_result.contains("<f>A1+3</f></c>"));
    assert!(target_result.contains("<f>OFFSET(B1,0,-1)</f></c>"));
    assert!(target_result.contains("<f>INDIRECT(Data!A2,TRUE)</f><v>30</v>"));
    assert!(target_result.contains("<f>1+1</f><v>2</v>"));
    let projected_target = export(&revised_target, &scratch.path().join("changed-target.md"));
    assert!(!projected_target.contains("`=SUM(INDIRECT(Data!$A$1))` → 20"));
    assert!(!projected_target.contains("`=A1+3` → 23"));

    let removed = baseline
        .replacen("`=SUM(INDIRECT(Data!$A$1))` → 20", "=1+1", 1)
        .replacen("`=INDIRECT(Data!A2,TRUE)` → 30", "=1+2", 1);
    fs::write(&projection, &removed).unwrap();
    let replaced = scratch.path().join("removed-indirect.xlsx");
    restore::restore_edited(&projection, Some(&replaced), false).unwrap();
    let replaced_xml = member(&replaced, "xl/worksheets/sheet2.xml");
    assert!(!replaced_xml.contains("INDIRECT"));
    assert!(replaced_xml.contains("<f>A1+3</f></c>"));

    // A visible precedent in an unprojectable grid still certifies edits to
    // the target on a different worksheet.
    let readonly_data = data
        .replacen(
            "<sheetData>",
            r#"<cols><col min="26" max="26" hidden="1"/></cols><sheetData>"#,
            1,
        )
        .replacen("Data!B2", "Stats!B3", 1);
    let readonly_input = scratch.path().join("readonly-precedent.xlsx");
    write_source(&readonly_input, &readonly_data);
    let readonly_projection = scratch.path().join("readonly-precedent.md");
    let readonly_baseline = export(&readonly_input, &readonly_projection);
    let (left, right) = readonly_baseline.rsplit_once("| 30 |").unwrap();
    fs::write(&readonly_projection, format!("{left}| 45 |{right}")).unwrap();
    let revised_readonly = scratch.path().join("changed-hidden-column-target.xlsx");
    restore::restore_edited(&readonly_projection, Some(&revised_readonly), false).unwrap();
    let from_readonly = member(&revised_readonly, "xl/worksheets/sheet2.xml");
    assert!(from_readonly.contains("<c r=\"B3\"><v>45</v></c>"));
    assert!(from_readonly.contains("<f>SUM(INDIRECT(Data!$A$1))</f></c>"));
    assert!(from_readonly.contains("<f>A1+3</f></c>"));

    // Edit both types of source text without editing the formula worksheet.
    let edited =
        baseline
            .replacen("| Data!B2 |", "| Data!C2 |", 1)
            .replacen("| $B$3 |", "| Data!C3 |", 1);
    assert!(
        edited.contains("| Data!C2 |") && edited.contains("| Data!C3 |"),
        "{baseline}"
    );
    fs::write(&projection, &edited).unwrap();
    let diff = restore::diff(&projection).unwrap();
    assert!(diff.valid, "{:?}", diff.data);
    assert!(diff.data["dirty_set"]["dirty_part_uris"]
        .to_string()
        .contains("sheet2.xml"));
    assert!(restore::preflight(&projection).is_ok());
    let revised = scratch.path().join("changed-inputs.xlsx");
    assert_eq!(
        restore::restore_edited(&projection, Some(&revised), false)
            .unwrap()
            .fidelity,
        "F1"
    );
    let result = member(&revised, "xl/worksheets/sheet2.xml");
    assert!(result.contains("<f>SUM(INDIRECT(Data!$A$1))</f></c>"));
    assert!(result.contains("<f>INDIRECT(Data!A2,TRUE)</f></c>"));
    assert!(result.contains("<f>A1+3</f></c>"));
    assert!(result.contains("<f>1+1</f><v>2</v>"));
    let worksheet = member(&revised, "xl/worksheets/sheet1.xml");
    assert!(worksheet.contains("<t>Data!C2</t>") && worksheet.contains(">Data!C3</t>"));
    let zip = zip::ZipArchive::new(fs::File::open(&revised).unwrap()).unwrap();
    assert!(zip.index_for_name("xl/calcChain.xml").is_none());

    // Authored formula changes and precedent edits are certified together.
    let authored = edited.replacen(
        "`=SUM(INDIRECT(Data!$A$1))` → 20",
        "=INDIRECT(Data!A2)*2",
        1,
    );
    assert_ne!(authored, edited);
    fs::write(&projection, &authored).unwrap();
    assert!(restore::diff(&projection).unwrap().valid);
    assert!(restore::preflight(&projection).is_ok());
    let output = scratch.path().join("authored-formula.xlsx");
    restore::restore_edited(&projection, Some(&output), false).unwrap();
    assert!(member(&output, "xl/worksheets/sheet2.xml").contains("<f>INDIRECT(Data!A2)*2</f></c>"));

    // The A1 precedents move, while the strings in those cells stay authored.
    fs::write(
        &projection,
        sheet_edit(
            &edited,
            concat!(
                "<!--drmd:sheet-edit operation=insert-row at=2-->\n",
                "<!--drmd:sheet-edit operation=insert-column at=A-->\n",
            ),
        ),
    )
    .unwrap();
    let diff = restore::diff(&projection).unwrap();
    assert!(diff.valid, "{:?}", diff.data);
    assert!(restore::preflight(&projection).is_ok());
    let shifted = scratch.path().join("shifted-indirect.xlsx");
    restore::restore_edited(&projection, Some(&shifted), false).unwrap();
    let xml = member(&shifted, "xl/worksheets/sheet2.xml");
    assert!(xml.contains("<f>SUM(INDIRECT(Data!$B$1))</f></c>"));
    assert!(xml.contains("<f>INDIRECT(Data!B3,TRUE)</f></c>"));
    let worksheet = member(&shifted, "xl/worksheets/sheet1.xml");
    assert!(worksheet.contains(r#"r="B1" t="inlineStr""#) && worksheet.contains("<t>Data!C2</t>"));
    let again = export(&shifted, &scratch.path().join("shifted-indirect.md"));
    assert!(again.contains("source-structure-v1"), "{again}");

    let saved = fs::read(&revised).unwrap();
    for invalid in [
        baseline.replacen("| Data!B2 |", "| Hidden!A1 |", 1),
        baseline.replacen("| Data!B2 |", "| [External.xlsx]Sheet1!A1 |", 1),
        sheet_edit(
            &baseline,
            "<!--drmd:sheet-edit operation=delete-row at=2-->\n",
        ),
    ] {
        assert_ne!(invalid, baseline);
        fs::write(&projection, invalid).unwrap();
        assert!(!restore::diff(&projection).unwrap().valid);
        assert!(restore::preflight(&projection).is_err());
        assert!(restore::restore_edited(&projection, Some(&revised), true).is_err());
        assert_eq!(fs::read(&revised).unwrap(), saved);
    }
    for (name, blocked_data) in [
        (
            "external",
            data.replace("Data!B2", "'[External.xlsx]Sheet1'!A1"),
        ),
        ("hidden-target", data.replace("Data!B2", "Hidden!A1")),
        (
            "hidden-row",
            data.replace(r#"<row r="2">"#, r#"<row r="2" hidden="1">"#),
        ),
        (
            "computed",
            data.replace(
                r#"t="inlineStr"><is><t>Data!B2</t></is>"#,
                r#"t="str"><f>CONCAT("Data!","B2")</f><v>Data!B2</v>"#,
            ),
        ),
    ] {
        let file = scratch.path().join(format!("{name}.xlsx"));
        write_source(&file, &blocked_data);
        let projected = export(&file, &scratch.path().join(format!("{name}.md")));
        assert!(!projected.contains("source-structure-v1"), "{name}");
    }
}

#[test]
fn structural_restore_fills_calculated_columns_and_rebases_their_template() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("calculated.xlsx");
    let data = format!(
        r#"<worksheet xmlns="{SHEET}" xmlns:r="{TYPES}"><sheetData>
        <row r="1"><c r="A1" t="inlineStr"><is><t>Qty</t></is></c><c r="B1" t="inlineStr"><is><t>Unit Price</t></is></c><c r="C1" t="inlineStr"><is><t>Amount</t></is></c><c r="E1"><v>10</v></c></row>
        <row r="2"><c r="A2"><v>1</v></c><c r="B2"><v>2</v></c><c r="C2" s="0"><f>SUM(Orders[@[Qty]:[Unit Price]])+A2*$E$1</f><v>13</v></c></row>
        <row r="3"><c r="A3"><v>2</v></c><c r="B3"><v>3</v></c><c r="C3" s="0"><f>SUM(Orders[@[Qty]:[Unit Price]])+A3*$E$1</f><v>25</v></c></row>
        <row r="4"><c r="A4"><v>3</v></c><c r="B4"><v>4</v></c><c r="C4" s="0"><f>SUM(Orders[@[Qty]:[Unit Price]])+A4*$E$1</f><v>37</v></c></row>
        </sheetData><tableParts count="1"><tablePart r:id="table1"/></tableParts></worksheet>"#
    );
    let table = format!(
        r#"<table xmlns="{SHEET}" id="5" name="Orders" displayName="Orders" ref="A1:C4" totalsRowShown="0"><autoFilter ref="A1:C4"/><tableColumns count="3"><tableColumn id="1" name="Qty"/><tableColumn id="2" name="Unit Price"/><tableColumn id="3" name="Amount"><calculatedColumnFormula>SUM(Orders[@[Qty]:[Unit Price]])+A2*$E$1</calculatedColumnFormula></tableColumn></tableColumns></table>"#
    );
    let rels = format!(
        r#"<Relationships xmlns="{RELS}"><Relationship Id="table1" Type="{TYPES}/table" Target="../tables/table1.xml"/></Relationships>"#
    );
    let content_types = r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/xl/tables/table1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.table+xml"/></Types>"#;
    workbook_with_metadata(
        &source,
        &[("Data", &data)],
        &format!(r#"<sst xmlns="{SHEET}"/>"#),
        false,
        "",
        &[
            ("xl/worksheets/_rels/sheet1.xml.rels", &rels),
            ("xl/tables/table1.xml", &table),
            ("[Content_Types].xml", content_types),
        ],
    );
    let projection = scratch.path().join("calculated.md");
    let baseline = export(&source, &projection);
    assert!(baseline.contains("source-structure-v1"), "{baseline}");
    fs::write(
        &projection,
        sheet_edit(
            &baseline,
            concat!(
                "<!--drmd:sheet-edit operation=insert-row at=2 count=2-->\n",
                "<!--drmd:sheet-edit operation=delete-row at=3 count=2-->\n",
                "<!--drmd:sheet-edit operation=insert-column at=B-->\n",
            ),
        ),
    )
    .unwrap();
    let diff = restore::diff(&projection).unwrap();
    assert!(diff.valid, "{:?}", diff.data);
    assert!(diff.data["dirty_set"]["dirty_part_uris"]
        .to_string()
        .contains("/xl/tables/table1.xml"));
    assert!(restore::preflight(&projection).is_ok());
    let output = scratch.path().join("calculated-restored.xlsx");
    assert_eq!(
        restore::restore_edited(&projection, Some(&output), false)
            .unwrap()
            .fidelity,
        "F1"
    );
    let restored_table = member(&output, "xl/tables/table1.xml");
    assert!(restored_table.contains(r#"ref="A1:D4""#) && restored_table.contains("<calculatedColumnFormula>SUM(Orders[@[Qty]:[Unit Price]])+A2*$F$1</calculatedColumnFormula>"));
    let worksheet = member(&output, "xl/worksheets/sheet1.xml");
    let document = roxmltree::Document::parse(&worksheet).unwrap();
    for row in 2..=4 {
        let address = format!("D{row}");
        let cell = document
            .descendants()
            .find(|cell| cell.attribute("r") == Some(address.as_str()))
            .unwrap();
        let children: Vec<_> = cell.children().filter(|node| node.is_element()).collect();
        assert_eq!(cell.attribute("s"), Some("0"));
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].tag_name().name(), "f");
        assert_eq!(
            children[0].text().unwrap(),
            format!("SUM(Orders[@[Qty]:[Unit Price]])+A{row}*$F$1")
        );
    }
    assert!(member(&output, "xl/workbook.xml").contains(r#"fullCalcOnLoad="1""#));
    let second = scratch.path().join("calculated-reexport.md");
    let second_baseline = export(&output, &second);
    assert!(
        second_baseline.contains("source-structure-v1"),
        "{second_baseline}"
    );
    let original = fs::read(&output).unwrap();
    fs::write(
        &second,
        sheet_edit(
            &second_baseline,
            "<!--drmd:sheet-edit operation=delete-column at=B-->\n",
        ),
    )
    .unwrap();
    assert!(!restore::diff(&second).unwrap().valid);
    assert!(restore::preflight(&second).is_err());
    assert!(restore::restore_edited(&second, Some(&output), true).is_err());
    assert_eq!(fs::read(&output).unwrap(), original);

    let override_source = scratch.path().join("per-cell-override.xlsx");
    let override_sheet = data
        .replace(
            r#"<c r="C2" s="0"><f>SUM(Orders[@[Qty]:[Unit Price]])+A2*$E$1</f><v>13</v>"#,
            r#"<c r="C2" s="5"><f>B3+$E$1</f><v>13</v>"#,
        )
        .replace(
            "<f>SUM(Orders[@[Qty]:[Unit Price]])+A3*$E$1</f><v>25</v>",
            "<v>99</v>",
        )
        .replace(
            "</sheetData><tableParts",
            r#"</sheetData><ignoredErrors><ignoredError sqref="C2:C3" calculatedColumn="1"/></ignoredErrors><tableParts"#,
        );
    assert_ne!(data, override_sheet);
    workbook_with_metadata(
        &override_source,
        &[("Data", &override_sheet)],
        &format!(r#"<sst xmlns="{SHEET}"/>"#),
        false,
        "",
        &[
            ("xl/worksheets/_rels/sheet1.xml.rels", &rels),
            ("xl/tables/table1.xml", &table),
            ("[Content_Types].xml", content_types),
        ],
    );
    let override_projection = scratch.path().join("per-cell-override.md");
    let override_baseline = export(&override_source, &override_projection);
    assert!(
        override_baseline.contains("source-structure-v1"),
        "{override_baseline}"
    );
    let override_edit = override_baseline
        .replacen("| 2 | 3 | 99 |", "| 2 | 3 | 50 |", 1)
        .replacen(
            r#"`=SUM(Orders\[@\[Qty\]:\[Unit Price\]\])+A4\*$E$1` → 37"#,
            "77",
            1,
        );
    assert_ne!(override_edit, override_baseline, "{override_baseline}");
    assert!(override_edit.contains("| 3 | 4 | 77 |"), "{override_edit}");
    fs::write(
        &override_projection,
        sheet_edit(
            &override_edit,
            concat!(
                "<!--drmd:sheet-edit operation=insert-row at=2-->\n",
                "<!--drmd:sheet-edit operation=insert-column at=B-->\n",
            ),
        ),
    )
    .unwrap();
    let report = restore::diff(&override_projection).unwrap();
    assert!(report.valid, "{:?}", report.data);
    assert!(restore::preflight(&override_projection).is_ok());
    let override_output = scratch.path().join("with-exceptions.xlsx");
    assert_eq!(
        restore::restore_edited(&override_projection, Some(&override_output), false)
            .unwrap()
            .fidelity,
        "F1"
    );
    let xml = member(&override_output, "xl/worksheets/sheet1.xml");
    let document = roxmltree::Document::parse(&xml).unwrap();
    let read = |address| {
        let cell = document
            .descendants()
            .find(|node| node.has_tag_name((SHEET, "c")) && node.attribute("r") == Some(address))
            .unwrap();
        let child = cell.children().find(|node| node.is_element()).unwrap();
        assert_eq!(cell.children().filter(|node| node.is_element()).count(), 1);
        (
            cell.attribute("s"),
            child.tag_name().name(),
            child.text().unwrap(),
        )
    };
    assert_eq!(
        read("D2"),
        (Some("0"), "f", "SUM(Orders[@[Qty]:[Unit Price]])+A2*$F$1")
    );
    assert_eq!(read("D3"), (Some("5"), "f", "C4+$F$1"));
    assert_eq!(read("D4"), (Some("0"), "v", "50"));
    assert_eq!(read("D5"), (Some("0"), "v", "77"));
    assert!(xml.contains(r#"<ignoredError sqref="D3:D4" calculatedColumn="1"/>"#));
    let template = member(&override_output, "xl/tables/table1.xml");
    assert!(template.contains("<calculatedColumnFormula>SUM(Orders[@[Qty]:[Unit Price]])+A2*$F$1</calculatedColumnFormula>"));

    let reexport = scratch.path().join("exceptions-reexport.md");
    let baseline = export(&override_output, &reexport);
    assert!(baseline.contains("source-structure-v1"), "{baseline}");
    let scalar_replacement = baseline.replacen("| 50 |", "| =Orders[@Qty]*8 |", 1);
    assert_ne!(scalar_replacement, baseline, "{baseline}");
    fs::write(&reexport, scalar_replacement).unwrap();
    assert!(restore::diff(&reexport).unwrap().valid);
    assert!(restore::preflight(&reexport).is_ok());
    let with_formula = scratch.path().join("value-to-formula.xlsx");
    assert_eq!(
        restore::restore_edited(&reexport, Some(&with_formula), false)
            .unwrap()
            .fidelity,
        "F1"
    );
    let xml = member(&with_formula, "xl/worksheets/sheet1.xml");
    let document = roxmltree::Document::parse(&xml).unwrap();
    let formula = |address| {
        let cell = document
            .descendants()
            .find(|node| node.has_tag_name((SHEET, "c")) && node.attribute("r") == Some(address))
            .unwrap();
        assert_eq!(cell.attribute("s"), Some("0"));
        assert!(!cell.children().any(|node| node.has_tag_name((SHEET, "v"))));
        cell.children()
            .find(|node| node.has_tag_name((SHEET, "f")))
            .unwrap()
            .text()
            .unwrap()
    };
    assert_eq!(formula("D2"), "SUM(Orders[@[Qty]:[Unit Price]])+A2*$F$1");
    assert_eq!(formula("D4"), "Orders[@Qty]*8");
    assert_eq!(member(&with_formula, "xl/tables/table1.xml"), template);
    let saved = fs::read(&with_formula).unwrap();
    for invalid in [
        baseline.replacen("| 50 |", "| =WEBSERVICE(A1) |", 1),
        baseline.replacen("| 50 |", "| =MissingSheet!A1 |", 1),
        baseline.replacen("| 10 |", "| =A2*8 |", 1),
    ] {
        assert_ne!(invalid, baseline, "{baseline}");
        fs::write(&reexport, invalid).unwrap();
        assert!(!restore::diff(&reexport).unwrap().valid);
        assert!(restore::preflight(&reexport).is_err());
        assert!(restore::restore_edited(&reexport, Some(&with_formula), true).is_err());
        assert_eq!(fs::read(&with_formula).unwrap(), saved);
    }
    let edited = baseline.replacen(
        r#"`=SUM(Orders\[@\[Qty\]:\[Unit Price\]\])+A2\*$F$1`"#,
        "=Orders[@Qty]*5",
        1,
    );
    assert_ne!(edited, baseline, "{baseline}");
    fs::write(&reexport, edited).unwrap();
    assert!(restore::diff(&reexport).unwrap().valid);
    assert!(restore::preflight(&reexport).is_ok());
    let scalar = scratch.path().join("scalar-formula-override.xlsx");
    assert_eq!(
        restore::restore_edited(&reexport, Some(&scalar), false)
            .unwrap()
            .fidelity,
        "F1"
    );
    assert!(member(&scalar, "xl/worksheets/sheet1.xml").contains("<f>Orders[@Qty]*5</f>"));
    assert_eq!(member(&scalar, "xl/tables/table1.xml"), template);

    let final_projection = scratch.path().join("text-and-blank.md");
    let baseline = export(&scalar, &final_projection);
    let edited = baseline
        .replacen(r#"`=Orders\[@Qty\]\*5`"#, "Special price", 1)
        .replacen("`=C4+$F$1`", "", 1);
    assert!(edited.contains("| Special price |"), "{baseline}");
    assert!(!edited.contains("`=C4+$F$1`"), "{baseline}");
    fs::write(&final_projection, edited).unwrap();
    assert!(restore::diff(&final_projection).unwrap().valid);
    assert!(restore::preflight(&final_projection).is_ok());
    let output = scratch.path().join("text-and-blank.xlsx");
    assert_eq!(
        restore::restore_edited(&final_projection, Some(&output), false)
            .unwrap()
            .fidelity,
        "F1"
    );
    let worksheet = member(&output, "xl/worksheets/sheet1.xml");
    let document = roxmltree::Document::parse(&worksheet).unwrap();
    let cell = |address| {
        document
            .descendants()
            .find(|node| node.has_tag_name((SHEET, "c")) && node.attribute("r") == Some(address))
            .unwrap()
    };
    assert_eq!(cell("D2").attribute("t"), Some("inlineStr"));
    assert_eq!(cell("D2").attribute("s"), Some("0"));
    assert!(cell("D2")
        .descendants()
        .any(|node| node.text() == Some("Special price")));
    assert_eq!(cell("D3").attribute("s"), Some("5"));
    assert!(!cell("D3").children().any(|node| node.is_element()));
    assert_eq!(member(&output, "xl/tables/table1.xml"), template);

    let promoted = scratch.path().join("text-and-blank-to-formula.md");
    let baseline = export(&output, &promoted);
    let edited = baseline
        .replacen("| Special price |", "| =Orders[@Qty]*7 |", 1)
        .replacen("| 1 |  | 2 |  |", "| 1 |  | 2 | =A3*5 |", 1);
    assert!(
        edited.contains("| =Orders[@Qty]*7 |") && edited.contains("| =A3*5 |"),
        "{baseline}"
    );
    fs::write(&promoted, edited).unwrap();
    let report = restore::diff(&promoted).unwrap();
    assert!(report.valid, "{:?}", report.data);
    assert!(restore::preflight(&promoted).is_ok());
    let result = scratch.path().join("text-and-blank-to-formula.xlsx");
    assert_eq!(
        restore::restore_edited(&promoted, Some(&result), false)
            .unwrap()
            .fidelity,
        "F1"
    );
    let xml = member(&result, "xl/worksheets/sheet1.xml");
    let document = roxmltree::Document::parse(&xml).unwrap();
    for (address, style, expression) in [("D2", "0", "Orders[@Qty]*7"), ("D3", "5", "A3*5")] {
        let cell = document
            .descendants()
            .find(|node| node.has_tag_name((SHEET, "c")) && node.attribute("r") == Some(address))
            .unwrap();
        assert!(matches!(cell.attribute("t"), None | Some("n")));
        assert_eq!(cell.attribute("s"), Some(style));
        let mut contents = cell.children().filter(|node| node.is_element());
        let formula = contents.next().unwrap();
        assert!(formula.has_tag_name((SHEET, "f")) && contents.next().is_none());
        assert_eq!(formula.text(), Some(expression));
    }
    assert_eq!(member(&result, "xl/tables/table1.xml"), template);
}

#[test]
fn calculated_column_promotes_shared_value_without_reinterpreting_rich_literal() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("literal.xlsx");
    let worksheet = format!(
        r#"<worksheet xmlns="{SHEET}" xmlns:r="{TYPES}"><sheetData>
        <row r="1"><c r="A1" t="inlineStr"><is><t>Qty</t></is></c><c r="B1" t="inlineStr"><is><t>Amount</t></is></c><c r="C1" t="s"><v>1</v></c></row>
        <row r="2"><c r="A2"><v>2</v></c><c r="B2" t="inlineStr"><is><r><rPr><b/></rPr><t>=A1</t></r></is></c></row>
        <row r="3"><c r="A3"><v>3</v></c><c r="B3" t="s"><v>0</v></c></row>
        <row r="4"><c r="A4"><v>4</v></c><c r="B4"><f>Orders[@Qty]*2</f><v>8</v></c></row>
        </sheetData><tableParts count="1"><tablePart r:id="table1"/></tableParts></worksheet>"#
    );
    let table = format!(
        r#"<table xmlns="{SHEET}" id="1" name="Orders" displayName="Orders" ref="A1:B4"><autoFilter ref="A1:B4"/><tableColumns count="2"><tableColumn id="1" name="Qty"/><tableColumn id="2" name="Amount"><calculatedColumnFormula>Orders[@Qty]*2</calculatedColumnFormula></tableColumn></tableColumns></table>"#
    );
    workbook_with_metadata(
        &source,
        &[("Data", &worksheet)],
        &format!(
            r#"<sst xmlns="{SHEET}" count="2" uniqueCount="2"><si><t>Shared override</t></si><si><t>Other text</t></si></sst>"#
        ),
        false,
        "",
        &[
            (
                "xl/worksheets/_rels/sheet1.xml.rels",
                &format!(
                    r#"<Relationships xmlns="{RELS}"><Relationship Id="table1" Type="{TYPES}/table" Target="../tables/table1.xml"/></Relationships>"#
                ),
            ),
            ("xl/tables/table1.xml", &table),
            (
                "[Content_Types].xml",
                r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/xl/tables/table1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.table+xml"/></Types>"#,
            ),
        ],
    );
    let projection = scratch.path().join("literal.md");
    let baseline = export(&source, &projection);
    assert!(
        baseline.contains("source-structure-v1") && baseline.contains("| =A1 |"),
        "{baseline}"
    );
    let other_edit = baseline.replacen("| Shared override |", "| =A3*8 |", 1);
    assert_ne!(other_edit, baseline);
    fs::write(&projection, other_edit).unwrap();
    assert!(restore::diff(&projection).unwrap().valid);
    assert!(restore::preflight(&projection).is_ok());
    let output = scratch.path().join("shared-override.xlsx");
    restore::restore_edited(&projection, Some(&output), false).unwrap();
    let patched = member(&output, "xl/worksheets/sheet1.xml");
    assert!(patched
        .contains(r#"<c r="B2" t="inlineStr"><is><r><rPr><b/></rPr><t>=A1</t></r></is></c>"#));
    assert!(patched.contains(r#"<c r="C1" t="s"><v>1</v></c>"#));
    assert!(patched.contains(&format!(
        r#"<c r="B3" t="n"><f xmlns="{SHEET}">A3*8</f></c>"#
    )));
    assert!(patched.contains(r#"<c r="B4"><f>Orders[@Qty]*2</f><v>8</v></c>"#));
    let strings = member(&output, "xl/sharedStrings.xml");
    assert!(!strings.contains("Count=") && !strings.contains("count="));
    assert!(strings.contains("<si><t>Shared override</t></si><si><t>Other text</t></si>"));

    let explicit = baseline.replacen("| =A1 |", "| `=A1` |", 1);
    assert_ne!(explicit, baseline);
    fs::write(&projection, explicit).unwrap();
    assert!(restore::diff(&projection).unwrap().valid);
    assert!(restore::preflight(&projection).is_ok());
    let output = scratch.path().join("explicit-literal.xlsx");
    restore::restore_edited(&projection, Some(&output), false).unwrap();
    assert!(member(&output, "xl/worksheets/sheet1.xml")
        .contains(&format!(r#"<c r="B2" t="n"><f xmlns="{SHEET}">A1</f></c>"#)));
    assert_eq!(
        member(&output, "xl/sharedStrings.xml"),
        member(&source, "xl/sharedStrings.xml")
    );
}

#[test]
fn preserves_rich_run_properties_across_resize_and_subsequent_inline_edit() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("shared-rich.xlsx");
    let table = format!(
        r#"<s:sst xmlns:s="{SHEET}" xmlns:custom="urn:example" count="2" uniqueCount="1"><s:si><s:r><s:rPr><s:b/><s:color rgb="FF345678"/></s:rPr><s:t>Bold</s:t></s:r><s:r><s:rPr><s:i/><s:rFont val="Calibri"/></s:rPr><s:t xml:space="preserve"> &amp; italic</s:t></s:r></s:si></s:sst>"#
    );
    let sheet = format!(
        r#"<worksheet xmlns="{SHEET}"><sheetData><row r="1"><c r="A1" t="s" s="5"><v>0</v></c><c r="B1" t="s"><v>0</v></c></row></sheetData></worksheet>"#
    );
    workbook(&source, &sheet, &table);
    let projection = scratch.path().join("rich.md");
    let before = export(&source, &projection);
    let baseline = "Bold<!--drmd:rich-run--> &amp; italic";
    assert!(before.contains(baseline));
    let output = scratch.path().join("resized.xlsx");
    fs::write(
        &projection,
        before
            .replacen(baseline, "新しい &amp; 太字<!--drmd:rich-run--> 斜体", 1)
            .replacen(baseline, "Bold &amp; italic", 1),
    )
    .unwrap();
    let diff = restore::diff(&projection).unwrap();
    assert!(diff.valid);
    assert_eq!(
        diff.data["patch_set"]["operations"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    restore::restore_edited(&projection, Some(&output), false).unwrap();
    assert_eq!(member(&output, "xl/sharedStrings.xml"), table);
    let changed = member(&output, "xl/worksheets/sheet1.xml");
    let doc = roxmltree::Document::parse(&changed).unwrap();
    let cell = doc
        .descendants()
        .find(|node| node.attribute("r") == Some("A1"))
        .unwrap();
    assert_eq!(cell.attribute("t"), Some("inlineStr"));
    assert_eq!(cell.attribute("s"), Some("5"));
    assert!(changed.contains(r#"<c r="B1" t="s"><v>0</v></c>"#));
    assert!(changed
        .contains(r#"<s:rPr><s:b/><s:color rgb="FF345678"/></s:rPr><s:t>新しい &amp; 太字</s:t>"#));
    assert!(changed.contains(
        r#"<s:rPr><s:i/><s:rFont val="Calibri"/></s:rPr><s:t xml:space="preserve"> 斜体</s:t>"#
    ));

    let restored_projection = scratch.path().join("rich-further.md");
    let further = export(&output, &restored_projection);
    fs::write(
        &restored_projection,
        further.replacen(
            "新しい &amp; 太字<!--drmd:rich-run--> 斜体",
            "Bold again 斜体",
            1,
        ),
    )
    .unwrap();
    let further_output = scratch.path().join("rich-further.xlsx");
    restore::restore_edited(&restored_projection, Some(&further_output), false).unwrap();
    let changed = member(&further_output, "xl/worksheets/sheet1.xml");
    assert!(changed.contains("<s:t>Bold again</s:t>"));
    assert!(changed.contains(r#"<s:t xml:space="preserve"> 斜体</s:t>"#));

    let refused = scratch.path().join("ambiguous.xlsx");
    fs::write(
        &projection,
        before.replacen(baseline, "unclear formatting", 1),
    )
    .unwrap();
    assert!(restore::restore_edited(&projection, Some(&refused), false).is_err());
    assert!(!refused.exists());
}

#[test]
fn adds_typed_cells_to_verified_vacancies_in_address_order() {
    let scratch = tempfile::tempdir().unwrap();
    let source = scratch.path().join("vacancies.xlsx");
    let sheet = format!(
        r#"<worksheet xmlns="{SHEET}"><dimension ref="B1:E3"/><sheetData><row r="1" ht="17" spans="2:5"><c r="B1" s="2"><v>10</v></c><c r="D1" s="7" t="n"/><c r="E1"><v>50</v></c></row><row r="3" s="1"><c r="B3"><v>13</v></c><c r="D3"><v>43</v></c></row></sheetData></worksheet>"#
    );
    workbook(&source, &sheet, &format!(r#"<sst xmlns="{SHEET}"/>"#));
    let projection = scratch.path().join("vacancies.md");
    let before = export(&source, &projection);
    assert!(before.contains("operations=replace-cell,insert-cell"));
    let baseline = "|  | 10 |  |  | 50 |";
    assert!(before.contains(baseline));
    fs::write(
        &projection,
        before
            .replace(baseline, r"| A &amp; B \| C | 10 | -3.25 | 20 | 50 |")
            .replace("|  | 13 |  | 43 |  |", "|  | 13 |  | 43 | 99 |"),
    )
    .unwrap();
    let output = scratch.path().join("inserted.xlsx");
    let diff = restore::diff(&projection).unwrap();
    assert!(diff.valid);
    let changes = diff.data["patch_set"]["operations"].as_array().unwrap();
    assert_eq!(
        changes
            .iter()
            .filter(|edit| edit["kind"] == "insert_cell")
            .count(),
        3
    );
    assert_eq!(
        changes
            .iter()
            .filter(|edit| edit["kind"] == "replace_content")
            .count(),
        1
    );
    restore::restore_edited(&projection, Some(&output), false).unwrap();
    let changed = member(&output, "xl/worksheets/sheet1.xml");
    let doc = roxmltree::Document::parse(&changed).unwrap();
    let rows: Vec<_> = doc
        .descendants()
        .filter(|node| node.has_tag_name((SHEET, "row")))
        .collect();
    let addresses = |row: roxmltree::Node<'_, '_>| {
        row.children()
            .filter(|cell| cell.has_tag_name((SHEET, "c")))
            .map(|cell| cell.attribute("r").unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(addresses(rows[0]), ["A1", "B1", "C1", "D1", "E1"]);
    assert_eq!(addresses(rows[1]), ["B3", "D3", "E3"]);
    assert_eq!(rows[0].attribute("ht"), Some("17"));
    assert_eq!(rows[0].attribute("spans"), None);
    assert_eq!(rows[1].attribute("s"), Some("1"));
    let styled_blank = rows[0]
        .children()
        .find(|cell| cell.attribute("r") == Some("D1"))
        .unwrap();
    assert_eq!(styled_blank.attribute("s"), Some("7"));
    assert_eq!(styled_blank.attribute("t"), Some("n"));
    assert_eq!(
        styled_blank
            .first_element_child()
            .and_then(|value| value.text()),
        Some("20")
    );
    assert!(changed.contains(r#"<dimension ref="A1:E3"/>"#));
    assert!(changed.contains(r#"<c r="B1" s="2"><v>10</v></c>"#));
    assert!(changed.contains(r#"<t xml:space="preserve">A &amp; B | C</t>"#));
    assert!(changed.contains(r#"r="C1"><v>-3.25</v></c>"#));
    assert!(changed.contains(r#"r="E3"><v>99</v></c>"#));

    let refused = scratch.path().join("unsafe.xlsx");
    fs::write(
        &projection,
        before.replace(baseline, "| =SUM(B1) | 10 |  |  | 50 |"),
    )
    .unwrap();
    assert!(restore::restore_edited(&projection, Some(&refused), false).is_err());
    assert!(!refused.exists());
    fs::write(
        &projection,
        before
            .replace(baseline, "| Added | 10 |  |  | 50 |")
            .replace("source-rows=1,3", "source-rows=2,3"),
    )
    .unwrap();
    assert!(restore::restore_edited(&projection, Some(&refused), false).is_err());
    assert!(!refused.exists());
}
