//! Bounded source windows for PDF text positioned by the common PDF interpreter.

use std::ops::Range;

use serde_json::{json, Value};

use crate::{pdf, source, Error};

const MAX_LINES: usize = 20_000;

#[derive(Default)]
pub(crate) struct Recorder {
    bounds: [f64; 4],
    lines: Vec<PositionedLine>,
    continued: bool,
}

struct PositionedLine {
    bytes: Range<usize>,
    x: f64,
    y: f64,
    font_size: Option<f64>,
}

pub(crate) struct PositionedPage {
    text: String,
    bounds: [f64; 4],
    lines: Vec<PositionedLine>,
}

impl Recorder {
    pub(crate) fn set_bounds(&mut self, bounds: [f64; 4]) {
        self.bounds = bounds;
    }

    pub(crate) fn start_line(&mut self) {
        self.continued = false;
    }

    pub(crate) fn record(
        &mut self,
        bytes: Range<usize>,
        origin: (f64, f64),
        font_size: Option<f64>,
    ) -> Result<(), Error> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.continued {
            if let Some(line) = self
                .lines
                .last_mut()
                .filter(|line| line.bytes.end == bytes.start)
            {
                line.bytes.end = bytes.end;
                return Ok(());
            }
        }
        if self.lines.len() == MAX_LINES {
            return Err(Error::Unsupported(
                "PDF source exceeds 20,000 positioned lines.",
            ));
        }
        let [left, bottom, _, _] = self.bounds;
        self.lines.push(PositionedLine {
            bytes,
            x: origin.0 - left,
            y: origin.1 - bottom,
            font_size,
        });
        self.continued = true;
        Ok(())
    }

    pub(crate) fn finish(self, text: String) -> PositionedPage {
        PositionedPage {
            text,
            bounds: self.bounds,
            lines: self.lines,
        }
    }
}

pub(crate) fn read_page(
    bytes: &[u8],
    page: usize,
    offset: usize,
    max_chars: usize,
) -> Result<Value, Error> {
    let positioned = pdf::read_positioned_page(bytes, page)?;
    page_window(&positioned, page, offset, max_chars)
}

fn page_window(
    positioned: &PositionedPage,
    page: usize,
    offset: usize,
    max_chars: usize,
) -> Result<Value, Error> {
    let raw = positioned.text.as_str();
    let (text, next_offset) = source::window(raw.trim(), offset, max_chars)?;
    let mut lines = Vec::new();
    if !text.is_empty() {
        // The window is a UTF-8 subslice of raw. Its byte bounds intersect
        // ordered run spans without scanning or indexing by Unicode scalar.
        let start = text.as_ptr() as usize - raw.as_ptr() as usize;
        let end = start + text.len();
        let first = positioned
            .lines
            .partition_point(|line| line.bytes.end <= start);
        for line in &positioned.lines[first..] {
            if line.bytes.start >= end {
                break;
            }
            let lo = line.bytes.start.max(start);
            let hi = line.bytes.end.min(end);
            let value = &raw[lo..hi];
            if value.is_empty() {
                continue;
            }
            lines.push(json!({
                "x": line.x,
                "y": line.y,
                "font_size": line.font_size,
                "text": value,
                "partial": lo != line.bytes.start || hi != line.bytes.end,
            }));
        }
    }
    let [left, bottom, right, top] = positioned.bounds;
    Ok(json!({
        "kind": "page",
        "page": page,
        "text": text,
        "offset": offset,
        "next_offset": next_offset,
        "coordinate_system": "unrotated_pdf_media_box",
        "width": right - left,
        "height": top - bottom,
        "lines": lines,
    }))
}

#[cfg(test)]
mod tests {
    use lopdf::{
        content::{Content, Operation},
        dictionary, Document, Object, Stream,
    };

    use super::*;

    fn op(name: &str, operands: impl Into<Vec<Object>>) -> Operation {
        Operation::new(name, operands.into())
    }

    fn literal(value: &str) -> Object {
        Object::string_literal(value)
    }

    fn synthetic(operations: Vec<Operation>) -> Vec<u8> {
        let mut document = Document::with_version("1.4");
        let pages = document.new_object_id();
        let font = document.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let contents = document.add_object(Stream::new(
            dictionary! {},
            Content { operations }.encode().unwrap(),
        ));
        let page = document.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages,
            "Resources" => dictionary! {"Font" => dictionary! {"F1" => font}},
            "Contents" => contents,
        });
        document.objects.insert(
            pages,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "MediaBox" => vec![10.into(), 20.into(), 410.into(), 520.into()],
                "Kids" => vec![page.into()],
                "Count" => 1,
            }),
        );
        let root = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages});
        document.trailer.set("Root", root);
        let mut result = Vec::new();
        document.save_to(&mut result).unwrap();
        result
    }

    #[test]
    fn fixture_reports_baseline_positions_without_changing_plain_text() {
        let bytes = include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/DocRedock.Tests/Fixtures/Evaluation/V030/onecol.pdf"
        ));
        let page = read_page(bytes, 1, 0, 1000).unwrap();
        let lines = page["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 6);
        for (line, (expected_text, expected_y)) in lines.iter().zip([
            ("Revenue policy.", 761.8898),
            ("Revenue is recognized", 741.8898),
            ("when delivery is complete.", 721.8898),
            ("Refund policy.", 671.8898),
            ("Refunds are accepted", 651.8898),
            ("within thirty days.", 631.8898),
        ]) {
            assert_eq!(line["text"], expected_text);
            assert_eq!(line["x"], 40.0);
            assert!((line["y"].as_f64().unwrap() - expected_y).abs() < 0.001);
            assert_eq!(line["font_size"], 11.0);
        }
        let previous = pdf::read(bytes).unwrap();
        let crate::Block::Paragraph(text) = &previous.sections[0].blocks[0] else {
            panic!("Expected text in the first page of the fixture")
        };
        assert_eq!(page["text"].as_str(), Some(text.as_str()));
        let partial = read_page(bytes, 1, 8, 5).unwrap();
        assert_eq!(partial["text"], "polic");
        assert_eq!(partial["lines"].as_array().unwrap().len(), 1);
        assert_eq!(partial["lines"][0]["text"], "polic");
        assert_eq!(partial["lines"][0]["partial"], true);
        assert_eq!(partial["next_offset"], 13);
        assert!(matches!(
            read_page(bytes, 2, 0, 1000),
            Err(Error::InvalidInput(_))
        ));
    }

    #[test]
    fn combines_runs_and_applies_ctm_rise_and_inherited_media_box() {
        let data = synthetic(vec![
            op("q", []),
            op(
                "cm",
                [2.into(), 0.into(), 0.into(), 3.into(), 18.into(), 24.into()],
            ),
            op("BT", []),
            op("Tf", ["F1".into(), 12.into()]),
            op(
                "Tm",
                [1.into(), 0.into(), 0.into(), 1.into(), 30.into(), 90.into()],
            ),
            op("Ts", [5.into()]),
            op("Tj", [literal("Alpha")]),
            op(
                "TJ",
                [Object::Array(vec![
                    literal("Beta"),
                    (-200).into(),
                    literal("Gamma"),
                ])],
            ),
            op("TD", [0.into(), (-20).into()]),
            op("Tj", [literal("Second")]),
            op("'", [literal("Quote")]),
            op("ET", []),
            op("Q", []),
            op("BT", []),
            op("Tf", ["F1".into(), 14.into()]),
            op(
                "Tm",
                [1.into(), 0.into(), 0.into(), 1.into(), 40.into(), 50.into()],
            ),
            op("Tj", [literal("After")]),
            op("ET", []),
        ]);
        let result = read_page(&data, 1, 0, 300).unwrap();
        assert_eq!(result["width"], 400.0);
        assert_eq!(result["height"], 500.0);
        let lines = result["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 4);
        for (actual, (text, x, y, size)) in lines.iter().zip([
            ("AlphaBeta Gamma", 68.0, 289.0, 12.0),
            ("Second", 68.0, 229.0, 12.0),
            ("Quote", 68.0, 169.0, 12.0),
            ("After", 30.0, 30.0, 14.0),
        ]) {
            assert_eq!(actual["text"], text);
            assert_eq!(actual["x"], x);
            assert_eq!(actual["y"], y);
            assert_eq!(actual["font_size"], size);
        }
    }

    #[test]
    fn rejects_invisible_text_before_returning_source_data() {
        let data = synthetic(vec![
            op("BT", []),
            op("Tf", ["F1".into(), 12.into()]),
            op("Td", [30.into(), 90.into()]),
            op("Tr", [3.into()]),
            op("Tj", [literal("not visible")]),
            op("ET", []),
        ]);
        assert!(matches!(
            read_page(&data, 1, 0, 100),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn windows_keep_utf16_cutoffs_and_omit_other_line_text() {
        let mut recorder = Recorder::default();
        recorder.set_bounds([0.0, 0.0, 100.0, 100.0]);
        let text = "A🧪B\nEXCLUDED";
        recorder
            .record(0.."A🧪B".len(), (10.0, 80.0), None)
            .unwrap();
        recorder.start_line();
        recorder
            .record("A🧪B\n".len()..text.len(), (10.0, 70.0), None)
            .unwrap();
        let positioned = recorder.finish(text.into());
        assert!(page_window(&positioned, 1, 1, 1).is_err());
        let value = page_window(&positioned, 1, 1, 2).unwrap();
        assert_eq!(value["text"], "🧪");
        assert_eq!(value["lines"][0]["text"], "🧪");
        assert_eq!(value["lines"].as_array().unwrap().len(), 1);
        assert_eq!(value["next_offset"], 3);
        assert!(page_window(&positioned, 1, 2, 1).is_err());
    }
}
