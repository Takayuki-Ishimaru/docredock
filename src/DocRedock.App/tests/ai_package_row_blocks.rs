use docredock_rust::{
    ai_package::{self, ProjectionOptions},
    ai_package_read,
    mcp::Handler,
    tools::DocumentTools,
    ContentPolicy, ReadOptions,
};
use serde_json::{json, Value};
use std::{fmt::Write as _, fs, io::Write as _, path::Path};
use zip::{write::SimpleFileOptions, ZipWriter};

fn workbook(path: &Path, hidden_row: bool, noncontiguous_columns: bool) {
    let column = if noncontiguous_columns { "E" } else { "D" };
    let mut sheet = String::from(
        r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#,
    );
    for (row, name) in [(7, "Category"), (8, "First"), (9, "Second"), (10, "Third")] {
        let marker = if row == 9 && hidden_row {
            r#" hidden="1""#
        } else {
            ""
        };
        let value = if row == 7 {
            "Value".to_owned()
        } else {
            name.repeat(18)
        };
        write!(
            &mut sheet,
            r#"<row r="{row}"{marker}><c r="C{row}" t="inlineStr"><is><t>{name}</t></is></c><c r="{column}{row}" t="inlineStr"><is><t>{value}</t></is></c></row>"#,
        )
        .unwrap();
    }
    sheet.push_str("</sheetData></worksheet>");
    let mut zip = ZipWriter::new(fs::File::create(path).unwrap());
    for (name, content) in [
        (
            "xl/workbook.xml",
            r#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        ("xl/worksheets/sheet1.xml", sheet.as_str()),
    ] {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

fn projection_options() -> ProjectionOptions<'static> {
    ProjectionOptions {
        sheets: &[],
        target_chars: 128,
        table_row_blocks: true,
        token_estimate_multiplier: 1.0,
        sanitized: false,
        ocr: None,
        folder: true,
    }
}

fn json_file(package: &Path, name: &str) -> Value {
    serde_json::from_slice(&fs::read(package.join(name)).unwrap()).unwrap()
}

#[test]
fn row_blocks_preserve_coordinates_header_cells_and_neighbor_links() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("table.xlsx");
    workbook(&source, true, false);
    let destination = dir.path().join("package");
    let read = ReadOptions {
        content_policy: ContentPolicy::Complete,
        ..ReadOptions::default()
    };
    let preview =
        ai_package::preview_with_read_options(&source, false, projection_options(), read).unwrap();
    let package = ai_package::export_with_read_options(
        &source,
        &destination,
        false,
        false,
        projection_options(),
        read,
    )
    .unwrap();
    assert_eq!(preview, package.size);
    let manifest = json_file(&destination, "manifest.json");
    let parts = manifest["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 3);
    assert_eq!(manifest["schema_version"], "2.2");
    let readers_review = ai_package_read::review(&destination).unwrap();
    assert_eq!(readers_review["verified"], true);
    let gated = ai_package_read::read(&destination, "part-0001", false, Some("compact")).unwrap();
    assert_eq!(gated["status"], "review-required");
    assert!(gated.get("table_block").is_none());
    assert!(gated.get("source_ranges").is_none());
    let compact = ai_package_read::read(&destination, "part-0002", true, Some("compact")).unwrap();
    assert_eq!(
        compact["source_ranges"],
        json!([{"sheet_name": "Data", "range": "C9:D9", "kind": "table_block"}]),
    );
    assert_eq!(compact["sources"][0]["sheet_name"], "Data");
    assert!(!compact.to_string().contains("node_ids"));
    assert!(!compact.to_string().contains("cell_addresses"));
    let parameters = serde_json::value::to_raw_value(&json!({
        "package": destination,
        "part": "part-0002",
        "source_detail": "compact",
        "allow_review": true,
    }))
    .unwrap();
    let response = DocumentTools
        .call("package_read", Some(&parameters))
        .unwrap();
    assert_eq!(response["isError"], false);
    assert_eq!(
        response["structuredContent"]["source_ranges"],
        compact["source_ranges"]
    );
    for (index, part) in parts.iter().enumerate() {
        let row = index + 8;
        let id = format!("part-{:04}", index + 1);
        let left = index.checked_sub(1).map(|_| format!("part-{index:04}"));
        let right = (index + 1 < parts.len()).then(|| format!("part-{:04}", index + 2));
        assert_eq!(
            part["table_block"],
            json!({
                "table_id": "table-0001", "index": index + 1, "count": 3,
                "header_range": "C7:D7", "row_range": format!("C{row}:D{row}"),
                "context_range": null, "previous_part": left, "next_part": right,
            }),
        );
        let verified = ai_package_read::read(&destination, &id, true, Some("groups")).unwrap();
        assert_eq!(verified["table_block"], part["table_block"]);
        assert_eq!(verified["sources"][0]["node_ids"][0], "s1-b1");
        assert_eq!(
            verified["sources"][0]["cell_addresses"],
            json!([null, "C7", "D7", &format!("C{row}"), &format!("D{row}")]),
        );
        let text = verified["markdown"].as_str().unwrap();
        assert!(text.contains(&format!("; rows C{row}:D{row}; header C7:D7")));
        assert_eq!(text.contains("(repeated)"), index > 0);
        assert_eq!(part["node_count"], 5);
    }
}

#[test]
fn verifies_table_part_chains_and_accepts_older_packages_without_them() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("table.xlsx");
    workbook(&source, false, false);
    let destination = dir.path().join("package");
    ai_package::export_with_read_options(
        &source,
        &destination,
        false,
        false,
        projection_options(),
        ReadOptions::default(),
    )
    .unwrap();
    let manifest = json_file(&destination, "manifest.json");
    let manifest_path = destination.join("manifest.json");
    assert!(ai_package_read::review(&destination).is_ok());
    for (part, key, value, expected) in [
        (0, "index", json!(0), "index"),
        (0, "count", json!(8), "count"),
        (1, "index", json!(1), "index"),
        (0, "next_part", json!("part-0007"), "unknown part"),
        (0, "next_part", json!("part-0003"), "next_part"),
        (2, "previous_part", Value::Null, "previous_part"),
        (0, "row_range", json!(false), "row_range"),
    ] {
        let mut invalid = manifest.clone();
        invalid["parts"][part]["table_block"][key] = value;
        fs::write(&manifest_path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        let error = ai_package_read::review(&destination)
            .unwrap_err()
            .to_string();
        assert!(error.contains(expected), "{error}");
    }
    let mut old = manifest;
    old["schema_version"] = json!("2.0");
    for part in old["parts"].as_array_mut().unwrap() {
        part.as_object_mut().unwrap().remove("table_block");
    }
    fs::write(&manifest_path, serde_json::to_vec(&old).unwrap()).unwrap();
    let result = ai_package_read::read(&destination, "part-0001", true, Some("compact")).unwrap();
    assert_eq!(result["status"], "ok");
    assert!(result.get("table_block").is_none());
    assert_eq!(
        result["source_ranges"],
        json!([{"sheet_name": "Data", "range": "C7:D8", "kind": "coverage"}]),
    );
}

#[test]
fn gaps_do_not_claim_an_unexported_rectangle() {
    for (hidden_row, noncontiguous_columns) in [(true, false), (false, true)] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("gapped.xlsx");
        workbook(&source, hidden_row, noncontiguous_columns);
        let destination = dir.path().join("package");
        ai_package::export_with_read_options(
            &source,
            &destination,
            false,
            false,
            projection_options(),
            ReadOptions::default(),
        )
        .unwrap();
        let manifest = json_file(&destination, "manifest.json");
        let parts = manifest["parts"].as_array().unwrap();
        assert!(parts.len() > 1);
        for part in parts {
            assert!(part.get("table_block").is_none());
            let result = ai_package_read::read(
                &destination,
                part["id"].as_str().unwrap(),
                true,
                Some("groups"),
            )
            .unwrap();
            assert_eq!(result["sources"][0]["cell_addresses"], json!([]));
            if hidden_row {
                assert!(!result["markdown"].as_str().unwrap().contains("Second"));
            }
        }
    }
}
